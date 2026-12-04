//! 桌面端内置浏览器桥接：连接内核工作线程（[`BrowserDriver`]）与 GPUI / WebView2 UI 线程。
//!
//! - 内核在后台线程同步调用 `execute` / `wait_takeover`，本桥把指令发给 UI 线程执行并阻塞等回执。
//! - 在同一轮对话的多步工具调用之间保持 `AgentControlling`，避免蓝色光效和「Agent 控制中 / 接管」
//!   气泡闪烁；轮次结束、取消或关闭会话时由内核调 `release` 恢复 `Idle`。
//! - 用户在执行中或步间点击「接管」都会立即切换为 `UserTakeover` 并打断 Agent，直到点击
//!   「交还 Agent」或「停止」。

use claudesktop_core::browser::{
    BrowserCommand, BrowserControlState, BrowserDriver, BrowserResponse, BrowserTakeoverResolution,
};
use futures::channel::mpsc::UnboundedSender;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// 发往桌面端 UI 线程的浏览器控制事件。
#[derive(Debug, Clone)]
pub(crate) enum BridgeUiEvent {
    Execute { req_id: u64, session: String, action_label: String, cmd: BrowserCommand },
    ControlChanged { state: BrowserControlState },
    CancelCommand { req_id: u64 },
}

struct BridgeInner {
    next_req: u64,
    state: BrowserControlState,
    /// 用户在两条工具调用之间点了「接管」：下一次 `execute` 立刻返回 `TakenOver`
    takeover_requested: bool,
    in_flight: Option<(u64, mpsc::Sender<BrowserResponse>)>,
    takeover_waiter: Option<mpsc::Sender<BrowserTakeoverResolution>>,
}

impl Default for BridgeInner {
    fn default() -> Self {
        Self {
            next_req: 1,
            state: BrowserControlState::Idle,
            takeover_requested: false,
            in_flight: None,
            takeover_waiter: None,
        }
    }
}

pub(crate) struct DesktopBrowserBridge {
    inner: Mutex<BridgeInner>,
    ui_tx: UnboundedSender<BridgeUiEvent>,
}

impl DesktopBrowserBridge {
    pub(crate) fn new(ui_tx: UnboundedSender<BridgeUiEvent>) -> Self {
        Self { inner: Mutex::default(), ui_tx }
    }

    pub(crate) fn control_state(&self) -> BrowserControlState {
        self.inner.lock().unwrap().state.clone()
    }

    pub(crate) fn is_in_flight(&self, req_id: u64) -> bool {
        self.inner.lock().unwrap().in_flight.as_ref().is_some_and(|(id, _)| *id == req_id)
    }

    /// UI 线程完成一条浏览器指令后回填结果。
    pub(crate) fn complete_command(&self, req_id: u64, response: BrowserResponse) {
        let tx = {
            let mut inner = self.inner.lock().unwrap();
            match inner.in_flight.take() {
                Some((id, tx)) if id == req_id => Some(tx),
                Some(other) => {
                    inner.in_flight = Some(other);
                    None
                }
                None => None,
            }
        };
        if let Some(tx) = tx {
            let _ = tx.send(response);
        }
    }

    /// 用户点击「接管」：立即切为 `UserTakeover`，打断当前命令或记下步间拦截标记。
    /// 返回被接管的内核会话 ID（不在控制态时返回 `None`）。
    pub(crate) fn user_takeover(&self) -> Option<String> {
        let mut inner = self.inner.lock().unwrap();
        let session = match &inner.state {
            BrowserControlState::AgentControlling { session, .. } => session.clone(),
            _ => return None,
        };
        inner.takeover_requested = true;
        inner.state = BrowserControlState::UserTakeover { session: session.clone() };
        if let Some((req_id, tx)) = inner.in_flight.take() {
            let _ = tx.send(BrowserResponse::TakenOver);
            let _ = self.ui_tx.unbounded_send(BridgeUiEvent::CancelCommand { req_id });
        }
        let _ =
            self.ui_tx.unbounded_send(BridgeUiEvent::ControlChanged { state: inner.state.clone() });
        Some(session)
    }

    /// 用户在接管态点击「交还 Agent」。
    pub(crate) fn user_handback(&self, url: String, title: String) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let session = match &inner.state {
            BrowserControlState::UserTakeover { session } => session.clone(),
            _ => return false,
        };
        inner.takeover_requested = false;
        inner.state =
            BrowserControlState::AgentControlling { session, action: "继续操作".into() };
        if let Some(tx) = inner.takeover_waiter.take() {
            let _ = tx.send(BrowserTakeoverResolution::HandBack { url, title, note: None });
        }
        let _ =
            self.ui_tx.unbounded_send(BridgeUiEvent::ControlChanged { state: inner.state.clone() });
        true
    }

    /// 用户点击「停止」（接管态或控制态）：唤醒等待并回到 `Idle`，返回所属会话 ID 供上层取消轮次。
    pub(crate) fn user_stop_takeover(&self) -> Option<String> {
        let mut inner = self.inner.lock().unwrap();
        let session = match &inner.state {
            BrowserControlState::UserTakeover { session }
            | BrowserControlState::AgentControlling { session, .. } => session.clone(),
            BrowserControlState::Idle => return None,
        };
        inner.takeover_requested = false;
        if let Some((req_id, tx)) = inner.in_flight.take() {
            let _ = tx.send(BrowserResponse::Err("stopped by user".into()));
            let _ = self.ui_tx.unbounded_send(BridgeUiEvent::CancelCommand { req_id });
        }
        if let Some(tx) = inner.takeover_waiter.take() {
            let _ = tx.send(BrowserTakeoverResolution::Stop);
        }
        inner.state = BrowserControlState::Idle;
        let _ = self
            .ui_tx
            .unbounded_send(BridgeUiEvent::ControlChanged { state: BrowserControlState::Idle });
        Some(session)
    }

    /// 浏览器面板被用户关掉：立刻解阻所有等待中的内核线程。
    pub(crate) fn pane_closed(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.takeover_requested = false;
        if let Some((_, tx)) = inner.in_flight.take() {
            let _ = tx.send(BrowserResponse::Err("Browser pane was closed".into()));
        }
        if let Some(tx) = inner.takeover_waiter.take() {
            let _ = tx.send(BrowserTakeoverResolution::Stop);
        }
        if !matches!(inner.state, BrowserControlState::Idle) {
            inner.state = BrowserControlState::Idle;
            let _ = self
                .ui_tx
                .unbounded_send(BridgeUiEvent::ControlChanged { state: BrowserControlState::Idle });
        }
    }
}

impl BrowserDriver for DesktopBrowserBridge {
    fn execute(
        &self,
        session: &str,
        action_label: &str,
        cmd: BrowserCommand,
        stopped: &dyn Fn() -> bool,
    ) -> BrowserResponse {
        if stopped() {
            return BrowserResponse::Err("cancelled".into());
        }
        let (req_id, rx) = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(owner) = inner.state.session()
                && owner != session
            {
                return BrowserResponse::Err(
                    "The built-in browser is currently controlled by another session. Wait for \
                     it to finish or stop that session first."
                        .into(),
                );
            }
            if inner.takeover_requested && inner.state.session() == Some(session) {
                return BrowserResponse::TakenOver;
            }
            let req_id = inner.next_req;
            inner.next_req += 1;
            let (tx, rx) = mpsc::channel();
            inner.state = BrowserControlState::AgentControlling {
                session: session.to_string(),
                action: action_label.to_string(),
            };
            inner.in_flight = Some((req_id, tx));
            if self
                .ui_tx
                .unbounded_send(BridgeUiEvent::Execute {
                    req_id,
                    session: session.to_string(),
                    action_label: action_label.to_string(),
                    cmd,
                })
                .is_err()
            {
                inner.in_flight = None;
                inner.state = BrowserControlState::Idle;
                return BrowserResponse::Err("Browser UI channel is closed".into());
            }
            (req_id, rx)
        };

        let started = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(response) => return response,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stopped() || started.elapsed() >= COMMAND_TIMEOUT {
                        let mut inner = self.inner.lock().unwrap();
                        if inner.in_flight.as_ref().is_some_and(|(id, _)| *id == req_id) {
                            inner.in_flight = None;
                        }
                        let _ = self.ui_tx.unbounded_send(BridgeUiEvent::CancelCommand { req_id });
                        return if stopped() {
                            BrowserResponse::Err("cancelled".into())
                        } else {
                            BrowserResponse::Err("Browser command timed out".into())
                        };
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return BrowserResponse::Err("Browser command channel disconnected".into());
                }
            }
        }
    }

    fn wait_takeover(
        &self,
        session: &str,
        stopped: &dyn Fn() -> bool,
    ) -> BrowserTakeoverResolution {
        let rx = {
            let mut inner = self.inner.lock().unwrap();
            if inner.state.session() != Some(session) {
                return BrowserTakeoverResolution::Stop;
            }
            inner.takeover_requested = false;
            inner.state = BrowserControlState::UserTakeover { session: session.to_string() };
            let (tx, rx) = mpsc::channel();
            inner.takeover_waiter = Some(tx);
            let _ = self
                .ui_tx
                .unbounded_send(BridgeUiEvent::ControlChanged { state: inner.state.clone() });
            rx
        };

        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(resolution) => return resolution,
                Err(mpsc::RecvTimeoutError::Timeout) if !stopped() => {}
                Err(_) => {
                    let mut inner = self.inner.lock().unwrap();
                    inner.takeover_waiter = None;
                    if inner.state.session() == Some(session) {
                        inner.state = BrowserControlState::Idle;
                        let _ = self.ui_tx.unbounded_send(BridgeUiEvent::ControlChanged {
                            state: BrowserControlState::Idle,
                        });
                    }
                    return BrowserTakeoverResolution::Stop;
                }
            }
        }
    }

    fn release(&self, session: &str) {
        let mut inner = self.inner.lock().unwrap();
        if inner.state.session() != Some(session) {
            return;
        }
        inner.takeover_requested = false;
        if let Some((req_id, tx)) = inner.in_flight.take() {
            let _ = tx.send(BrowserResponse::Err("cancelled".into()));
            let _ = self.ui_tx.unbounded_send(BridgeUiEvent::CancelCommand { req_id });
        }
        if let Some(tx) = inner.takeover_waiter.take() {
            let _ = tx.send(BrowserTakeoverResolution::Stop);
        }
        inner.state = BrowserControlState::Idle;
        let _ = self
            .ui_tx
            .unbounded_send(BridgeUiEvent::ControlChanged { state: BrowserControlState::Idle });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn make_bridge()
    -> (Arc<DesktopBrowserBridge>, futures::channel::mpsc::UnboundedReceiver<BridgeUiEvent>) {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        (Arc::new(DesktopBrowserBridge::new(tx)), rx)
    }

    #[test]
    fn in_flight_takeover_and_handback_flow() {
        let (bridge, mut rx) = make_bridge();
        let b = bridge.clone();
        let handle = std::thread::spawn(move || {
            let resp = b.execute(
                "s1",
                "打开网页",
                BrowserCommand::Navigate { url: Some("https://example.com".into()) },
                &|| false,
            );
            assert_eq!(resp, BrowserResponse::TakenOver);
            b.wait_takeover("s1", &|| false)
        });

        let ev = loop {
            if let Ok(ev) = rx.try_recv() {
                break ev;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(matches!(ev, BridgeUiEvent::Execute { session, .. } if session == "s1"));
        assert!(bridge.control_state().is_controlling());
        assert_eq!(bridge.user_takeover().as_deref(), Some("s1"));
        assert!(bridge.control_state().is_takeover());

        // 等 wait_takeover 挂上 waiter 再交还
        for _ in 0..40 {
            if bridge.inner.lock().unwrap().takeover_waiter.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(bridge.user_handback("https://example.com/done".into(), "Done".into()));
        let resolution = handle.join().unwrap();
        assert_eq!(
            resolution,
            BrowserTakeoverResolution::HandBack {
                url: "https://example.com/done".into(),
                title: "Done".into(),
                note: None,
            }
        );
        assert!(bridge.control_state().is_controlling());
        bridge.release("s1");
        assert_eq!(bridge.control_state(), BrowserControlState::Idle);
    }

    #[test]
    fn between_command_takeover_intercepts_next_execute_and_stop_works() {
        let (bridge, mut rx) = make_bridge();
        let b1 = bridge.clone();
        let h1 = std::thread::spawn(move || {
            b1.execute("s1", "读取", BrowserCommand::Snapshot, &|| false)
        });
        let req_id = loop {
            if let Ok(BridgeUiEvent::Execute { req_id, .. }) = rx.try_recv() {
                break req_id;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        bridge.complete_command(
            req_id,
            BrowserResponse::Ok {
                text: "ok".into(),
                url: "https://a.com".into(),
                title: "A".into(),
                image: None,
            },
        );
        assert!(matches!(h1.join().unwrap(), BrowserResponse::Ok { .. }));

        // 两条工具调用之间，用户点「接管」
        assert_eq!(bridge.user_takeover().as_deref(), Some("s1"));
        let b2 = bridge.clone();
        let h2 = std::thread::spawn(move || {
            let resp = b2.execute("s1", "点击", BrowserCommand::Snapshot, &|| false);
            assert_eq!(resp, BrowserResponse::TakenOver);
            b2.wait_takeover("s1", &|| false)
        });
        for _ in 0..40 {
            if bridge.inner.lock().unwrap().takeover_waiter.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(bridge.user_stop_takeover().as_deref(), Some("s1"));
        assert_eq!(h2.join().unwrap(), BrowserTakeoverResolution::Stop);
        assert_eq!(bridge.control_state(), BrowserControlState::Idle);
    }

    #[test]
    fn second_session_is_rejected_and_pane_closed_unblocks_waiter() {
        let (bridge, mut rx) = make_bridge();
        let b1 = bridge.clone();
        let h1 = std::thread::spawn(move || {
            let resp = b1.execute("s1", "读取", BrowserCommand::Snapshot, &|| false);
            assert_eq!(resp, BrowserResponse::TakenOver);
            b1.wait_takeover("s1", &|| false)
        });
        loop {
            if let Ok(BridgeUiEvent::Execute { .. }) = rx.try_recv() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let other = bridge.execute("s2", "读取", BrowserCommand::Snapshot, &|| false);
        assert!(matches!(other, BrowserResponse::Err(msg) if msg.contains("another session")));

        assert_eq!(bridge.user_takeover().as_deref(), Some("s1"));
        for _ in 0..40 {
            if bridge.inner.lock().unwrap().takeover_waiter.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        bridge.pane_closed();
        assert_eq!(h1.join().unwrap(), BrowserTakeoverResolution::Stop);
        assert_eq!(bridge.control_state(), BrowserControlState::Idle);
    }
}
