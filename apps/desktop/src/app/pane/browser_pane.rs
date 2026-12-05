//! 浏览器 Pane：GPUI 画的地址栏外壳 + `wry`（WebView2）的原生子窗口。
//!
//! ## 为什么是原生子窗口
//!
//! WebView2 只有两种嵌法：`WS_CHILD` 子窗口（wry 的 `build_as_child`）或
//! `ICoreWebView2CompositionController` 的视觉树。后者没有 HWND，等于要自己把鼠标 /
//! 键盘 / IME / DPI 全手工转发进去，工程量远超一个 Pane。所以走子窗口，并给
//! `vendor/gpui-pre-windows` 打了一行补丁（合成目标不再置顶），否则整条交换链会盖在
//! 子窗口上面，网页永远看不见。
//!
//! ## 代价：Airspace
//!
//! 子窗口永远浮在 GPUI 画的内容之上，所以凡是「盖在它上面」的东西都得让它先躲开：
//! 不在活跃 Tab（`set_active(false)`）、命令面板 / 快捷键速查 / 原始请求（都是对话框）、
//! 下拉菜单（`gpui_base::GlobalState::is_in_deferred_context` 就是「当前有 Popover 打开」）、
//! 设置页 / 审查页 / 回退浮层（`ChatApp` 自己的标记）。判据在 prepaint 里算一次，
//! 位置 / 可见性跟上次写进去的值比一遍，变了才跨进程调用。
//!
//! ## 焦点在网页里时的快捷键
//!
//! 子窗口拿到键盘焦点后，按键走的是 WebView2 自己的窗口过程，GPUI 一条也收不到，
//! `Ctrl+K` / `Ctrl+;` / `Ctrl+\`` 这类全局快捷键会突然失灵。所以建好 WebView2 时挂一次
//! `AcceleratorKeyPressed`，把「按住 Ctrl 或 Alt」的组合键按当前键盘布局翻成
//! [`Keystroke`] 再 `Window::dispatch_keystroke` 回 GPUI；GPUI 真处理了才 `Handled(true)`，
//! 没人接的键仍归网页（不然网页连自己的 `Ctrl+C` 都用不了）。
//! 转发只在消息回调里做，那一层 App 没被借出（`AsyncApp::update_window` 是 `try_borrow_mut`，
//! 忙就返回 Err 并原样让给网页），不会打崩。
//!
//! ## 创建时机
//!
//! wry 建 WebView2 时用 `webview2_com::wait_with_pump`，会**泵掉所有消息**。GPUI 的
//! `App` 是 `RefCell`，但消息回调用的是 `try_borrow_mut`（忙就丢消息，不 panic），
//! `draw_window` 本身也有重入守卫，所以在绘制栈里泵消息不会崩，只会丢掉那一小段时间的输入。
//! 为了连这点代价都省掉，创建放进前台任务（`spawn_in` + `update_in`），那时已经退出绘制栈。

use super::browser_agent;
use super::{ClaudesktopPane, PaneKind};
use crate::app::ChatApp;
use crate::app::browser_bridge::DesktopBrowserBridge;
use crate::theme::rgb;
use crate::theme::*;
use claudesktop_core::browser::{
    BrowserCommand, BrowserControlState, BrowserResponse, BrowserTarget,
};
use futures::channel::oneshot;
use gpui_base::dock::{Panel, PanelEvent, PanelState};
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::{PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

/// 地址栏空着时的落地页：本地空白页，不联网
const START_URL: &str = "about:blank";

/// WebView2 的用户数据目录名（放系统数据目录下；写 exe 旁边在只读安装目录会直接失败）
const DATA_DIR: &str = "webview2";

/// 物理矩形（父窗口客户区像素）：`wry::Rect` 的坐标是枚举，自己存一份平铺的更好比
type Physical = (i32, i32, u32, u32);

pub(crate) struct BrowserPane {
    app: WeakEntity<ChatApp>,
    /// 构造时就拿好的桥接层。指令从 `ChatApp::on_browser_bridge_event` 里下发，那时
    /// `ChatApp` 正被借出，再 `app.read(cx)` 取桥接会 double lease 直接崩（v0.26.1 刷新即闪退）。
    bridge: Option<Arc<DesktopBrowserBridge>>,
    focus_handle: FocusHandle,
    /// 地址栏（Pane 自己的输入框，不抢主输入框）
    address: Entity<InputState>,
    /// 当前地址：地址栏回车、页面内跳转都会更新它，退出时靠它恢复
    url: String,
    /// 最近一次已知页面标题（「交还 Agent」时回传）
    page_title: String,
    /// 页内跳转（点链接 / 重定向）由导航回调写进这里，下一帧取走更新地址栏
    seen: Rc<RefCell<Option<String>>>,
    webview: Option<WebView>,
    /// 已经排过一次创建（防止每帧都排）
    creating: bool,
    /// 建不起来的原因（缺 WebView2 运行时最常见），画在占位底上
    error: Option<SharedString>,
    /// 上一次量到的正文区物理矩形
    body: Option<Physical>,
    /// 上一次写给 WebView2 的值：没变就不跨进程调用
    applied: Option<(Physical, bool)>,
    /// 是不是所在 Tab 的活跃页（切走时立刻把子窗口藏起来）
    active: bool,
    /// Agent 控权状态（控制蓝色边框、顶部「Agent 控制中」与底部「接管」气泡）
    control_state: BrowserControlState,
    /// 无头截图预览覆盖状态（`CLAUDESKTOP_OPEN=browser-agent|browser-takeover`）
    debug_preview: Option<BrowserControlState>,
    /// 等待页面加载完成（`PageLoadEvent::Finished`）的回调列表
    load_waiters: Vec<oneshot::Sender<()>>,
    /// WebView2 尚在初始化期间到达的操控指令队列
    pending_cmds: Vec<(u64, BrowserCommand)>,
}

impl BrowserPane {
    pub(crate) fn new(
        app: WeakEntity<ChatApp>,
        bridge: Option<Arc<DesktopBrowserBridge>>,
        url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        super::follow_hub(app.clone(), cx);
        let pane = cx.weak_entity();
        let app_reg = app.clone();
        cx.defer(move |cx| {
            if let Some(app) = app_reg.upgrade() {
                app.update(cx, |app, _| app.register_browser_pane(pane));
            }
        });
        let url = url.unwrap_or_default();
        let address = address_input(&url, window, cx);
        Self {
            app,
            bridge,
            focus_handle: cx.focus_handle(),
            address,
            url,
            page_title: String::new(),
            seen: Rc::new(RefCell::new(None)),
            webview: None,
            creating: false,
            error: None,
            body: None,
            applied: None,
            active: true,
            control_state: BrowserControlState::Idle,
            debug_preview: None,
            load_waiters: Vec::new(),
            pending_cmds: Vec::new(),
        }
    }

    pub(crate) fn set_control_state(&mut self, state: BrowserControlState, cx: &mut Context<Self>) {
        self.control_state = state;
        if let Some(webview) = &self.webview {
            browser_agent::sync_overlay_state(webview, &self.control_state);
        }
        cx.notify();
    }

    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn set_debug_preview(
        &mut self,
        url: String,
        title: String,
        state: BrowserControlState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.url = url.clone();
        self.page_title = title;
        self.address.update(cx, |input, cx| input.set_value(url, window, cx));
        self.debug_preview = Some(state);
        cx.notify();
    }

    pub(crate) fn current_page_info(&self) -> (String, String) {
        (self.url.clone(), self.page_title.clone())
    }

    pub(crate) fn cancel_pending_command(&mut self, req_id: u64) {
        self.pending_cmds.retain(|(id, _)| *id != req_id);
    }

    pub(crate) fn enqueue_command(
        &mut self,
        req_id: u64,
        cmd: BrowserCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.webview.is_some() {
            self.dispatch_to_webview(req_id, cmd, window, cx);
            return;
        }
        if let Some(err) = &self.error {
            if let Some(bridge) = self.bridge() {
                bridge.complete_command(req_id, BrowserResponse::Err(err.to_string()));
            }
            return;
        }
        if headless() {
            if let Some(bridge) = self.bridge() {
                bridge.complete_command(
                    req_id,
                    BrowserResponse::Err("Headless mode does not start WebView2".into()),
                );
            }
            return;
        }
        self.pending_cmds.push((req_id, cmd));
        self.start_webview(window, cx);
    }

    fn bridge(&self) -> Option<Arc<DesktopBrowserBridge>> {
        self.bridge.clone()
    }

    fn on_page_loaded(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if !url.is_empty() && url != self.url {
            self.url = url.clone();
            self.address.update(cx, |state, cx| state.set_value(url, window, cx));
        }
        if let Some(webview) = &self.webview {
            browser_agent::sync_overlay_state(webview, &self.control_state);
        }
        for waiter in self.load_waiters.drain(..) {
            let _ = waiter.send(());
        }
        cx.notify();
    }

    fn dispatch_to_webview(
        &mut self,
        req_id: u64,
        cmd: BrowserCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bridge) = self.bridge() else { return };
        cx.spawn_in(window, async move |this, cx| {
            let resp = Self::run_command_async(this.clone(), bridge.clone(), req_id, cmd, cx).await;
            if let Some(resp) = resp {
                if let BrowserResponse::Ok { url, title, .. } = &resp {
                    let u = url.clone();
                    let t = title.clone();
                    let _ = this.update_in(cx, |pane, window, cx| {
                        if !u.is_empty() && u != pane.url {
                            pane.url = u.clone();
                            pane.address.update(cx, |state, cx| state.set_value(u, window, cx));
                        }
                        if !t.is_empty() {
                            pane.page_title = t;
                        }
                        cx.notify();
                    });
                }
                bridge.complete_command(req_id, resp);
            }
        })
        .detach();
    }

    async fn await_rx<T>(rx: oneshot::Receiver<Result<T, String>>) -> Result<T, String> {
        match rx.await {
            Ok(res) => res,
            Err(_) => Err("Browser callback channel dropped".into()),
        }
    }

    async fn eval_in_pane(
        this: &WeakEntity<Self>,
        cx: &mut AsyncWindowContext,
        js: String,
    ) -> Result<String, String> {
        let rx = this
            .update(cx, |pane, _| {
                pane.webview
                    .as_ref()
                    .map(|wv| browser_agent::eval_script_rx(wv, &js))
                    .ok_or_else(|| "Browser WebView is not ready".to_string())
            })
            .map_err(|_| "Browser pane closed".to_string())??;
        Self::await_rx(rx).await
    }

    async fn page_info_in_pane(
        this: &WeakEntity<Self>,
        cx: &mut AsyncWindowContext,
    ) -> (String, String) {
        let fallback = this.update(cx, |pane, _| pane.current_page_info()).unwrap_or_default();
        let Ok(raw) = Self::eval_in_pane(
            this,
            cx,
            "({ url: location.href || '', title: document.title || '' })".into(),
        )
        .await
        else {
            return fallback;
        };
        match browser_agent::unwrap_eval_json::<browser_agent::PageInfoPayload>(&raw) {
            Ok(info) => (info.url, info.title),
            Err(_) => fallback,
        }
    }

    async fn resolve_target_in_pane(
        this: &WeakEntity<Self>,
        cx: &mut AsyncWindowContext,
        target: &BrowserTarget,
        focus: bool,
    ) -> Result<(f64, f64, String), String> {
        if let BrowserTarget::Point { x, y } = target {
            return Ok((*x, *y, format!("point ({x:.0}, {y:.0})")));
        }
        let js = browser_agent::resolve_target_js(target, focus)
            .ok_or_else(|| "Unsupported target".to_string())?;
        let raw = Self::eval_in_pane(this, cx, js).await?;
        browser_agent::parse_point_result(&raw)
    }

    async fn run_command_async(
        this: WeakEntity<Self>,
        bridge: Arc<DesktopBrowserBridge>,
        req_id: u64,
        cmd: BrowserCommand,
        cx: &mut AsyncWindowContext,
    ) -> Option<BrowserResponse> {
        let cancelled = || !bridge.is_in_flight(req_id);
        if cancelled() {
            return None;
        }
        match cmd {
            BrowserCommand::Snapshot | BrowserCommand::Navigate { url: None } => {
                match Self::eval_in_pane(&this, cx, browser_agent::SNAPSHOT_JS.into()).await {
                    Ok(raw) => match browser_agent::format_snapshot(&raw) {
                        Ok((text, url, title)) => {
                            Some(BrowserResponse::Ok { text, url, title, image: None })
                        }
                        Err(e) => Some(BrowserResponse::Err(e)),
                    },
                    Err(e) => Some(BrowserResponse::Err(e)),
                }
            }
            BrowserCommand::Navigate { url: Some(url) } => {
                let load_rx = match this.update(cx, |pane, _| {
                    let wv = pane
                        .webview
                        .as_ref()
                        .ok_or_else(|| "Browser WebView is not ready".to_string())?;
                    wv.load_url(&url).map_err(|e| format!("Failed to navigate to {url}: {e}"))?;
                    let (tx, rx) = oneshot::channel();
                    pane.load_waiters.push(tx);
                    Ok::<_, String>(rx)
                }) {
                    Ok(Ok(rx)) => rx,
                    Ok(Err(e)) => return Some(BrowserResponse::Err(e)),
                    Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                };
                let timeout = cx.background_executor().timer(Duration::from_secs(12));
                let _ = futures::future::select(load_rx, timeout).await;
                if cancelled() {
                    return None;
                }
                cx.background_executor().timer(Duration::from_millis(250)).await;
                if cancelled() {
                    return None;
                }
                match Self::eval_in_pane(&this, cx, browser_agent::SNAPSHOT_JS.into()).await {
                    Ok(raw) => match browser_agent::format_snapshot(&raw) {
                        Ok((text, u, t)) => {
                            Some(BrowserResponse::Ok { text, url: u, title: t, image: None })
                        }
                        Err(e) => Some(BrowserResponse::Err(e)),
                    },
                    Err(e) => Some(BrowserResponse::Err(e)),
                }
            }
            BrowserCommand::Back | BrowserCommand::Forward => {
                let js = if matches!(cmd, BrowserCommand::Back) {
                    "history.back()"
                } else {
                    "history.forward()"
                };
                let _ = this.update(cx, |pane, _| {
                    if let Some(wv) = &pane.webview {
                        let _ = wv.evaluate_script(js);
                    }
                });
                cx.background_executor().timer(Duration::from_millis(350)).await;
                if cancelled() {
                    return None;
                }
                match Self::eval_in_pane(&this, cx, browser_agent::SNAPSHOT_JS.into()).await {
                    Ok(raw) => match browser_agent::format_snapshot(&raw) {
                        Ok((text, u, t)) => {
                            Some(BrowserResponse::Ok { text, url: u, title: t, image: None })
                        }
                        Err(e) => Some(BrowserResponse::Err(e)),
                    },
                    Err(e) => Some(BrowserResponse::Err(e)),
                }
            }
            BrowserCommand::Reload => {
                let load_rx = match this.update(cx, |pane, _| {
                    let wv = pane
                        .webview
                        .as_ref()
                        .ok_or_else(|| "Browser WebView is not ready".to_string())?;
                    let _ = wv.evaluate_script("location.reload()");
                    let (tx, rx) = oneshot::channel();
                    pane.load_waiters.push(tx);
                    Ok::<_, String>(rx)
                }) {
                    Ok(Ok(rx)) => rx,
                    Ok(Err(e)) => return Some(BrowserResponse::Err(e)),
                    Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                };
                let timeout = cx.background_executor().timer(Duration::from_secs(12));
                let _ = futures::future::select(load_rx, timeout).await;
                if cancelled() {
                    return None;
                }
                cx.background_executor().timer(Duration::from_millis(250)).await;
                if cancelled() {
                    return None;
                }
                match Self::eval_in_pane(&this, cx, browser_agent::SNAPSHOT_JS.into()).await {
                    Ok(raw) => match browser_agent::format_snapshot(&raw) {
                        Ok((text, u, t)) => {
                            Some(BrowserResponse::Ok { text, url: u, title: t, image: None })
                        }
                        Err(e) => Some(BrowserResponse::Err(e)),
                    },
                    Err(e) => Some(BrowserResponse::Err(e)),
                }
            }
            BrowserCommand::Screenshot { full_page } => {
                let _ = this.update(cx, |pane, _| {
                    if let Some(wv) = &pane.webview {
                        browser_agent::set_hidden_for_capture(wv, true);
                    }
                });
                cx.background_executor().timer(Duration::from_millis(60)).await;
                let params = if full_page {
                    r#"{"format":"png","captureBeyondViewport":true}"#
                } else {
                    r#"{"format":"png"}"#
                };
                let rx = match this.update(cx, |pane, _| {
                    pane.webview
                        .as_ref()
                        .map(|wv| browser_agent::call_cdp_rx(wv, "Page.captureScreenshot", params))
                        .ok_or_else(|| "Browser WebView is not ready".to_string())
                }) {
                    Ok(Ok(rx)) => rx,
                    Ok(Err(e)) => {
                        let _ = this.update(cx, |pane, _| {
                            if let Some(wv) = &pane.webview {
                                browser_agent::set_hidden_for_capture(wv, false);
                            }
                        });
                        return Some(BrowserResponse::Err(e));
                    }
                    Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                };
                let res = Self::await_rx(rx).await;
                let _ = this.update(cx, |pane, _| {
                    if let Some(wv) = &pane.webview {
                        browser_agent::set_hidden_for_capture(wv, false);
                    }
                });
                if cancelled() {
                    return None;
                }
                match res {
                    Ok(json) => {
                        let (url, title) = Self::page_info_in_pane(&this, cx).await;
                        Some(browser_agent::build_screenshot_response(&json, url, title))
                    }
                    Err(e) => Some(BrowserResponse::Err(e)),
                }
            }
            BrowserCommand::Click { target } => {
                let (x, y, desc) =
                    match Self::resolve_target_in_pane(&this, cx, &target, false).await {
                        Ok(pt) => pt,
                        Err(e) => return Some(BrowserResponse::Err(e)),
                    };
                if cancelled() {
                    return None;
                }
                let rxs = match this.update(cx, |pane, _| {
                    let wv = pane
                        .webview
                        .as_ref()
                        .ok_or_else(|| "Browser WebView is not ready".to_string())?;
                    browser_agent::set_overlay_shield(wv, false);
                    browser_agent::flash_click(wv, x, y);
                    Ok::<_, String>(browser_agent::dispatch_cdp_click_rxs(wv, x, y))
                }) {
                    Ok(Ok(rxs)) => rxs,
                    Ok(Err(e)) => return Some(BrowserResponse::Err(e)),
                    Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                };
                let mut click_err = None;
                for rx in rxs {
                    if let Err(e) = Self::await_rx(rx).await {
                        click_err = Some(e);
                    }
                }
                let _ = this.update(cx, |pane, _| {
                    if let Some(wv) = &pane.webview {
                        browser_agent::set_overlay_shield(wv, true);
                    }
                });
                if let Some(e) = click_err {
                    return Some(BrowserResponse::Err(e));
                }
                if cancelled() {
                    return None;
                }
                cx.background_executor().timer(Duration::from_millis(250)).await;
                if cancelled() {
                    return None;
                }
                let (url, title) = Self::page_info_in_pane(&this, cx).await;
                Some(BrowserResponse::Ok {
                    text: format!(
                        "Clicked {desc} at ({x:.0}, {y:.0})\nCurrent page: {title} ({url})"
                    ),
                    url,
                    title,
                    image: None,
                })
            }
            BrowserCommand::Type { target, text, clear, submit } => {
                if let Some(target) = target {
                    let (x, y, _) =
                        match Self::resolve_target_in_pane(&this, cx, &target, true).await {
                            Ok(pt) => pt,
                            Err(e) => return Some(BrowserResponse::Err(e)),
                        };
                    if cancelled() {
                        return None;
                    }
                    let rxs = match this.update(cx, |pane, _| {
                        let wv = pane
                            .webview
                            .as_ref()
                            .ok_or_else(|| "Browser WebView is not ready".to_string())?;
                        browser_agent::set_overlay_shield(wv, false);
                        Ok::<_, String>(browser_agent::dispatch_cdp_click_rxs(wv, x, y))
                    }) {
                        Ok(Ok(rxs)) => rxs,
                        Ok(Err(e)) => return Some(BrowserResponse::Err(e)),
                        Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                    };
                    for rx in rxs {
                        let _ = Self::await_rx(rx).await;
                    }
                    let _ = this.update(cx, |pane, _| {
                        if let Some(wv) = &pane.webview {
                            browser_agent::set_overlay_shield(wv, true);
                        }
                    });
                }
                if cancelled() {
                    return None;
                }
                if clear {
                    let _ = Self::eval_in_pane(&this, cx, browser_agent::clear_active_js().into())
                        .await;
                }
                let params = serde_json::json!({ "text": text }).to_string();
                let rx = match this.update(cx, |pane, _| {
                    pane.webview
                        .as_ref()
                        .map(|wv| browser_agent::call_cdp_rx(wv, "Input.insertText", &params))
                        .ok_or_else(|| "Browser WebView is not ready".to_string())
                }) {
                    Ok(Ok(rx)) => rx,
                    Ok(Err(e)) => return Some(BrowserResponse::Err(e)),
                    Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                };
                if let Err(e) = Self::await_rx(rx).await {
                    return Some(BrowserResponse::Err(e));
                }
                if cancelled() {
                    return None;
                }
                if submit {
                    let rxs = match this.update(cx, |pane, _| {
                        pane.webview
                            .as_ref()
                            .map(|wv| browser_agent::dispatch_cdp_key_rxs(wv, "Enter"))
                            .ok_or_else(|| "Browser WebView is not ready".to_string())
                    }) {
                        Ok(Ok(rxs)) => rxs,
                        Ok(Err(e)) => return Some(BrowserResponse::Err(e)),
                        Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                    };
                    for rx in rxs {
                        if let Err(e) = Self::await_rx(rx).await {
                            return Some(BrowserResponse::Err(e));
                        }
                    }
                    cx.background_executor().timer(Duration::from_millis(220)).await;
                } else {
                    cx.background_executor().timer(Duration::from_millis(160)).await;
                }
                if cancelled() {
                    return None;
                }
                let (url, title) = Self::page_info_in_pane(&this, cx).await;
                let suffix = if submit { " and pressed Enter" } else { "" };
                Some(BrowserResponse::Ok {
                    text: format!(
                        "Typed {} character(s){suffix}\nCurrent page: {title} ({url})",
                        text.chars().count()
                    ),
                    url,
                    title,
                    image: None,
                })
            }
            BrowserCommand::PressKey { key } => {
                let rxs = match this.update(cx, |pane, _| {
                    pane.webview
                        .as_ref()
                        .map(|wv| browser_agent::dispatch_cdp_key_rxs(wv, &key))
                        .ok_or_else(|| "Browser WebView is not ready".to_string())
                }) {
                    Ok(Ok(rxs)) => rxs,
                    Ok(Err(e)) => return Some(BrowserResponse::Err(e)),
                    Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                };
                for rx in rxs {
                    if let Err(e) = Self::await_rx(rx).await {
                        return Some(BrowserResponse::Err(e));
                    }
                }
                if cancelled() {
                    return None;
                }
                cx.background_executor().timer(Duration::from_millis(160)).await;
                let (url, title) = Self::page_info_in_pane(&this, cx).await;
                Some(BrowserResponse::Ok {
                    text: format!("Pressed key {key}\nCurrent page: {title} ({url})"),
                    url,
                    title,
                    image: None,
                })
            }
            BrowserCommand::Scroll { delta_x, delta_y, target } => {
                let js = browser_agent::scroll_js(delta_x, delta_y, target.as_ref());
                match Self::eval_in_pane(&this, cx, js).await {
                    Ok(raw) => Some(browser_agent::parse_scroll_result(&raw, delta_x, delta_y)),
                    Err(e) => Some(BrowserResponse::Err(e)),
                }
            }
            BrowserCommand::Eval { script } => {
                let params = serde_json::json!({
                    "expression": script,
                    "awaitPromise": true,
                    "returnByValue": true,
                })
                .to_string();
                let rx = match this.update(cx, |pane, _| {
                    pane.webview
                        .as_ref()
                        .map(|wv| browser_agent::call_cdp_rx(wv, "Runtime.evaluate", &params))
                        .ok_or_else(|| "Browser WebView is not ready".to_string())
                }) {
                    Ok(Ok(rx)) => rx,
                    Ok(Err(e)) => return Some(BrowserResponse::Err(e)),
                    Err(_) => return Some(BrowserResponse::Err("Browser pane closed".into())),
                };
                match Self::await_rx(rx).await {
                    Ok(raw) => {
                        let (url, title) = Self::page_info_in_pane(&this, cx).await;
                        Some(browser_agent::parse_cdp_eval(&raw, url, title))
                    }
                    Err(e) => Some(BrowserResponse::Err(e)),
                }
            }
        }
    }

    // ---------- 起 WebView2 ----------

    /// 换窗口时地址栏也要重建（`InputState` 绑着旧 `Window`）
    fn rebuild_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address = address_input(&self.url, window, cx);
    }

    /// 把键盘焦点放进地址栏（新开浏览器 Pane 时直接可输网址）
    pub(crate) fn focus_address(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |state, cx| state.focus(window, cx));
    }

    /// 排一次创建；真正的构建在前台任务里做（见文件头「创建时机」）。
    fn start_webview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating || self.webview.is_some() || self.error.is_some() || headless() {
            return;
        }
        // 拿不到原生窗口（无头测试平台）时 build_as_child 会返回错误，走 error 分支即可
        self.creating = true;
        cx.spawn_in(window, async move |this, cx| {
            // 让出一拍：退出绘制栈后再建，泵消息不会和正在绘制的帧抢渲染器
            cx.background_executor().timer(Duration::ZERO).await;
            let _ = this.update_in(cx, |pane, window, cx| pane.build_webview(window, cx));
        })
        .detach();
    }

    fn build_webview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.creating = false;
        if self.webview.is_some() || headless() {
            return;
        }
        let Some(dir) = data_dir() else {
            let msg = "找不到可写的用户数据目录";
            self.error = Some(msg.into());
            if let Some(bridge) = self.bridge() {
                for (req_id, _) in self.pending_cmds.drain(..) {
                    bridge.complete_command(req_id, BrowserResponse::Err(msg.into()));
                }
            }
            cx.notify();
            return;
        };
        let urlish = if self.url.is_empty() { START_URL.to_string() } else { self.url.clone() };
        let (x, y, w, h) = self.body.unwrap_or((0, 0, 1, 1));
        let seen = self.seen.clone();
        // 页内跳转也要唤醒界面（地址栏 / Tab 标题才跟得上）。回调在 WebView2 的消息里跑，
        // 只能 try_borrow 拿 App：建窗口那一下 App 正被借走，这时宁可不唤醒也不能 panic。
        let pane_nav = cx.entity().downgrade();
        let notify_app_nav = std::cell::RefCell::new(cx.to_async());
        let notify_window = window.window_handle();

        let pane_load = cx.entity().downgrade();
        let notify_app_load = std::cell::RefCell::new(cx.to_async());

        let app_ipc = self.app.clone();
        let pane_ipc = cx.entity().downgrade();
        let notify_app_ipc = std::cell::RefCell::new(cx.to_async());

        let mut context = WebContext::new(Some(dir));
        let built = WebViewBuilder::new_with_web_context(&mut context)
            .with_url(urlish)
            .with_focused(false)
            .with_bounds(Rect {
                position: PhysicalPosition::new(x, y).into(),
                size: PhysicalSize::new(w.max(1), h.max(1)).into(),
            })
            .with_background_color((0, 0, 0, 0))
            .with_initialization_script(browser_agent::OVERLAY_INIT_JS)
            .with_navigation_handler(move |url| {
                if let Ok(mut slot) = seen.try_borrow_mut() {
                    *slot = Some(url);
                }
                if let Ok(mut app) = notify_app_nav.try_borrow_mut() {
                    let _ = app.update_window(notify_window, |_, _, cx| {
                        if let Some(pane) = pane_nav.upgrade() {
                            pane.update(cx, |_, cx| cx.notify());
                        }
                    });
                }
                true
            })
            .with_on_page_load_handler(move |event, url| {
                if matches!(event, PageLoadEvent::Finished)
                    && let Ok(mut app) = notify_app_load.try_borrow_mut()
                {
                    let _ = app.update_window(notify_window, |_, window, cx| {
                        if let Some(pane) = pane_load.upgrade() {
                            pane.update(cx, |pane, cx| pane.on_page_loaded(url, window, cx));
                        }
                    });
                }
            })
            .with_ipc_handler(move |req| {
                #[derive(serde::Deserialize)]
                struct IpcMsg {
                    #[serde(rename = "type")]
                    kind: String,
                }
                let Ok(msg) = serde_json::from_str::<IpcMsg>(req.body()) else {
                    return;
                };
                if let Ok(mut app) = notify_app_ipc.try_borrow_mut() {
                    let _ = app.update_window(notify_window, |_, _, cx| {
                        let Some(app) = app_ipc.upgrade() else { return };
                        let page = pane_ipc
                            .upgrade()
                            .map(|pane| pane.read(cx).current_page_info())
                            .unwrap_or_default();
                        app.update(cx, |app, cx| match msg.kind.as_str() {
                            "takeover" => app.browser_takeover(cx),
                            "handback" => app.browser_handback(page.0, page.1, cx),
                            "stop" => app.browser_stop_takeover(cx),
                            _ => {}
                        });
                    });
                }
            })
            .build_as_child(&*window);
        match built {
            Ok(webview) => {
                // 焦点进网页后按键不再经过 GPUI，建好就把组合键接回来（见文件头）
                let focus = self.focus_handle.clone();
                install_accelerators(&webview, window, &focus, cx);
                browser_agent::sync_overlay_state(&webview, &self.control_state);
                self.webview = Some(webview);
                self.applied = None;
                let queued = std::mem::take(&mut self.pending_cmds);
                for (req_id, cmd) in queued {
                    self.dispatch_to_webview(req_id, cmd, window, cx);
                }
                cx.notify();
            }
            Err(err) => {
                let msg = format!("WebView2 启动失败：{err}");
                self.error = Some(msg.clone().into());
                if let Some(bridge) = self.bridge() {
                    for (req_id, _) in self.pending_cmds.drain(..) {
                        bridge.complete_command(req_id, BrowserResponse::Err(msg.clone()));
                    }
                }
                cx.notify();
            }
        }
    }

    /// prepaint 量到的正文区 + 这一帧该不该露面。值没变就不碰 WebView2。
    fn on_body(&mut self, rect: Physical, covered: bool, window: &Window) {
        let was_visible = self.applied.map(|(_, visible)| visible);
        self.body = Some(rect);
        let visible = self.active && !covered;
        let next = (rect, visible);
        if self.applied == Some(next) {
            return;
        }
        if let Some(webview) = &self.webview {
            let _ = webview.set_bounds(Rect {
                position: PhysicalPosition::new(rect.0, rect.1).into(),
                size: PhysicalSize::new(rect.2.max(1), rect.3.max(1)).into(),
            });
            let _ = webview.set_visible(visible);
            if was_visible == Some(true) && !visible {
                return_gui_focus(window);
            }
            self.applied = Some(next);
        }
    }

    // ---------- 导航 ----------

    /// 地址栏回车：裸域名补 `https://`，其余当搜索词
    fn navigate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.address.read(cx).value().trim().to_string();
        if typed.is_empty() {
            return;
        }
        let target = normalize_url(&typed);
        self.url = target.clone();
        if let Some(webview) = &self.webview {
            let _ = webview.load_url(&target);
        }
        self.address.update(cx, |state, cx| state.set_value(target, window, cx));
        cx.notify();
    }

    fn run_js(&mut self, js: &str, cx: &mut Context<Self>) {
        if let Some(webview) = &self.webview {
            let _ = webview.evaluate_script(js);
        }
        cx.notify();
    }

    // ---------- 地址栏按钮 ----------

    fn nav_button(&self, id: &'static str, icon: IconAll, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id((id, cx.entity_id()))
            .h_full()
            .flex_shrink_0()
            .px_1()
            .flex()
            .items_center()
            .rounded_md()
            .text_color(rgb(INK_SOFT))
            .hover(|d| d.bg(rgb(HOVER)).text_color(rgb(INK)))
            .child(Icon::new(icon).small())
            .on_click(cx.listener(move |this, _, _, cx| {
                let js = match id {
                    "browser-back" => "history.back()",
                    "browser-forward" => "history.forward()",
                    _ => "location.reload()",
                };
                this.run_js(js, cx);
            }))
            .into_any_element()
    }
}

impl ClaudesktopPane for BrowserPane {
    fn pane_kind(&self) -> PaneKind {
        PaneKind::Browser
    }

    fn icon(&self, _cx: &App) -> IconAll {
        IconAll::Globe
    }

    fn title(&self, _cx: &App) -> SharedString {
        host_of(&self.url).map_or_else(|| PaneKind::Browser.title(), |host| host.into())
    }

    /// 换窗口（弹出 / 吸回）：WebView2 绑死在创建时的 HWND 上，只能丢掉等下一帧重建；
    /// 地址栏的 `InputState` 同样绑着旧 `Window`（焦点 / 测量 / IME 都在那边），一并重建。
    fn on_window_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.webview = None;
        self.applied = None;
        self.body = None;
        self.active = true;
        self.creating = false;
        self.rebuild_address(window, cx);
        self.start_webview(window, cx);
    }
}

impl Panel for BrowserPane {
    fn panel_name(&self) -> &'static str {
        PaneKind::Browser.panel_name()
    }

    /// 切走 Tab：子窗口必须立刻藏起来，否则它会浮在别的 Pane 上面
    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if let Some(webview) = &self.webview {
            let _ = webview.set_visible(active);
            if !active {
                return_gui_focus(window);
            }
        }
        // 记下来，免得下一帧又原样写一遍
        if let Some((rect, _)) = self.applied {
            self.applied = Some((rect, active));
        }
        cx.notify();
    }

    fn dump(&self, _cx: &App) -> PanelState {
        super::pane_state(PaneKind::Browser, serde_json::json!({ "url": self.url }))
    }

    /// 关掉 Pane：立刻放掉 WebView2（连同它的子窗口和渲染进程），并通知桥接层结束等待
    fn on_removed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.webview = None;
        self.applied = None;
        self.creating = false;
        self.pending_cmds.clear();
        self.load_waiters.clear();
        if let Some(bridge) = self.bridge() {
            bridge.pane_closed();
        }
        return_gui_focus(window);
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for BrowserPane {}

impl Focusable for BrowserPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BrowserPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 懒起：一进来就排一次创建（真正的构建在前台任务里）
        if self.webview.is_none() && !self.creating && self.error.is_none() {
            self.start_webview(window, cx);
        }
        // 页面自己跳走过：把地址栏跟上（改别的实体放这轮之后，别在 render 里做）
        if let Some(url) = self.seen.borrow_mut().take()
            && url != self.url
        {
            self.url = url.clone();
            let address = self.address.clone();
            window.defer(cx, move |window, cx| {
                address.update(cx, |state, cx| state.set_value(url, window, cx));
            });
        }

        let address = self.address.clone();
        let error = self.error.clone();
        let has_webview = self.webview.is_some();
        let show_debug_surface = !has_webview && self.debug_preview.is_some();
        let show_bar_fallback = !has_webview && !show_debug_surface;
        let effective_state = self.debug_preview.as_ref().unwrap_or(&self.control_state).clone();
        let is_controlling = effective_state.is_controlling();
        let is_takeover = effective_state.is_takeover();
        let app_for_bar = self.app.clone();
        let pane_for_bar = cx.entity().downgrade();

        let chrome = h_flex()
            .h(px(30.))
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_2()
            .border_b_1()
            .border_color(rgb(LINE))
            .bg(rgb(CARD))
            .child(self.nav_button("browser-back", IconAll::ChevronLeft, cx))
            .child(self.nav_button("browser-forward", IconAll::ChevronRight, cx))
            .child(self.nav_button("browser-reload", IconAll::RotateCw, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .px_1()
                    .child(Input::new(&address).appearance(false).bordered(false).small()),
            )
            .child(
                div()
                    .id(("browser-go", cx.entity_id()))
                    .h_full()
                    .flex_shrink_0()
                    .px_1()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .text_color(rgb(INK_SOFT))
                    .hover(|d| d.bg(rgb(HOVER)).text_color(rgb(INK)))
                    .child(Icon::new(IconAll::ArrowUpRight).small())
                    .on_click(cx.listener(|this, _, window, cx| this.navigate(window, cx))),
            )
            .when(is_controlling && show_bar_fallback, |d| {
                let app = app_for_bar.clone();
                d.child(
                    div()
                        .id(("browser-bar-takeover", cx.entity_id()))
                        .flex_shrink_0()
                        .px_2()
                        .py(px(2.))
                        .rounded_full()
                        .bg(rgb(BROWSER_GLOW_DEEP))
                        .text_color(rgb(WHITE))
                        .text_size(TEXT_META)
                        .font_weight(FontWeight::SEMIBOLD)
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(BROWSER_GLOW)))
                        .child("接管")
                        .on_click(move |_, _, cx| {
                            if let Some(app) = app.upgrade() {
                                app.update(cx, |app, cx| app.browser_takeover(cx));
                            }
                        }),
                )
            })
            .when(is_takeover && show_bar_fallback, |d| {
                let app_hand = app_for_bar.clone();
                let pane_hand = pane_for_bar.clone();
                let app_stop = app_for_bar.clone();
                d.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id(("browser-bar-handback", cx.entity_id()))
                                .px_2()
                                .py(px(2.))
                                .rounded_full()
                                .bg(rgb(BROWSER_GLOW_DEEP))
                                .text_color(rgb(WHITE))
                                .text_size(TEXT_META)
                                .font_weight(FontWeight::SEMIBOLD)
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(BROWSER_GLOW)))
                                .child("交还 Agent")
                                .on_click(move |_, _, cx| {
                                    let info = pane_hand
                                        .upgrade()
                                        .map(|p| p.read(cx).current_page_info())
                                        .unwrap_or_default();
                                    if let Some(app) = app_hand.upgrade() {
                                        app.update(cx, |app, cx| {
                                            app.browser_handback(info.0, info.1, cx)
                                        });
                                    }
                                }),
                        )
                        .child(
                            div()
                                .id(("browser-bar-stop", cx.entity_id()))
                                .px_2()
                                .py(px(2.))
                                .rounded_full()
                                .bg(rgb(SAND))
                                .text_color(rgb(INK))
                                .text_size(TEXT_META)
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(SELECTED)))
                                .child("停止")
                                .on_click(move |_, _, cx| {
                                    if let Some(app) = app_stop.upgrade() {
                                        app.update(cx, |app, cx| app.browser_stop_takeover(cx));
                                    }
                                }),
                        ),
                )
            });

        // 正文区：WebView2 是原生子窗口，这里只画「它不在时」的占位底；
        // 无头预览（`debug_preview`）下绘制完整页面骨架 + 蓝光边框 + 顶部/底部气泡供验收。
        let placeholder: Option<SharedString> = match (&error, has_webview, show_debug_surface) {
            (Some(error), _, _) => Some(error.clone()),
            (None, false, true) => None,
            (None, false, false) if headless() => Some("无头模式不启动浏览器".into()),
            (None, false, false) => Some("正在启动 WebView2…".into()),
            (None, true, _) => None,
        };
        let glow_shadow = {
            let mut color: Hsla = rgb(BROWSER_GLOW).into();
            color.a = 0.42;
            vec![BoxShadow::new(px(0.), px(0.), color).blur_radius(px(8.)).spread_radius(px(1.))]
        };
        let app = self.app.clone();
        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(rgb(PAPER))
            .when(is_controlling, |d| d.border_2().border_color(rgb(BROWSER_GLOW)))
            // 点正文区把键盘焦点交给网页。只挂在正文上：挂在包着地址栏的外层会把
            // 「点地址栏」的点击冒泡到这里，光标一进去就被抢回 WebView2。
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                    if let Some(webview) = &this.webview {
                        let _ = webview.focus();
                    }
                    cx.notify();
                }),
            )
            .on_prepaint({
                let handle = cx.entity();
                move |bounds, window, cx| {
                    let scale = window.scale_factor();
                    // 蓝光框占位 2px，原生 WebView2 内缩 2px 让 GPUI 蓝框始终可见
                    let inset = if is_controlling { (2. * scale).round() as i32 } else { 0 };
                    let rect: Physical = (
                        (f32::from(bounds.origin.x) * scale).round() as i32 + inset,
                        (f32::from(bounds.origin.y) * scale).round() as i32 + inset,
                        ((f32::from(bounds.size.width) * scale).round() as i32 - inset * 2).max(1)
                            as u32,
                        ((f32::from(bounds.size.height) * scale).round() as i32 - inset * 2).max(1)
                            as u32,
                    );
                    // 盖在子窗口上面的东西：对话框（命令面板等）+ 下拉菜单 + Dock 拖拽的落点预览
                    let covered = window.has_active_dialog(cx)
                        || cx.has_active_drag()
                        || gpui_base::GlobalState::is_in_deferred_context(cx)
                        || app.upgrade().is_some_and(|app| {
                            let app = app.read(cx);
                            app.settings_open || app.review.is_some() || app.rewind.is_some()
                        });
                    handle.update(cx, |pane, _| pane.on_body(rect, covered, window));
                }
            })
            .when_some(placeholder, |d, text| {
                d.child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px_6()
                        .text_size(TEXT_SMALL)
                        .text_color(rgb(INK_FAINT))
                        .child(text),
                )
            })
            .when(show_debug_surface, |d| {
                d.child(render_debug_browser_surface(
                    &self.url,
                    &self.page_title,
                    &effective_state,
                    &glow_shadow,
                ))
            });

        div()
            .id(("browser-pane", cx.entity_id()))
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .v_flex()
            .child(chrome)
            .child(body)
    }
}

/// 无头截图预览用的内置浏览器模拟页面 + 蓝光边框 + 顶部/底部状态气泡。
fn render_debug_browser_surface(
    url: &str,
    title: &str,
    state: &BrowserControlState,
    glow_shadow: &[BoxShadow],
) -> AnyElement {
    let pill_bg = rgba(0x0F1622DD);
    let pill_border = rgba(0x3B9BFF88);
    let neutral_bg = rgba(0x18181CD8);
    let neutral_border = rgba(0xFFFFFF33);
    let controlling = state.is_controlling();
    let takeover = state.is_takeover();
    let heading = if title.is_empty() { "示例页面" } else { title };
    let subtitle = if url.is_empty() { "https://example.com" } else { url };

    let mock_page = v_flex()
        .size_full()
        .p_6()
        .pt_12()
        .gap_4()
        .bg(rgb(PAPER))
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(TEXT_LEAD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(INK))
                        .child(heading.to_string()),
                )
                .child(
                    div()
                        .text_size(TEXT_SMALL)
                        .text_color(rgb(INK_SOFT))
                        .child(subtitle.to_string()),
                ),
        )
        .child(
            v_flex()
                .p_4()
                .gap_2p5()
                .rounded_lg()
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(CARD))
                .child(div().w(px(220.)).h(px(10.)).rounded_full().bg(rgb(SAND_ACTIVE)))
                .child(div().w(px(300.)).h(px(8.)).rounded_full().bg(rgb(SAND)))
                .child(div().w(px(260.)).h(px(8.)).rounded_full().bg(rgb(SAND)))
                .child(
                    h_flex()
                        .pt_2()
                        .gap_2()
                        .child(
                            div()
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(CORAL_DEEP))
                                .text_color(rgb(ON_ACCENT))
                                .text_size(TEXT_SMALL)
                                .child("主要操作"),
                        )
                        .child(
                            div()
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(SAND))
                                .text_color(rgb(INK_SOFT))
                                .text_size(TEXT_SMALL)
                                .child("次级操作"),
                        ),
                ),
        );

    let top_pill = if controlling {
        Some(
            h_flex()
                .items_center()
                .gap_2()
                .px_3p5()
                .py_1p5()
                .rounded_full()
                .bg(pill_bg)
                .border_1()
                .border_color(pill_border)
                .shadow(glow_shadow.to_vec())
                .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(rgb(BROWSER_GLOW)))
                .child(
                    div()
                        .text_size(TEXT_SMALL)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(WHITE))
                        .child("Agent 控制中"),
                )
                .into_any_element(),
        )
    } else if takeover {
        Some(
            h_flex()
                .items_center()
                .gap_2()
                .px_3p5()
                .py_1p5()
                .rounded_full()
                .bg(neutral_bg)
                .border_1()
                .border_color(neutral_border)
                .shadow(float_shadow())
                .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(rgb(INK_FAINT)))
                .child(
                    div()
                        .text_size(TEXT_SMALL)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(WHITE))
                        .child("已接管"),
                )
                .into_any_element(),
        )
    } else {
        None
    };

    let bottom_pill = if controlling {
        Some(
            h_flex()
                .items_center()
                .px_4()
                .py_2()
                .rounded_full()
                .bg(pill_bg)
                .border_1()
                .border_color(pill_border)
                .shadow(glow_shadow.to_vec())
                .child(
                    div()
                        .text_size(TEXT_SMALL)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(WHITE))
                        .child("接管"),
                )
                .into_any_element(),
        )
    } else if takeover {
        Some(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .px_4()
                        .py_2()
                        .rounded_full()
                        .bg(rgb(BROWSER_GLOW_DEEP))
                        .border_1()
                        .border_color(pill_border)
                        .shadow(float_shadow())
                        .text_size(TEXT_SMALL)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(WHITE))
                        .child("交还 Agent"),
                )
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_full()
                        .bg(neutral_bg)
                        .border_1()
                        .border_color(neutral_border)
                        .shadow(float_shadow())
                        .text_size(TEXT_SMALL)
                        .text_color(rgb(WHITE))
                        .child("停止"),
                )
                .into_any_element(),
        )
    } else {
        None
    };

    div()
        .relative()
        .size_full()
        .child(mock_page)
        .when(controlling, |d| {
            let mut halo1: Hsla = rgb(BROWSER_GLOW).into();
            halo1.a = 0.45;
            let mut halo2: Hsla = rgb(BROWSER_GLOW).into();
            halo2.a = 0.20;
            let mut halo3: Hsla = rgb(BROWSER_GLOW).into();
            halo3.a = 0.09;
            d.child(div().absolute().inset_0().border_2().border_color(rgb(BROWSER_GLOW)))
                .child(div().absolute().inset(px(2.)).border(px(3.)).border_color(halo1))
                .child(div().absolute().inset(px(5.)).border(px(5.)).border_color(halo2))
                .child(div().absolute().inset(px(10.)).border(px(6.)).border_color(halo3))
        })
        .when_some(top_pill, |d, pill| {
            d.child(
                div()
                    .absolute()
                    .top(px(14.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(pill),
            )
        })
        .when_some(bottom_pill, |d, pill| {
            d.child(
                div()
                    .absolute()
                    .bottom(px(18.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(pill),
            )
        })
        .into_any_element()
}

impl ChatApp {
    /// `Ctrl+Shift+B`：起一块（或聚焦已有的）浏览器 Pane（默认落右侧检视区）。
    pub(crate) fn open_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_or_focus_browser_pane(true, window, cx);
    }

    /// Agent 操控或调试预览时确保右侧浏览器 Pane 存在并可见（不抢地址栏焦点）。
    pub(crate) fn ensure_browser_pane_for_agent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<BrowserPane> {
        self.open_or_focus_browser_pane(false, window, cx)
    }

    fn open_or_focus_browser_pane(
        &mut self,
        focus_address: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<BrowserPane> {
        // 先确保右侧检视区处于展开状态：否则从折叠态聚焦 / 写入 Right 会藏在折叠栏里
        if !self.right_panel.open {
            self.right_panel.open = true;
            self.sync_right_dock(window, cx);
        }
        let dock = self.dock.clone();
        if self.focus_pane_of_kind(PaneKind::Browser, window, cx)
            && let Some(existing) = self.browser_pane.as_ref().and_then(|p| p.upgrade())
        {
            dock.update(cx, |dock, cx| {
                if dock.has_dock(gpui_base::dock::DockPlacement::Right)
                    && !dock.is_dock_open(gpui_base::dock::DockPlacement::Right)
                {
                    dock.toggle_dock(gpui_base::dock::DockPlacement::Right, window, cx);
                }
            });
            if focus_address {
                existing.update(cx, |pane, cx| pane.focus_address(window, cx));
            }
            return existing;
        }
        let app = cx.entity().downgrade();
        let bridge = Some(self.browser_bridge.clone());
        let pane = cx.new(|cx| BrowserPane::new(app, bridge, None, window, cx));
        self.browser_pane = Some(pane.downgrade());
        let handle = std::sync::Arc::new(super::PaneHandle::new(pane.clone()))
            as std::sync::Arc<dyn gpui_base::dock::PanelView>;
        dock.update(cx, |dock, cx| {
            dock.add_panel_view(handle, gpui_base::dock::DockPlacement::Right, None, window, cx);
            // 聊天空间下 `sync_right_dock` 保持右栏收起，但主动开浏览器时仍应展开右侧区
            if dock.has_dock(gpui_base::dock::DockPlacement::Right)
                && !dock.is_dock_open(gpui_base::dock::DockPlacement::Right)
            {
                dock.toggle_dock(gpui_base::dock::DockPlacement::Right, window, cx);
            }
        });
        if focus_address {
            pane.update(cx, |pane, cx| pane.focus_address(window, cx));
        }
        cx.notify();
        pane
    }
}

/// 地址栏：建 `InputState` + 回车导航的订阅。首建和换窗口都走它，
// 因为 `InputState` 绑着创建时的 `Window`（焦点 / 测量 / IME 都在那边）。
fn address_input(
    url: &str,
    window: &mut Window,
    cx: &mut Context<BrowserPane>,
) -> Entity<InputState> {
    let address = cx.new(|cx| InputState::new(window, cx).placeholder("输入网址或搜索…"));
    // 地址栏回车 = 导航（和右侧 → 按钮等价）
    cx.subscribe_in(
        &address,
        window,
        |this: &mut BrowserPane, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { secondary, .. } if !secondary) {
                this.navigate(window, cx);
            }
        },
    )
    .detach();
    if !url.is_empty() {
        address.update(cx, |state, cx| state.set_value(url.to_string(), window, cx));
    }
    address
}

// ---------- 快捷键透传 ----------

/// 挂 `AcceleratorKeyPressed`：焦点在网页里时把工作区级组合键交回 GPUI。
///
/// 只在 GPUI 真处理了才 `Handled(true)`，其余（`Ctrl+C`、页面自己的快捷键）原样留给网页。
#[cfg(target_os = "windows")]
fn install_accelerators(
    webview: &WebView,
    window: &mut Window,
    focus: &FocusHandle,
    cx: &mut Context<BrowserPane>,
) {
    use webview2_com::AcceleratorKeyPressedEventHandler;
    use wry::WebViewExtWindows as _;

    let mut app = cx.to_async();
    let handle = window.window_handle();
    let focus = focus.clone();
    let mut token = 0i64;
    // SAFETY: controller() 来自建好的 WebView2；回调只在这一条 webview 的键事件里跑，
    // 且 App 是 try_borrow（忙则放弃转发），不会与绘制栈抢借用。
    unsafe {
        let _ = webview.controller().add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let Some(keystroke) = shortcut_of(&args) else {
                    return Ok(());
                };
                let consumed = app
                    .update_window(handle, |_, window, cx| {
                        // 先让 GPUI 的焦点落到 Pane 自己身上：点进网页时鼠标被 WebView2
                        // 的子窗口截走，GPUI 的焦点还停在主输入框上，直接分发会让
                        // Ctrl+V / Ctrl+Z 改到聊天草稿；Pane 不是输入框，它只会把键往
                        // 上冒到 ChatApp 键上下文。
                        focus.focus(window, cx);
                        let consumed = window.dispatch_keystroke(keystroke, cx);
                        if consumed {
                            // GPUI 收下了这条键，系统键盘焦点还在子窗口上：
                            // 交还主窗口，否则用户接着打字会打进网页
                            return_gui_focus(window);
                        }
                        consumed
                    })
                    .unwrap_or(false);
                if consumed {
                    // `Handled` 是 propget（读回 WebView2 的当前值），设置要用 SetHandled
                    let _ = args.SetHandled(true);
                }
                Ok(())
            })),
            &mut token,
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn install_accelerators(
    _: &WebView,
    _: &mut Window,
    _: &FocusHandle,
    _: &mut Context<BrowserPane>,
) {
}

/// 把系统键盘焦点从 WebView2 子窗口交还主窗口的客户区
#[cfg(target_os = "windows")]
fn return_gui_focus(window: &Window) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(window) else {
        return;
    };
    if let raw_window_handle::RawWindowHandle::Win32(win32) = handle.as_raw() {
        let hwnd = HWND(win32.hwnd.get() as *mut _);
        // SAFETY: hwnd 是 GPUI 自己的窗口（同线程），只在它已是前台且焦点被子窗口拿走时收回
        unsafe {
            if GetForegroundWindow() == hwnd && GetFocus() != hwnd {
                let _ = SetFocus(Some(hwnd));
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn return_gui_focus(_: &Window) {}

/// 这一条按键要不要交给 GPUI：只接「按住 Ctrl 或 Alt」的组合键，纯打字留给网页。
#[cfg(target_os = "windows")]
fn shortcut_of(
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2AcceleratorKeyPressedEventArgs,
) -> Option<Keystroke> {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};

    let mut kind = Default::default();
    // SAFETY: args 在这个回调里有效
    unsafe { args.KeyEventKind(&mut kind).ok()? };
    if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN {
        return None;
    }
    let mut vk = 0u32;
    // SAFETY: 同上
    unsafe { args.VirtualKey(&mut vk).ok()? };
    // SAFETY: GetKeyState 只是查当前线程的键状态
    let down = |vk: u16| unsafe { GetKeyState(vk as i32) } < 0;
    let modifiers = Modifiers {
        control: down(VK_CONTROL.0),
        alt: down(VK_MENU.0),
        shift: down(VK_SHIFT.0),
        ..Modifiers::none()
    };
    if !modifiers.control && !modifiers.alt {
        return None;
    }
    Some(Keystroke { modifiers, key: key_name(vk)?, key_char: None })
}

/// 虚拟键 → GPUI 认的键名。走 `MapVirtualKeyW` 跟着用户的键盘布局走，
/// 不写死「VK 0xBA 就是分号」这种美式键盘假设。
#[cfg(target_os = "windows")]
fn key_name(vk: u32) -> Option<String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_CHAR, MapVirtualKeyW};

    // SAFETY: 纯查表，不改任何状态
    let raw = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_CHAR) };
    // 最高位表示死键（等下一个键才出字符），这种不转发
    if raw & 0x8000_0000 != 0 {
        return None;
    }
    let ch = char::from_u32(raw & 0xFFFF)?;
    if !ch.is_ascii() || ch.is_ascii_control() {
        return None;
    }
    Some(ch.to_ascii_lowercase().to_string())
}

/// `CLAUDESKTOP_HEADLESS` / 截图模式下不拉 WebView2：验收和截图不该起 Edge 进程
fn headless() -> bool {
    ["CLAUDESKTOP_SCREENSHOT", "CLAUDESKTOP_HEADLESS"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| v != "0"))
}

/// WebView2 用户数据目录：跟设置同一个数据根，不写 exe 旁边
fn data_dir() -> Option<PathBuf> {
    let base = claudesktop_core::default_data_dir().ok()?;
    let dir = base.join(DATA_DIR);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// 地址栏输入 → 真正的 URL：带 scheme 的原样用，本机地址补 `http://`，
/// 像域名的补 `https://`，其余当搜索词
fn normalize_url(typed: &str) -> String {
    if typed.contains("://") || typed.starts_with("about:") || typed.starts_with("file:") {
        return typed.to_string();
    }
    let looks_like_host =
        !typed.contains(char::is_whitespace) && (typed.contains('.') || is_local(typed));
    if looks_like_host {
        // 本地 dev server 基本跑 plain http，补 https 会直接连不上
        let scheme = if is_local(typed) { "http" } else { "https" };
        return format!("{scheme}://{typed}");
    }
    // 搜索：不做「猜你想搜什么」的追踪，直接走关键词页
    format!("https://duckduckgo.com/?q={}", percent_encode(typed))
}

/// 本机地址：`localhost` / `localhost:3000` / `127.0.0.1:8080` / `[::1]:3000`
fn is_local(typed: &str) -> bool {
    let authority = typed.split('/').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        // IPv6 字面量：[::1]:3000
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

/// 查询串编码：ASCII 里除了保留字符原样，其余（中文、空格）都转义
fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 3);
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// URL 里的主机名，用来当 Pane 标题
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    (!host.is_empty() && url != "about:blank").then(|| host.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui_kit::*` 把 gpui 的 `test` 宏也带进来了，裸 `#[test]` 会展开成无限递归
    #[core::prelude::v1::test]
    fn address_bar_input_becomes_a_url() {
        assert_eq!(normalize_url("example.com"), "https://example.com");
        assert_eq!(normalize_url("https://example.com/a"), "https://example.com/a");
        // 带空格的一律当搜索词
        assert!(normalize_url("rust borrow checker").starts_with("https://duckduckgo.com/?q="));
        // 中文必须百分号编码，不能原样塞进查询串
        assert!(!normalize_url("生命周期").contains('生'));
    }

    #[core::prelude::v1::test]
    fn local_dev_servers_get_plain_http() {
        // 本机地址补 https 会直接连不上（dev server 基本没有证书）
        assert_eq!(normalize_url("localhost"), "http://localhost");
        assert_eq!(normalize_url("localhost:3000"), "http://localhost:3000");
        assert_eq!(normalize_url("LOCALHOST:8080/app"), "http://LOCALHOST:8080/app");
        assert_eq!(normalize_url("127.0.0.1:5173"), "http://127.0.0.1:5173");
        assert_eq!(normalize_url("[::1]:3000"), "http://[::1]:3000");
        // 普通站点仍是 https
        assert_eq!(normalize_url("example.com:8443"), "https://example.com:8443");
        // 带空格的 localhost 不是地址，是搜索词
        assert!(normalize_url("localhost 端口").starts_with("https://duckduckgo.com/?q="));
    }

    #[core::prelude::v1::test]
    fn title_falls_back_to_the_host() {
        assert_eq!(host_of("https://example.com/a/b").as_deref(), Some("example.com"));
        assert_eq!(host_of("https://user@example.com:8080/x").as_deref(), Some("example.com"));
        assert_eq!(host_of("about:blank"), None);
    }
}
