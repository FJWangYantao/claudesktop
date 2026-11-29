//! 本地控制接口的 GPUI 侧：把 HTTP 动作落到会话上，并管理 `wait=true` 的等待者。
//!
//! 所有入口都在主线程（`on_kernel_event` 那个异步接收任务的同款结构），
//! 绝不阻塞：等一轮结束时只登记 [`ControlWaiter`] + 一个单次超时定时器。

use super::*;
use crate::control::*;
use claudesktop_core::{FormValueView, PromptImage, QuestionAnswer, SessionKind};
use std::sync::mpsc::SyncSender;

/// `wait=true` 的等待形态。
#[derive(Clone, Copy)]
enum WaiterKind {
    /// 刚发出一条消息，等这一轮结束
    Send,
    /// 刚应答了审批 / 提问，等这一轮接着跑完
    Resume,
}

pub(super) struct ControlWaiter {
    id: u64,
    /// 会话令牌（删会话后下标会错位，只认令牌）
    token: u64,
    reply: Option<SyncSender<HttpResponse>>,
    kind: WaiterKind,
}

impl ChatApp {
    /// 按设置启停本地控制接口（默认关：不监听、不起线程、不写发现文件）。
    pub(crate) fn sync_control_server(&mut self, cx: &mut Context<Self>) {
        if !self.settings.control_api {
            if self.control_server.take().is_some() {
                self.control_error = None;
                self.fail_control_waiters(503, "控制接口已关闭");
            }
            return;
        }
        if self.control_server.is_some() {
            return;
        }
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<ControlEnvelope>();
        match ControlServerHandle::start(tx) {
            Ok(server) => {
                self.control_server = Some(server);
                self.control_error = None;
                cx.spawn(async move |this, cx| {
                    while let Some(envelope) = rx.next().await {
                        if this
                            .update(cx, |app, cx| app.handle_control_envelope(envelope, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(err) => {
                self.control_error = Some(format!("本地控制接口启动失败：{err}"));
                eprintln!("[control] 启动失败：{err}");
            }
        }
        cx.notify();
    }

    /// 执行一件控制请求。任何一步失败都回一个带 `error` 的 JSON。
    fn handle_control_envelope(&mut self, mut envelope: ControlEnvelope, cx: &mut Context<Self>) {
        let _trace = envelope.probe.begin();
        // 把动作取出来（占位换掉），`envelope` 本身还完整，最后统一由它回话
        let action = std::mem::replace(&mut envelope.action, ControlAction::Health);
        match action {
            ControlAction::Health => {
                let sessions = self.sessions.iter().filter(|s| !s.ephemeral).count();
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "version": 1,
                    "app_version": env!("CARGO_PKG_VERSION"),
                    "pid": std::process::id(),
                    "active_token": self.sessions.get(self.active).map(|s| s.token),
                    "session_count": sessions,
                })));
            }
            ControlAction::ListSessions => {
                let active = self.sessions.get(self.active).map(|s| s.token);
                let sessions: Vec<_> = self
                    .sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| !s.ephemeral)
                    .map(|(idx, _)| self.control_session_value(idx, 0))
                    .collect();
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "active_token": active,
                    "sessions": sessions,
                })));
            }
            ControlAction::CreateSession(req) => {
                let result = self.control_create_session(req, cx);
                match result {
                    Ok(idx) => {
                        let body = serde_json::json!({
                            "ok": true,
                            "session": self.control_session_value(idx, 0),
                        });
                        envelope.respond(HttpResponse::created(body));
                    }
                    Err((status, message)) => {
                        envelope.respond(HttpResponse::error(status, message))
                    }
                }
            }
            ControlAction::GetSession { id, messages, load } => {
                let Some(idx) = self.control_session_index(&id) else {
                    envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
                    return;
                };
                if load {
                    self.ensure_history_loaded(idx, cx);
                }
                let body = self.control_session_value(idx, messages);
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "session": body,
                })));
            }
            ControlAction::SendMessage { id, req } => {
                self.control_send_message(envelope, id, req, cx);
            }
            ControlAction::StopSession { id } => {
                let Some(idx) = self.control_session_index(&id) else {
                    envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
                    return;
                };
                if self.stop_session_at(idx, cx).is_none() {
                    envelope.respond(HttpResponse::error(409, "托管子会话不能从外部停止"));
                    return;
                }
                // 控制接口的停止 = 这一轮作废：排队消息和自动续跑一并清掉，
                // 不然停下之后它们又会自己跑起来
                self.sessions[idx].autoprompt = None;
                self.sessions[idx].queued.clear();
                self.persist_queued(idx, cx);
                self.notify_control_waiters();
                let body = self.control_session_value(idx, 0);
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "stopped": true,
                    "session": body,
                })));
            }
            ControlAction::Permission { id, req } => {
                self.control_permission(envelope, id, req, cx);
            }
            ControlAction::Question { id, req } => {
                self.control_question(envelope, id, req, cx);
            }
        }
        cx.notify();
    }

    // ---------- 动作实现 ----------

    fn control_create_session(
        &mut self,
        req: CreateSessionRequest,
        cx: &mut Context<Self>,
    ) -> Result<usize, (u16, String)> {
        let kind = match req.kind.as_deref() {
            None | Some("code") => SessionKind::Code,
            Some("chat") => SessionKind::Chat,
            Some(other) => return Err((400, format!("未知的 kind `{other}`"))),
        };
        let kernel = match req.kernel.as_deref().map(str::trim) {
            None | Some("") => self.settings.kernel_for_space(crate::settings::Space::of(kind)),
            Some("builtin") => KernelChoice::Builtin,
            Some("demo") => KernelChoice::Demo,
            Some(other) => match other.strip_prefix("acp:") {
                Some(id) => {
                    if self.settings.acp.get(id).is_none() {
                        return Err((400, format!("没有启用的 ACP 档案 `{id}`")));
                    }
                    KernelChoice::Acp(id.to_string())
                }
                None => return Err((400, format!("未知的 kernel `{other}`"))),
            },
        };
        let cwd = match req.cwd.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(dir) => {
                let dir = PathBuf::from(dir);
                if !dir.is_absolute() {
                    return Err((400, "cwd 必须是绝对路径".into()));
                }
                if !dir.is_dir() {
                    return Err((400, format!("cwd 不存在或不是目录：{}", dir.display())));
                }
                dir
            }
            None => self.new_session_dir(kind),
        };
        if kind == SessionKind::Chat && kernel != KernelChoice::Builtin {
            return Err((400, "聊天会话只能用自研内核".into()));
        }
        let idx = self.open_session_of(kernel, cwd, kind);
        if let Some(mode) = req.mode.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            let s = &mut self.sessions[idx];
            s.pending_mode = Some(mode.to_string());
            if let Some(i) = s.modes.iter().position(|entry| entry.id == mode) {
                s.permission_mode = i;
            }
        }
        let idx = if req.activate {
            self.activate_session(idx, cx);
            // 激活可能回收上一个空白会话；活跃下标已经随之调整。
            self.active
        } else {
            idx
        };
        self.sync_sidebar(cx);
        Ok(idx)
    }

    fn control_send_message(
        &mut self,
        envelope: ControlEnvelope,
        id: String,
        req: SendMessageRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.control_session_index(&id) else {
            envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
            return;
        };
        if self.refuse_managed(idx, cx) {
            envelope.respond(HttpResponse::error(409, "托管子会话不能从外部发送消息"));
            return;
        }
        if req.text.trim().is_empty() && req.images.is_empty() {
            envelope.respond(HttpResponse::error(400, "text 不能为空"));
            return;
        }
        let wait_timeout = req.wait_timeout();
        let idx = if req.activate {
            self.activate_session(idx, cx);
            self.active
        } else {
            idx
        };
        let prompt = UserPrompt {
            text: req.text,
            images: req
                .images
                .into_iter()
                .map(|image| PromptImage { media_type: image.media_type, data: image.data })
                .collect(),
            attachments: Vec::new(),
        };
        let busy = self.sessions[idx].busy
            || self.sessions[idx].stopping
            || self.sessions[idx].kernel_rewinding;
        if busy && !req.queue {
            envelope
                .respond(HttpResponse::error(409, "会话正在运行；传 queue=true 排队，或先停止"));
            return;
        }
        if !self.sessions[idx].history_loaded {
            self.ensure_history_loaded(idx, cx);
        }
        if busy {
            // queue=true：和输入框里忙时发的消息一样进队列
            match QueuedPrompt::from_prompt(prompt) {
                Ok(queued) => {
                    self.sessions[idx].queued.push(queued);
                    self.persist_queued(idx, cx);
                }
                Err(error) => {
                    envelope.respond(HttpResponse::error(400, error));
                    return;
                }
            }
            if req.wait {
                self.push_control_waiter(envelope, idx, WaiterKind::Send, wait_timeout, cx);
            } else {
                let body = self.control_session_value(idx, 0);
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "queued": true,
                    "session": body,
                })));
            }
            return;
        }
        if !self.submit_to(idx, prompt, cx) {
            envelope
                .respond(HttpResponse::error(409, "消息没有发出去（内核不可用或会话还没就绪）"));
            return;
        }
        if req.wait {
            self.push_control_waiter(envelope, idx, WaiterKind::Send, wait_timeout, cx);
        } else {
            let body = self.control_session_value(idx, 0);
            envelope.respond(HttpResponse::ok(serde_json::json!({
                "ok": true,
                "accepted": true,
                "session": body,
            })));
        }
    }

    fn control_permission(
        &mut self,
        envelope: ControlEnvelope,
        id: String,
        req: PermissionRequest,
        cx: &mut Context<Self>,
    ) {
        let wait_timeout = req.wait_timeout();
        let Some(idx) = self.control_session_index(&id) else {
            envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
            return;
        };
        let Some(item_idx) = self.control_pending_permission(idx, req.request_id) else {
            envelope
                .respond(HttpResponse::error(409, "没有待应答的权限请求（或 request_id 不匹配）"));
            return;
        };
        let choice = if req.cancel {
            None
        } else {
            let options = match &self.sessions[idx].transcript[item_idx] {
                ChatItem::Permission { options, .. } => options,
                _ => {
                    envelope.respond(HttpResponse::error(409, "权限请求已经收尾"));
                    return;
                }
            };
            let picked = match (&req.option_id, &req.kind) {
                (Some(option_id), _) => options.iter().find(|option| &option.id == option_id),
                (None, Some(kind)) => options.iter().find(|option| &option.kind == kind),
                (None, None) => None,
            };
            match picked {
                Some(option) => Some((option.id.clone(), option.name.clone())),
                None => {
                    envelope.respond(HttpResponse::error(
                        400,
                        "请给 option_id（或 kind）并确保它在这条请求的选项里",
                    ));
                    return;
                }
            }
        };
        self.resolve_permission_in(idx, item_idx, choice, cx);
        if req.wait {
            self.push_control_waiter(envelope, idx, WaiterKind::Resume, wait_timeout, cx);
        } else {
            let body = self.control_session_value(idx, 0);
            envelope.respond(HttpResponse::ok(serde_json::json!({
                "ok": true,
                "resolved": true,
                "session": body,
            })));
        }
    }

    fn control_question(
        &mut self,
        envelope: ControlEnvelope,
        id: String,
        req: QuestionRequest,
        cx: &mut Context<Self>,
    ) {
        let wait_timeout = req.wait_timeout();
        let Some(idx) = self.control_session_index(&id) else {
            envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
            return;
        };
        let Some(item_idx) = self.control_pending_question(idx, req.request_id) else {
            envelope.respond(HttpResponse::error(409, "没有待回答的提问（或 request_id 不匹配）"));
            return;
        };
        let answer = match req.action.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            Some("self_answer") => QuestionAnswer::SelfAnswer,
            Some("model_decides") => QuestionAnswer::ModelDecides,
            Some("cancel") => QuestionAnswer::Cancelled,
            Some("answers") if req.answers.is_none() => {
                envelope.respond(HttpResponse::error(400, "action=answers 需要给 answers"));
                return;
            }
            Some("answers") | None if req.answers.is_some() => {
                let questions = match &self.sessions[idx].transcript[item_idx] {
                    ChatItem::Question { questions, answer: None, .. } => questions,
                    _ => {
                        envelope.respond(HttpResponse::error(409, "提问已经收尾"));
                        return;
                    }
                };
                let answers = match serde_json::from_value::<Vec<claudesktop_core::QuestionResponse>>(
                    req.answers.clone().unwrap_or_default(),
                ) {
                    Ok(answers) => answers,
                    Err(err) => {
                        envelope
                            .respond(HttpResponse::error(400, format!("answers 格式不对：{err}")));
                        return;
                    }
                };
                if answers.len() != questions.len() {
                    envelope.respond(HttpResponse::error(
                        400,
                        format!("answers 要给 {} 项（每题一个回答）", questions.len()),
                    ));
                    return;
                }
                if let Some((i, n)) = questions.iter().enumerate().find_map(|(i, q)| {
                    answers[i]
                        .selected
                        .iter()
                        .copied()
                        .find(|n| *n >= q.options.len())
                        .map(|n| (i, n))
                }) {
                    envelope.respond(HttpResponse::error(
                        400,
                        format!("第 {} 题的选项下标 {n} 超出范围", i + 1),
                    ));
                    return;
                }
                // 每题至少要有选中的选项或一句自定义回答，空答案等于没答
                if let Some(i) = answers.iter().position(|answer| answer.is_empty()) {
                    envelope.respond(HttpResponse::error(
                        400,
                        format!("第 {} 题既没选选项也没有自定义回答", i + 1),
                    ));
                    return;
                }
                QuestionAnswer::Answers { answers }
            }
            Some("choices") if req.choices.is_none() => {
                envelope.respond(HttpResponse::error(400, "action=choices 需要给 choices"));
                return;
            }
            Some("choices") | None if req.choices.is_some() => {
                let choices = req.choices.clone().unwrap_or_default();
                let questions = match &self.sessions[idx].transcript[item_idx] {
                    ChatItem::Question { questions, answer: None, .. } => questions,
                    _ => {
                        envelope.respond(HttpResponse::error(409, "提问已经收尾"));
                        return;
                    }
                };
                if choices.len() != questions.len() {
                    envelope.respond(HttpResponse::error(
                        400,
                        format!("choices 要给 {} 项（每题一个选项下标）", questions.len()),
                    ));
                    return;
                }
                if let Some((i, n)) = questions
                    .iter()
                    .enumerate()
                    .find_map(|(i, q)| (choices[i] >= q.options.len()).then_some((i, choices[i])))
                {
                    envelope.respond(HttpResponse::error(
                        400,
                        format!("第 {} 题的选项下标 {n} 超出范围", i + 1),
                    ));
                    return;
                }
                QuestionAnswer::Choices { choices }
            }
            Some("form") if req.form.is_none() => {
                envelope.respond(HttpResponse::error(400, "action=form 需要给 form"));
                return;
            }
            Some("form") | None if req.form.is_some() => {
                match serde_json::from_value::<Vec<FormValueView>>(
                    req.form.clone().unwrap_or_default(),
                ) {
                    Ok(values) => QuestionAnswer::Form { values },
                    Err(err) => {
                        envelope.respond(HttpResponse::error(400, format!("form 格式不对：{err}")));
                        return;
                    }
                }
            }
            Some(other) => {
                envelope.respond(HttpResponse::error(
                    400,
                    format!("未知的 action `{other}`（self_answer / model_decides / cancel / answers / choices / form）"),
                ));
                return;
            }
            None => {
                envelope.respond(HttpResponse::error(
                    400,
                    "需要 answers / choices / form / action 之一",
                ));
                return;
            }
        };
        self.answer_question_in(idx, item_idx, answer, cx);
        if req.wait {
            self.push_control_waiter(envelope, idx, WaiterKind::Resume, wait_timeout, cx);
        } else {
            let body = self.control_session_value(idx, 0);
            envelope.respond(HttpResponse::ok(serde_json::json!({
                "ok": true,
                "answered": true,
                "session": body,
            })));
        }
    }

    // ---------- 等待者 ----------

    fn push_control_waiter(
        &mut self,
        envelope: ControlEnvelope,
        idx: usize,
        kind: WaiterKind,
        timeout: Duration,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self.sessions.get(idx).map(|s| s.token) else {
            envelope.respond(HttpResponse::error(404, "会话已经关闭"));
            return;
        };
        // 条件已经满足（例如内核立刻回了结束）：直接回，不登记
        if !self.control_still_running(token, kind) {
            let body = self.control_session_value(idx, 0);
            envelope.respond(HttpResponse::ok(serde_json::json!({
                "ok": true,
                "timed_out": false,
                "session": body,
            })));
            return;
        }
        let id = self.control_waiter_seq;
        self.control_waiter_seq = self.control_waiter_seq.wrapping_add(1);
        self.control_waiters.push(ControlWaiter { id, token, reply: Some(envelope.reply), kind });
        // 单次超时：不轮询、不阻塞主线程；到点把等待者摘掉并回当前状态
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(timeout).await;
            let _ = this.update(cx, |app, cx| app.timeout_control_waiter(id, cx));
        })
        .detach();
    }

    /// 等待者对应的这一轮是否还在跑。
    fn control_still_running(&self, token: u64, kind: WaiterKind) -> bool {
        self.sessions
            .iter()
            .find(|s| s.token == token)
            .is_some_and(|s| waiter_still_running(s, kind))
    }

    /// 扫一遍等待者：这一轮结束（或会话被删）的回响应；流式 chunk 不打这里。
    pub(crate) fn notify_control_waiters(&mut self) {
        if self.control_waiters.is_empty() {
            return;
        }
        let _trace = crate::parallel_trace::span("control_waiters", "");
        let sessions = &self.sessions;
        let waiters = &mut self.control_waiters;
        let mut done: Vec<(SyncSender<HttpResponse>, HttpResponse)> = Vec::new();
        waiters.retain_mut(|waiter| {
            let response = match sessions.iter().find(|s| s.token == waiter.token) {
                None => Some(control_closed_response(waiter.token)),
                Some(s) if !waiter_still_running(s, waiter.kind) => {
                    Some(HttpResponse::ok(serde_json::json!({
                        "ok": true,
                        "timed_out": false,
                        "session": session_value(s, None),
                    })))
                }
                Some(_) => None,
            };
            // 只有真要收尾时才把 reply 拿出来；还在跑的等待者必须留着它，
            // 否则后续超时 / 完成都无处回话（曾经在这里把回复吞掉）
            match response {
                Some(response) => {
                    if let Some(reply) = waiter.reply.take() {
                        done.push((reply, response));
                    }
                    false
                }
                None => true,
            }
        });
        for (reply, response) in done {
            let _ = reply.send(response);
        }
    }

    fn timeout_control_waiter(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(pos) = self.control_waiters.iter().position(|w| w.id == id) else {
            return;
        };
        let waiter = self.control_waiters.remove(pos);
        let Some(reply) = waiter.reply else { return };
        let response = match self.sessions.iter().find(|s| s.token == waiter.token) {
            Some(s) => HttpResponse::ok(serde_json::json!({
                "ok": true,
                "timed_out": true,
                "session": session_value(s, None),
            })),
            None => control_closed_response(waiter.token),
        };
        let _ = reply.send(response);
        cx.notify();
    }

    /// 控制接口停止 / 窗口关闭时给还挂着的等待者一个明确的失败。
    pub(crate) fn fail_control_waiters(&mut self, status: u16, message: &str) {
        for waiter in self.control_waiters.drain(..) {
            if let Some(reply) = waiter.reply {
                let _ = reply.send(HttpResponse::error(status, message));
            }
        }
    }

    // ---------- 会话标识与序列化 ----------

    /// 路径里的 `{id}`：`active` / 进程内令牌 / 持久化 ID / 内核会话 ID（不含临时侧问会话）。
    fn control_session_index(&self, id: &str) -> Option<usize> {
        let usable = |s: &Session| !s.ephemeral;
        if id == "active" {
            return self.sessions.get(self.active).filter(|s| usable(s)).map(|_| self.active);
        }
        let token = id.parse::<u64>().ok();
        self.sessions
            .iter()
            .position(|s| usable(s) && token == Some(s.token))
            .or_else(|| {
                self.sessions
                    .iter()
                    .position(|s| usable(s) && s.meta.as_ref().is_some_and(|meta| meta.id == id))
            })
            .or_else(|| {
                self.sessions.iter().position(|s| usable(s) && s.acp_id.as_deref() == Some(id))
            })
    }

    fn control_pending_permission(&self, idx: usize, request_id: Option<u64>) -> Option<usize> {
        self.sessions[idx].transcript.iter().position(|item| match item {
            ChatItem::Permission { id, resolved: None, .. } => {
                request_id.is_none_or(|wanted| wanted == *id)
            }
            _ => false,
        })
    }

    fn control_pending_question(&self, idx: usize, request_id: Option<u64>) -> Option<usize> {
        self.sessions[idx].transcript.iter().position(|item| match item {
            ChatItem::Question { id, answer: None, .. } => {
                request_id.is_none_or(|wanted| wanted == *id)
            }
            _ => false,
        })
    }

    /// 会话 JSON；`messages > 0` 时带上最近几条用户 / 回复。
    fn control_session_value(&self, idx: usize, messages: usize) -> serde_json::Value {
        let recent = (messages > 0).then(|| recent_messages(&self.sessions[idx], messages));
        session_value(&self.sessions[idx], recent)
    }
}

/// 这一轮对等待者来说是否还没收尾。
///
/// 停在待审批 / 待提问也算「这一轮停了」：调用方拿到 `waiting_*` 后要接着代答。
/// 「排队里有消息」不算还在跑——会话空闲 / 出错 / 读完历史失败时队列不会自己消化，
/// 再等下去只会拖到超时。
fn waiter_still_running(s: &Session, kind: WaiterKind) -> bool {
    // 登录、读历史失败、外部块读不回来：这些状态下这一轮推不动了，立刻回话让调用方处理
    if s.auth.is_some() || s.history_error.is_some() || s.blocks_error.is_some() {
        return false;
    }
    let waiting_user = s.waiting_permission() || s.waiting_question();
    match kind {
        WaiterKind::Send => {
            s.autoprompt.is_some()
                || s.resuming
                || s.history_loading
                || s.stopping
                || (s.busy && !waiting_user)
        }
        WaiterKind::Resume => s.stopping || (s.busy && !waiting_user),
    }
}

fn control_closed_response(token: u64) -> HttpResponse {
    HttpResponse::ok(serde_json::json!({
        "ok": true,
        "timed_out": false,
        "closed": true,
        "session": { "token": token, "status": "closed" },
    }))
}

fn session_value(s: &Session, recent: Option<Vec<serde_json::Value>>) -> serde_json::Value {
    let status = session_status(s);
    let mut body = serde_json::json!({
        "token": s.token,
        "id": s.meta.as_ref().map(|meta| meta.id.clone()),
        "acp_id": s.acp_id,
        "title": s.title,
        "kind": match s.kind {
            SessionKind::Code => "code",
            SessionKind::Chat => "chat",
        },
        "kernel": s.kernel.key(),
        "cwd": s.cwd.display().to_string(),
        "model": s.model_label,
        "busy": s.busy,
        "status": status,
        "last_reply": s.latest_turn_reply(),
        "last_error": s.latest_turn_error(),
        "pending_permission": pending_permission_value(s),
        "pending_question": pending_question_value(s),
        "queued": s.queued.len(),
    });
    if let Some(recent) = recent {
        body["recent_messages"] = serde_json::Value::Array(recent);
    }
    body
}

fn session_status(s: &Session) -> &'static str {
    if s.waiting_permission() {
        "waiting_permission"
    } else if s.waiting_question() {
        "waiting_question"
    } else if s.stopping {
        "stopping"
    } else if s.history_loading {
        "loading"
    } else if s.resuming {
        "resuming"
    } else if s.busy {
        "running"
    } else if s.latest_turn_error().is_some() {
        "failed"
    } else {
        "idle"
    }
}

fn pending_permission_value(s: &Session) -> serde_json::Value {
    let Some(item) =
        s.transcript.iter().find(|i| matches!(i, ChatItem::Permission { resolved: None, .. }))
    else {
        return serde_json::Value::Null;
    };
    match item {
        ChatItem::Permission { id, title, options, .. } => serde_json::json!({
            "request_id": id,
            "title": title,
            "options": options
                .iter()
                .map(|option| serde_json::json!({
                    "option_id": option.id,
                    "name": option.name,
                    "kind": option.kind,
                }))
                .collect::<Vec<_>>(),
        }),
        _ => serde_json::Value::Null,
    }
}

fn pending_question_value(s: &Session) -> serde_json::Value {
    let Some(item) =
        s.transcript.iter().find(|i| matches!(i, ChatItem::Question { answer: None, .. }))
    else {
        return serde_json::Value::Null;
    };
    match item {
        ChatItem::Question { id, questions, .. } => serde_json::json!({
            "request_id": id,
            "questions": questions,
        }),
        _ => serde_json::Value::Null,
    }
}

fn recent_messages(s: &Session, limit: usize) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for item in s.transcript.iter() {
        match item {
            ChatItem::User { text, .. } => {
                out.push(serde_json::json!({ "role": "user", "text": text }));
            }
            ChatItem::Agent(text) if !text.trim().is_empty() => {
                out.push(serde_json::json!({ "role": "assistant", "text": text }));
            }
            ChatItem::Failed { message, .. } => {
                out.push(serde_json::json!({ "role": "error", "text": message }));
            }
            _ => {}
        }
    }
    if out.len() > limit {
        out.drain(..out.len() - limit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudesktop_core::{QuestionView, UserPrompt};

    fn demo_session() -> Session {
        Session::of_kind(1, KernelChoice::Demo, PathBuf::from("/proj"), SessionKind::Code)
    }

    fn a_prompt(text: &str) -> UserPrompt {
        UserPrompt { text: text.into(), images: Vec::new(), attachments: Vec::new() }
    }

    fn push_permission(s: &mut Session) {
        s.transcript.push(ChatItem::Permission {
            id: 1,
            title: "授权".into(),
            options: Vec::new(),
            resolved: None,
            tool: None,
            merged: false,
            hunks: None,
            keep: None,
        });
    }

    fn push_question(s: &mut Session) {
        s.transcript.push(ChatItem::Question {
            id: 1,
            subagent: None,
            questions: vec![QuestionView::default()],
            picks: vec![None],
            multi_picks: Vec::new(),
            text_answers: Vec::new(),
            answered: Vec::new(),
            custom_answers: Vec::new(),
            custom_selected: Vec::new(),
            cursor: 0,
            answer: None,
        });
    }

    /// `wait=true` 收尾的条件：只有这一轮真的不再自动推进时才回话。
    /// 覆盖「一直没人唤起等待者」的几种状态（排队、历史加载、续接、自动续跑、停止中、终态错误）。
    #[core::prelude::v1::test]
    fn waiter_predicate_ends_only_when_the_turn_is_really_over() {
        let mut s = demo_session();
        assert!(!waiter_still_running(&s, WaiterKind::Send));
        assert!(!waiter_still_running(&s, WaiterKind::Resume));

        // 在跑：发消息和续接都要等这一轮结束
        s.busy = true;
        assert!(waiter_still_running(&s, WaiterKind::Send));
        assert!(waiter_still_running(&s, WaiterKind::Resume));

        // 等用户应答：不是「还在跑」，等待者当场收尾（调用方自己来看待应答状态）
        push_permission(&mut s);
        assert!(!waiter_still_running(&s, WaiterKind::Send));
        assert!(!waiter_still_running(&s, WaiterKind::Resume));
        s.transcript.pop();
        push_question(&mut s);
        assert!(!waiter_still_running(&s, WaiterKind::Send));
        s.transcript.pop();
        s.busy = false;

        // 历史加载 / 内核续接 / 自动续跑：只有发消息的等待者在等
        s.history_loading = true;
        assert!(waiter_still_running(&s, WaiterKind::Send));
        assert!(!waiter_still_running(&s, WaiterKind::Resume));
        s.history_loading = false;
        s.resuming = true;
        assert!(waiter_still_running(&s, WaiterKind::Send));
        assert!(!waiter_still_running(&s, WaiterKind::Resume));
        s.resuming = false;
        s.autoprompt = Some(a_prompt("继续"));
        assert!(waiter_still_running(&s, WaiterKind::Send));
        assert!(!waiter_still_running(&s, WaiterKind::Resume));
        s.autoprompt = None;

        // 停止中：两种都等「已取消」回来
        s.stopping = true;
        assert!(waiter_still_running(&s, WaiterKind::Send));
        assert!(waiter_still_running(&s, WaiterKind::Resume));
        s.stopping = false;

        // 队列里有消息但这一轮已经结束：不挂等待（下一轮由内核事件驱动）
        s.queued.push(QueuedPrompt::from_prompt(a_prompt("排队")).expect("排队消息应能转换"));
        assert!(!waiter_still_running(&s, WaiterKind::Send));

        // 终态错误 / 登录：立刻收尾，哪怕还有自动续跑标记
        s.autoprompt = Some(a_prompt("继续"));
        s.history_error = Some("恢复失败".into());
        assert!(!waiter_still_running(&s, WaiterKind::Send));
        s.history_error = None;
        s.blocks_error = Some("显示失败".into());
        assert!(!waiter_still_running(&s, WaiterKind::Send));
        s.blocks_error = None;
        s.auth = Some(crate::model::AuthRequestView {
            methods: Vec::new(),
            message: "请登录".into(),
            busy: true,
        });
        s.busy = true;
        assert!(!waiter_still_running(&s, WaiterKind::Send));
        assert!(!waiter_still_running(&s, WaiterKind::Resume));
    }
}
