//! 本地控制接口的 GPUI 侧：把 HTTP 动作落到会话上，并管理 `wait=true` 的等待者。
//!
//! 所有入口都在主线程（`on_kernel_event` 那个异步接收任务的同款结构），
//! 绝不阻塞：等一轮结束时只登记 [`ControlWaiter`] + 一个单次超时定时器。

use super::*;
use crate::control::*;
use crate::model::ViewMode;
use crate::settings::{
    AmbientStrength, Appearance, CloseAction, CodeThemeChoice, Companion, ContentAlign, MotionPref,
    OrchestratorModel, ProviderProfile, Settings, SidebarGrouping, Space, ThemeChoice,
    WheelMotionPref,
};
use claudesktop_builtin::{
    MAX_MAX_STEPS, MIN_MAX_STEPS, ThinkingLevel, clamp_subagent_concurrency, parse_thinking_level,
};
use claudesktop_core::{FormValueView, PromptImage, QuestionAnswer, SessionKind};
use std::sync::mpsc::SyncSender;

/// `wait=true` 的等待形态。
#[derive(Clone, Copy)]
enum WaiterKind {
    /// 刚发出一条消息，等这一轮结束
    Send,
    /// 刚应答了审批 / 提问，等这一轮接着跑完
    Resume,
    /// 目标模式：即使主轮暂时让出等后台子任务，也一直等到整个目标收尾或停在人工交互
    Goal,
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
            ControlAction::Models => {
                let body = models_value(&self.settings);
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "models": body,
                })));
            }
            ControlAction::GetSettings => {
                let body = settings_value(&self.settings);
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "settings": body,
                })));
            }
            ControlAction::PatchSettings(req) => {
                self.control_patch_settings(envelope, *req, cx);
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
            ControlAction::ConfigureSession { id, req } => {
                self.control_configure_session(envelope, id, req, cx);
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
            ControlAction::GetGoal { id } => {
                let Some(idx) = self.control_session_index(&id) else {
                    envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
                    return;
                };
                let goal = goal_value(&self.sessions[idx]);
                let session = self.control_session_value(idx, 0);
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "goal": goal,
                    "session": session,
                })));
            }
            ControlAction::StartGoal { id, req } => {
                self.control_start_goal(envelope, id, req, cx);
            }
            ControlAction::ResumeGoal { id, req } => {
                self.control_resume_goal(envelope, id, req, cx);
            }
            ControlAction::StopGoal { id } => {
                self.control_stop_goal(envelope, id, cx);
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
        if req.web.is_some() && kind != SessionKind::Chat {
            return Err((400, "只有聊天会话支持 web 开关".into()));
        }
        let resolved_profile = match &req.profile {
            Some(selector) => {
                if kernel != KernelChoice::Builtin {
                    return Err((400, "只有自研内核会话支持指定 profile".into()));
                }
                Some(resolve_profile_selector(&self.settings, selector)?)
            }
            None => None,
        };
        let initial_thinking = match (&kernel, &req.thinking) {
            (KernelChoice::Builtin, Some(opt)) => Some(parse_optional_thinking(opt.as_deref())?),
            (KernelChoice::Acp(_), Some(Some(raw))) if !raw.trim().is_empty() => None,
            (KernelChoice::Acp(_), Some(_)) => {
                return Err((400, "ACP 会话需要传非空的 thinking 档位 ID".into()));
            }
            (KernelChoice::Demo, Some(_)) => {
                return Err((400, "演示回放会话不支持设置 thinking".into()));
            }
            (_, None) => None,
        };
        let idx = self.open_session_of(kernel.clone(), cwd, kind);
        if let Some(mode) = req.mode.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            let s = &mut self.sessions[idx];
            s.pending_mode = Some(mode.to_string());
            if let Some(i) = s.modes.iter().position(|entry| entry.id == mode) {
                s.permission_mode = i;
            }
        }
        if let Some(on) = req.web {
            self.toggle_web_at(idx, on, cx)?;
        }
        if let Some(profile) = resolved_profile {
            let model = match req.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                Some(m) => m.to_string(),
                None => default_model_of_profile(&self.settings.builtin.profiles[profile])
                    .ok_or_else(|| (400, "该来源还没有可用模型，请同时指定 model".to_string()))?,
            };
            self.choose_model_from_at(idx, profile, model, cx)?;
        } else if let Some(model) = req.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            self.control_apply_session_model(idx, None, model.to_string(), cx)?;
        }
        if let Some(level) = initial_thinking {
            self.choose_thinking_at(idx, level, cx)?;
        } else if let (KernelChoice::Acp(_), Some(Some(raw))) = (&kernel, &req.thinking) {
            self.sessions[idx].pending_acp_thinking = Some(raw.trim().to_string());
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

    fn control_apply_session_model(
        &mut self,
        idx: usize,
        profile: Option<&ProfileSelector>,
        model: String,
        cx: &mut Context<Self>,
    ) -> Result<(), (u16, String)> {
        let model = model.trim().to_string();
        if model.is_empty() {
            return Err((400, "model 不能为空".into()));
        }
        match self.sessions[idx].kernel.clone() {
            KernelChoice::Builtin => {
                if let Some(selector) = profile {
                    let pi = resolve_profile_selector(&self.settings, selector)?;
                    self.choose_model_from_at(idx, pi, model, cx)
                } else if self.session_executor(&self.sessions[idx]).is_some() {
                    let pi = self.sessions[idx]
                        .pending_executor
                        .as_ref()
                        .or(self.sessions[idx].builtin_executor.as_ref())
                        .or(self.settings.orchestrator.executor.as_ref())
                        .map(|c| c.profile)
                        .unwrap_or(self.settings.builtin.active);
                    self.choose_model_from_at(idx, pi, model, cx)
                } else {
                    self.choose_model_at(idx, model, cx)
                }
            }
            KernelChoice::Acp(_) => {
                if profile.is_some() {
                    return Err((400, "只有自研内核会话支持指定 profile".into()));
                }
                let resolved = if let Some(config) = self.sessions[idx]
                    .config_options
                    .iter()
                    .find(|opt| opt.category == "model" || opt.id == "model")
                {
                    if config.options.is_empty() {
                        model
                    } else if let Some(choice) =
                        config.options.iter().find(|c| c.id == model || c.name == model)
                    {
                        choice.id.clone()
                    } else {
                        return Err((400, format!("该 ACP agent 不支持模型 `{model}`")));
                    }
                } else {
                    model
                };
                self.choose_model_at(idx, resolved, cx)
            }
            KernelChoice::Demo => Err((400, "演示回放会话不支持切换模型".into())),
        }
    }

    fn control_configure_session(
        &mut self,
        envelope: ControlEnvelope,
        id: String,
        req: SessionConfigRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.control_session_index(&id) else {
            envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
            return;
        };
        if self.refuse_managed(idx, cx) {
            envelope.respond(HttpResponse::error(409, "托管子会话不能从外部修改配置"));
            return;
        }
        let idx = if req.activate {
            self.activate_session(idx, cx);
            self.active
        } else {
            idx
        };
        let result: Result<(), (u16, String)> = (|| {
            // 1. 服务商与模型
            match (&req.profile, req.model.as_deref().map(str::trim).filter(|m| !m.is_empty())) {
                (Some(selector), Some(model)) => {
                    self.control_apply_session_model(idx, Some(selector), model.to_string(), cx)?;
                }
                (Some(selector), None) => {
                    if self.sessions[idx].kernel != KernelChoice::Builtin {
                        return Err((400, "只有自研内核会话支持指定 profile".into()));
                    }
                    let pi = resolve_profile_selector(&self.settings, selector)?;
                    let model = default_model_of_profile(&self.settings.builtin.profiles[pi])
                        .ok_or_else(|| {
                            (400, "该来源还没有可用模型，请同时指定 model".to_string())
                        })?;
                    self.choose_model_from_at(idx, pi, model, cx)?;
                }
                (None, Some(model)) => {
                    self.control_apply_session_model(idx, None, model.to_string(), cx)?;
                }
                (None, None) => {
                    if req.model.is_some() {
                        return Err((400, "model 不能为空".into()));
                    }
                }
            }
            // 2. 思考档位
            if let Some(thinking) = &req.thinking {
                match self.sessions[idx].kernel {
                    KernelChoice::Builtin => {
                        let level = parse_optional_thinking(thinking.as_deref())?;
                        self.choose_thinking_at(idx, level, cx)?;
                    }
                    KernelChoice::Acp(_) => {
                        let value = thinking
                            .as_deref()
                            .map(str::trim)
                            .filter(|v| !v.is_empty())
                            .ok_or_else(|| {
                                (400, "ACP 会话需要提供具体的 thinking 档位 ID".to_string())
                            })?;
                        if self.sessions[idx].acp_thought_option().is_some() {
                            self.choose_acp_thinking_at(idx, value.to_string(), cx)?;
                        } else if self.sessions[idx].acp_id.is_none() {
                            self.sessions[idx].pending_acp_thinking = Some(value.to_string());
                        } else {
                            return Err((409, "该 ACP 会话没有可切换的思考档位".into()));
                        }
                    }
                    KernelChoice::Demo => {
                        return Err((400, "演示回放会话不支持切换思考档位".into()));
                    }
                }
            }
            // 3. 权限模式
            if let Some(mode) = req.mode.as_deref() {
                let mode = mode.trim();
                if mode.is_empty() {
                    return Err((400, "mode 不能为空".into()));
                }
                if self.sessions[idx].is_chat() {
                    return Err((400, "聊天会话没有权限模式".into()));
                }
                if let Some(i) = self.sessions[idx].modes.iter().position(|m| m.id == mode) {
                    self.choose_mode_at(idx, i, cx)?;
                } else if self.sessions[idx].acp_id.is_none() && self.sessions[idx].modes.is_empty()
                {
                    self.sessions[idx].pending_mode = Some(mode.to_string());
                } else {
                    return Err((400, format!("未知的权限模式 `{mode}`")));
                }
            }
            // 4. 聊天联网开关
            if let Some(on) = req.web {
                self.toggle_web_at(idx, on, cx)?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.sync_sidebar(cx);
                let body = self.control_session_value(idx, 0);
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "session": body,
                })));
            }
            Err((status, message)) => envelope.respond(HttpResponse::error(status, message)),
        }
    }

    fn control_patch_settings(
        &mut self,
        envelope: ControlEnvelope,
        req: PatchSettingsRequest,
        cx: &mut Context<Self>,
    ) {
        let installed =
            req.font_family.as_deref().map(str::trim).filter(|f| !f.is_empty()).map(|_| {
                crate::theme::installed_fonts(cx)
                    .iter()
                    .map(|name| name.to_string())
                    .collect::<Vec<_>>()
            });
        let patch = match validate_settings_patch(&self.settings, &req, installed.as_deref()) {
            Ok(patch) => patch,
            Err((status, message)) => {
                envelope.respond(HttpResponse::error(status, message));
                return;
            }
        };
        let mut candidate = self.settings.clone();
        patch.apply(&mut candidate);
        if let Err((status, message)) = validate_settings_candidate(&candidate, &self.cwd) {
            envelope.respond(HttpResponse::error(status, message));
            return;
        }
        let old = self.settings.clone();
        let models_changed = candidate.builtin.active != old.builtin.active
            || candidate.builtin.current().model != old.builtin.current().model
            || candidate
                .builtin
                .profiles
                .iter()
                .zip(&old.builtin.profiles)
                .any(|(a, b)| a.params.thinking != b.params.thinking)
            || candidate.subagent_model != old.subagent_model
            || candidate.subagent_thinking != old.subagent_thinking
            || candidate.chat.model != old.chat.model
            || candidate.orchestrator != old.orchestrator;
        let restart_builtin = super::settings_view::builtin_restart_needed(&old, &candidate);
        let default_changed = candidate.kernel() != old.kernel();
        let concurrency_changed = candidate.subagent_concurrency != old.subagent_concurrency;
        let appearance_changed = candidate.appearance != old.appearance;
        let font_changed = candidate.theme != old.theme
            || candidate.code_theme != old.code_theme
            || (candidate.font_scale - old.font_scale).abs() > f32::EPSILON
            || candidate.font_family != old.font_family;
        let motion_changed =
            candidate.motion != old.motion || candidate.ambient_prism != old.ambient_prism;
        let space_changed = candidate.space != old.space;
        let target_space = candidate.space;

        // 只把本次改动的字段写回磁盘，保留环境变量覆盖语义
        self.update_settings(|s| patch.apply(s));
        self.settings_rev = self.settings_rev.wrapping_add(1);
        claudesktop_builtin::request_bodies::set_enabled(self.settings.gateway_bodies);
        super::remote_image::set_auto_load(self.settings.auto_load_images);
        if appearance_changed {
            self.apply_appearance_now(cx);
        } else if font_changed {
            self.apply_font(cx);
        }
        if motion_changed {
            self.apply_motion_pref(cx);
        }
        let mut restarted_builtin = false;
        if restart_builtin || (models_changed && !self.refresh_builtin_models()) {
            self.restart_kernel(&KernelChoice::Builtin, cx);
            restarted_builtin = true;
        } else if concurrency_changed
            && let Some(kernel) = self.slot("builtin").and_then(|slot| slot.kernel.as_ref())
        {
            kernel.set_subagent_concurrency(self.settings.subagent_concurrency);
        }
        if default_changed {
            let default = self.settings.kernel();
            for idx in 0..self.sessions.len() {
                self.rebind_session(idx, default.clone(), cx);
            }
        }
        if space_changed {
            // `settings.space` 已经切到目标空间，顺便把活跃视图同步过去
            self.remember_space(old.space);
            let token = self.last_active[Self::space_slot(target_space)];
            match token.and_then(|t| self.sessions.iter().position(|s| s.token == t)) {
                Some(idx) => self.activate_session(idx, cx),
                None => self.open_in_space(target_space, cx),
            }
        }
        self.sync_sidebar(cx);
        let body = settings_value(&self.settings);
        envelope.respond(HttpResponse::ok(serde_json::json!({
            "ok": true,
            "restarted_builtin": restarted_builtin,
            "settings": body,
        })));
    }

    fn control_start_goal(
        &mut self,
        envelope: ControlEnvelope,
        id: String,
        req: StartGoalRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.control_session_index(&id) else {
            envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
            return;
        };
        if self.refuse_managed(idx, cx) {
            envelope.respond(HttpResponse::error(409, "托管子会话不能从外部开启目标"));
            return;
        }
        if self.sessions[idx].kernel != KernelChoice::Builtin {
            envelope.respond(HttpResponse::error(400, "只有自研内核会话支持目标"));
            return;
        }
        let objective = req.objective.trim();
        if objective.is_empty() {
            envelope.respond(HttpResponse::error(400, "objective 不能为空"));
            return;
        }
        let waiter_kind = match parse_goal_wait_mode(req.wait_mode.as_deref()) {
            Ok(kind) => kind,
            Err((status, message)) => {
                envelope.respond(HttpResponse::error(status, message));
                return;
            }
        };
        let wait_timeout = req.wait_timeout();
        let idx = if req.activate {
            self.activate_session(idx, cx);
            self.active
        } else {
            idx
        };
        let prompt = UserPrompt {
            text: format!("/goal {objective}"),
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
                self.push_control_waiter(envelope, idx, waiter_kind, wait_timeout, cx);
            } else {
                let goal = goal_value(&self.sessions[idx]);
                let session = self.control_session_value(idx, 0);
                envelope.respond(HttpResponse::ok(serde_json::json!({
                    "ok": true,
                    "queued": true,
                    "goal": goal,
                    "session": session,
                })));
            }
            return;
        }
        if !self.submit_to(idx, prompt, cx) {
            envelope
                .respond(HttpResponse::error(409, "目标没有发出去（内核不可用或会话还没就绪）"));
            return;
        }
        if req.wait {
            self.push_control_waiter(envelope, idx, waiter_kind, wait_timeout, cx);
        } else {
            let goal = goal_value(&self.sessions[idx]);
            let session = self.control_session_value(idx, 0);
            envelope.respond(HttpResponse::ok(serde_json::json!({
                "ok": true,
                "accepted": true,
                "goal": goal,
                "session": session,
            })));
        }
    }

    fn control_resume_goal(
        &mut self,
        envelope: ControlEnvelope,
        id: String,
        req: ResumeGoalRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.control_session_index(&id) else {
            envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
            return;
        };
        let waiter_kind = match parse_goal_wait_mode(req.wait_mode.as_deref()) {
            Ok(kind) => kind,
            Err((status, message)) => {
                envelope.respond(HttpResponse::error(status, message));
                return;
            }
        };
        let wait_timeout = req.wait_timeout();
        if !self.sessions[idx].history_loaded {
            self.ensure_history_loaded(idx, cx);
            envelope.respond(HttpResponse::error(409, "会话历史正在加载，请稍后再试"));
            return;
        }
        let idx = if req.activate {
            self.activate_session(idx, cx);
            self.active
        } else {
            idx
        };
        if let Err((status, message)) = self.resume_goal_at(idx, cx) {
            envelope.respond(HttpResponse::error(status, message));
            return;
        }
        if req.wait {
            self.push_control_waiter(envelope, idx, waiter_kind, wait_timeout, cx);
        } else {
            let goal = goal_value(&self.sessions[idx]);
            let session = self.control_session_value(idx, 0);
            envelope.respond(HttpResponse::ok(serde_json::json!({
                "ok": true,
                "resumed": true,
                "goal": goal,
                "session": session,
            })));
        }
    }

    fn control_stop_goal(&mut self, envelope: ControlEnvelope, id: String, cx: &mut Context<Self>) {
        let Some(idx) = self.control_session_index(&id) else {
            envelope.respond(HttpResponse::error(404, format!("找不到会话 `{id}`")));
            return;
        };
        if self.refuse_managed(idx, cx) {
            envelope.respond(HttpResponse::error(409, "托管子会话不能从外部停止目标"));
            return;
        }
        let had_goal = self.sessions[idx].goal.is_some();
        let was_recovery = self.sessions[idx].goal_recovery;
        if was_recovery && !self.sessions[idx].busy {
            // 重启后挂起但尚未继续的目标：清掉目标进度并写入日志，下次重启不会再弹出恢复条
            self.sessions[idx].goal = None;
            self.sessions[idx].goal_recovery = false;
            self.sessions[idx].pending_goal_resume = false;
            self.sessions[idx].autoprompt = None;
            let _ =
                self.persist(idx, Record::Event { event: KernelEvent::GoalChanged { goal: None } });
            self.notify_control_waiters();
        } else {
            if self.stop_session_at(idx, cx).is_none() {
                envelope.respond(HttpResponse::error(409, "托管子会话不能从外部停止目标"));
                return;
            }
            self.sessions[idx].autoprompt = None;
            self.sessions[idx].pending_goal_resume = false;
            self.sessions[idx].queued.clear();
            self.persist_queued(idx, cx);
            self.notify_control_waiters();
        }
        let goal = goal_value(&self.sessions[idx]);
        let session = self.control_session_value(idx, 0);
        envelope.respond(HttpResponse::ok(serde_json::json!({
            "ok": true,
            "stopped": true,
            "had_goal": had_goal,
            "goal": goal,
            "session": session,
        })));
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
        let settings = &self.settings;
        let waiters = &mut self.control_waiters;
        let mut done: Vec<(SyncSender<HttpResponse>, HttpResponse)> = Vec::new();
        waiters.retain_mut(|waiter| {
            let response = match sessions.iter().find(|s| s.token == waiter.token) {
                None => Some(control_closed_response(waiter.token)),
                Some(s) if !waiter_still_running(s, waiter.kind) => {
                    Some(HttpResponse::ok(serde_json::json!({
                        "ok": true,
                        "timed_out": false,
                        "session": session_value(s, settings, None),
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
                "session": session_value(s, &self.settings, None),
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
        session_value(&self.sessions[idx], &self.settings, recent)
    }
}

fn parse_goal_wait_mode(raw: Option<&str>) -> Result<WaiterKind, (u16, String)> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None | Some("goal") => Ok(WaiterKind::Goal),
        Some("turn") => Ok(WaiterKind::Send),
        Some(other) => Err((400, format!("未知的 wait_mode `{other}`（支持 goal / turn）"))),
    }
}

fn parse_optional_thinking(raw: Option<&str>) -> Result<Option<ThinkingLevel>, (u16, String)> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(text) => parse_thinking_level(text)
            .map(Some)
            .map_err(|err| (400, format!("思考档位无效：{err}"))),
    }
}

fn resolve_profile_selector(
    settings: &Settings,
    selector: &ProfileSelector,
) -> Result<usize, (u16, String)> {
    match selector {
        ProfileSelector::Index(i) => {
            if *i < settings.builtin.profiles.len() {
                Ok(*i)
            } else {
                Err((400, format!("找不到服务商来源下标 `{i}`")))
            }
        }
        ProfileSelector::Name(name) => {
            let wanted = name.trim();
            if wanted.is_empty() {
                return Err((400, "profile 名称不能为空".into()));
            }
            settings
                .builtin
                .profiles
                .iter()
                .position(|p| p.name.trim().eq_ignore_ascii_case(wanted))
                .or_else(|| {
                    settings
                        .builtin
                        .profiles
                        .iter()
                        .position(|p| p.display_name().eq_ignore_ascii_case(wanted))
                })
                .ok_or_else(|| (400, format!("找不到名为 `{wanted}` 的服务商来源")))
        }
    }
}

fn default_model_of_profile(profile: &ProviderProfile) -> Option<String> {
    let remembered = profile.model.trim();
    if !remembered.is_empty() {
        return Some(remembered.to_string());
    }
    profile
        .menu_models()
        .into_iter()
        .next()
        .or_else(|| profile.models.first())
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
}

fn parse_serde_enum<T: serde::de::DeserializeOwned>(
    field: &str,
    raw: &str,
) -> Result<T, (u16, String)> {
    let normalized = raw.trim().to_ascii_lowercase();
    serde_json::from_value(serde_json::Value::String(normalized))
        .map_err(|_| (400, format!("{field} 取值无效：`{raw}`")))
}

#[derive(Default)]
struct ValidatedSettingsPatch {
    kernel: Option<KernelChoice>,
    default_profile: Option<usize>,
    default_model: Option<String>,
    default_thinking: Option<Option<ThinkingLevel>>,
    max_steps: Option<usize>,
    subagent_model: Option<String>,
    subagent_thinking: Option<Option<ThinkingLevel>>,
    subagent_concurrency: Option<usize>,
    auto_enabled: Option<bool>,
    auto_use_session_model: Option<bool>,
    auto_model: Option<String>,
    auto_environment: Option<String>,
    orchestrator_enabled: Option<bool>,
    orchestrator_planner: Option<Option<OrchestratorModel>>,
    orchestrator_executor: Option<Option<OrchestratorModel>>,
    chat_model: Option<String>,
    chat_web: Option<bool>,
    chat_instructions: Option<String>,
    usage_gateway: Option<bool>,
    gateway_bodies: Option<bool>,
    suggestions: Option<bool>,
    next_suggestion: Option<bool>,
    suggest_model: Option<String>,
    memory_suggest: Option<bool>,
    view_mode: Option<ViewMode>,
    appearance: Option<Appearance>,
    theme: Option<ThemeChoice>,
    code_theme: Option<CodeThemeChoice>,
    font_scale: Option<f32>,
    font_family: Option<String>,
    content_align: Option<ContentAlign>,
    wide_reading: Option<bool>,
    sidebar_grouping: Option<SidebarGrouping>,
    sidebar_kernel_status: Option<bool>,
    motion: Option<MotionPref>,
    wheel_motion: Option<WheelMotionPref>,
    ambient_prism: Option<AmbientStrength>,
    show_companion: Option<bool>,
    companion: Option<Companion>,
    notifications: Option<bool>,
    permission_sound: Option<bool>,
    auto_load_images: Option<bool>,
    close_action: Option<CloseAction>,
    space: Option<Space>,
}

impl ValidatedSettingsPatch {
    fn apply(&self, s: &mut Settings) {
        if let Some(kernel) = &self.kernel {
            s.kernel = Some(kernel.clone());
        }
        if let Some(pi) = self.default_profile
            && pi < s.builtin.profiles.len()
        {
            s.builtin.active = pi;
        }
        if let Some(model) = &self.default_model {
            s.builtin.current_mut().model = model.clone();
        }
        if let Some(thinking) = self.default_thinking {
            s.builtin.current_mut().params.thinking = thinking;
        }
        if let Some(steps) = self.max_steps {
            s.max_steps = steps;
        }
        if let Some(model) = &self.subagent_model {
            s.subagent_model = model.clone();
        }
        if let Some(thinking) = self.subagent_thinking {
            s.subagent_thinking = thinking;
        }
        if let Some(concurrency) = self.subagent_concurrency {
            s.subagent_concurrency = concurrency;
        }
        if let Some(v) = self.auto_enabled {
            s.auto_mode.enabled = v;
        }
        if let Some(v) = self.auto_use_session_model {
            s.auto_mode.use_session_model = v;
        }
        if let Some(v) = &self.auto_model {
            s.auto_mode.model = v.clone();
        }
        if let Some(v) = &self.auto_environment {
            s.auto_mode.environment = v.clone();
        }
        if let Some(v) = self.orchestrator_enabled {
            s.orchestrator.enabled = v;
        }
        if let Some(v) = &self.orchestrator_planner {
            s.orchestrator.planner = v.clone();
        }
        if let Some(v) = &self.orchestrator_executor {
            s.orchestrator.executor = v.clone();
        }
        if let Some(v) = &self.chat_model {
            s.chat.model = v.clone();
        }
        if let Some(v) = self.chat_web {
            s.chat.web = v;
        }
        if let Some(v) = &self.chat_instructions {
            s.chat.instructions = v.clone();
        }
        if let Some(v) = self.usage_gateway {
            s.usage_gateway = v;
        }
        if let Some(v) = self.gateway_bodies {
            s.gateway_bodies = v;
        }
        if let Some(v) = self.suggestions {
            s.suggestions = v;
        }
        if let Some(v) = self.next_suggestion {
            s.next_suggestion = v;
        }
        if let Some(v) = &self.suggest_model {
            s.suggest_model = v.clone();
        }
        if let Some(v) = self.memory_suggest {
            s.memory_suggest = v;
        }
        if let Some(v) = self.view_mode {
            s.view_mode = v;
        }
        if let Some(v) = self.appearance {
            s.appearance = v;
        }
        if let Some(v) = self.theme {
            s.theme = v;
        }
        if let Some(v) = self.code_theme {
            s.code_theme = v;
        }
        if let Some(v) = self.font_scale {
            s.font_scale = v;
        }
        if let Some(v) = &self.font_family {
            s.font_family = v.clone();
        }
        if let Some(v) = self.content_align {
            s.content_align = v;
        }
        if let Some(v) = self.wide_reading {
            s.wide_reading = v;
        }
        if let Some(v) = self.sidebar_grouping {
            s.sidebar_grouping = Some(v);
        }
        if let Some(v) = self.sidebar_kernel_status {
            s.sidebar_kernel_status = v;
        }
        if let Some(v) = self.motion {
            s.motion = v;
        }
        if let Some(v) = self.wheel_motion {
            s.wheel_motion = v;
        }
        if let Some(v) = self.ambient_prism {
            s.ambient_prism = v;
        }
        if let Some(v) = self.show_companion {
            s.show_companion = v;
        }
        if let Some(v) = self.companion {
            s.companion = v;
        }
        if let Some(v) = self.notifications {
            s.notifications = v;
        }
        if let Some(v) = self.permission_sound {
            s.permission_sound = v;
        }
        if let Some(v) = self.auto_load_images {
            s.auto_load_images = v;
        }
        if let Some(v) = self.close_action {
            s.close_action = v;
        }
        if let Some(v) = self.space {
            s.space = v;
        }
    }
}

fn validate_settings_patch(
    settings: &Settings,
    req: &PatchSettingsRequest,
    installed_fonts: Option<&[String]>,
) -> Result<ValidatedSettingsPatch, (u16, String)> {
    let mut patch = ValidatedSettingsPatch::default();
    if let Some(raw) = &req.kernel {
        let trimmed = raw.trim();
        patch.kernel = Some(match trimmed {
            "builtin" => KernelChoice::Builtin,
            other => match other.strip_prefix("acp:") {
                Some(id) if settings.acp.get(id).is_some() => KernelChoice::Acp(id.to_string()),
                Some(id) => return Err((400, format!("没有启用的 ACP 档案 `{id}`"))),
                None => return Err((400, format!("未知的 kernel `{other}`"))),
            },
        });
    }
    if let Some(selector) = &req.default_profile {
        patch.default_profile = Some(resolve_profile_selector(settings, selector)?);
    }
    if let Some(model) = &req.default_model {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Err((400, "default_model 不能为空".into()));
        }
        patch.default_model = Some(trimmed.to_string());
    }
    if let Some(thinking) = &req.default_thinking {
        patch.default_thinking = Some(parse_optional_thinking(thinking.as_deref())?);
    }
    if let Some(steps) = req.max_steps {
        if !(MIN_MAX_STEPS..=MAX_MAX_STEPS).contains(&steps) {
            return Err((400, format!("max_steps 必须在 {MIN_MAX_STEPS}..={MAX_MAX_STEPS} 之间")));
        }
        patch.max_steps = Some(steps);
    }
    if let Some(model) = &req.subagent_model {
        patch.subagent_model = Some(model.trim().to_string());
    }
    if let Some(thinking) = &req.subagent_thinking {
        patch.subagent_thinking = Some(parse_optional_thinking(thinking.as_deref())?);
    }
    if let Some(concurrency) = req.subagent_concurrency {
        patch.subagent_concurrency = Some(clamp_subagent_concurrency(concurrency));
    }
    if let Some(auto) = &req.auto_mode {
        patch.auto_enabled = auto.enabled;
        patch.auto_use_session_model = auto.use_session_model;
        patch.auto_model = auto.model.as_ref().map(|m| m.trim().to_string());
        patch.auto_environment = auto.environment.clone();
    }
    if let Some(orch) = &req.orchestrator {
        patch.orchestrator_enabled = orch.enabled;
        if let Some(planner) = &orch.planner {
            patch.orchestrator_planner = Some(match planner {
                Some(entry) => {
                    let profile = resolve_profile_selector(settings, &entry.profile)?;
                    let model = entry.model.trim();
                    if model.is_empty() {
                        return Err((400, "orchestrator.planner.model 不能为空".into()));
                    }
                    Some(OrchestratorModel { profile, model: model.to_string() })
                }
                None => None,
            });
        }
        if let Some(executor) = &orch.executor {
            patch.orchestrator_executor = Some(match executor {
                Some(entry) => {
                    let profile = resolve_profile_selector(settings, &entry.profile)?;
                    let model = entry.model.trim();
                    if model.is_empty() {
                        return Err((400, "orchestrator.executor.model 不能为空".into()));
                    }
                    Some(OrchestratorModel { profile, model: model.to_string() })
                }
                None => None,
            });
        }
    }
    if let Some(chat) = &req.chat {
        patch.chat_model = chat.model.as_ref().map(|m| m.trim().to_string());
        patch.chat_web = chat.web;
        patch.chat_instructions = chat.instructions.as_ref().map(|p| p.trim().to_string());
    }
    patch.usage_gateway = req.usage_gateway;
    patch.gateway_bodies = req.gateway_bodies;
    patch.suggestions = req.suggestions;
    patch.next_suggestion = req.next_suggestion;
    patch.suggest_model = req.suggest_model.as_ref().map(|m| m.trim().to_string());
    patch.memory_suggest = req.memory_suggest;
    if let Some(raw) = &req.view_mode {
        patch.view_mode = Some(parse_serde_enum("view_mode", raw)?);
    }
    if let Some(raw) = &req.appearance {
        patch.appearance = Some(parse_serde_enum("appearance", raw)?);
    }
    if let Some(raw) = &req.theme {
        patch.theme =
            Some(ThemeChoice::parse(raw).ok_or_else(|| (400, format!("theme 取值无效：`{raw}`")))?);
    }
    if let Some(raw) = &req.code_theme {
        patch.code_theme = Some(
            CodeThemeChoice::parse(raw)
                .ok_or_else(|| (400, format!("code_theme 取值无效：`{raw}`")))?,
        );
    }
    if let Some(scale) = req.font_scale {
        if !scale.is_finite() {
            return Err((400, "font_scale 必须是有限数字".into()));
        }
        patch.font_scale =
            Some(scale.clamp(crate::theme::FONT_SCALE_MIN, crate::theme::FONT_SCALE_MAX));
    }
    if let Some(family) = &req.font_family {
        let trimmed = family.trim();
        if !trimmed.is_empty()
            && let Some(fonts) = installed_fonts
            && !fonts.iter().any(|f| f == trimmed)
        {
            return Err((400, format!("系统未安装字体 `{trimmed}`")));
        }
        patch.font_family = Some(trimmed.to_string());
    }
    if let Some(raw) = &req.content_align {
        patch.content_align = Some(parse_serde_enum("content_align", raw)?);
    }
    patch.wide_reading = req.wide_reading;
    if let Some(raw) = &req.sidebar_grouping {
        patch.sidebar_grouping = Some(parse_serde_enum("sidebar_grouping", raw)?);
    }
    patch.sidebar_kernel_status = req.sidebar_kernel_status;
    if let Some(raw) = &req.motion {
        patch.motion = Some(parse_serde_enum("motion", raw)?);
    }
    if let Some(raw) = &req.wheel_motion {
        patch.wheel_motion = Some(parse_serde_enum("wheel_motion", raw)?);
    }
    if let Some(raw) = &req.ambient_prism {
        patch.ambient_prism = Some(parse_serde_enum("ambient_prism", raw)?);
    }
    patch.show_companion = req.show_companion;
    if let Some(raw) = &req.companion {
        patch.companion = Some(parse_serde_enum("companion", raw)?);
    }
    patch.notifications = req.notifications;
    patch.permission_sound = req.permission_sound;
    patch.auto_load_images = req.auto_load_images;
    if let Some(raw) = &req.close_action {
        patch.close_action = Some(parse_serde_enum("close_action", raw)?);
    }
    if let Some(raw) = &req.space {
        patch.space = Some(parse_serde_enum("space", raw)?);
    }
    Ok(patch)
}

fn validate_settings_candidate(candidate: &Settings, cwd: &Path) -> Result<(), (u16, String)> {
    if matches!(candidate.kernel(), KernelChoice::Acp(_)) && candidate.acp.first().is_none() {
        return Err((400, "没有启用的 ACP agent".into()));
    }
    if let Err(err) = candidate.orchestrator_config() {
        return Err((400, err.to_string()));
    }
    if candidate.kernel() == KernelChoice::Builtin {
        if let Err(err) = candidate.builtin_config(cwd.to_path_buf()) {
            return Err((400, err.to_string()));
        }
        if !candidate.auto_mode.is_configured(candidate.builtin.current()) {
            let why = if candidate.builtin.current().is_configured() {
                "auto_mode 开启时，要么开启 use_session_model，要么指定分类器 model"
            } else {
                "auto_mode 开启前需先配置自研内核服务商与模型"
            };
            return Err((400, why.into()));
        }
    }
    Ok(())
}

fn thinking_options_json(spec: &claudesktop_builtin::ThinkingSpec) -> Vec<serde_json::Value> {
    super::settings_view::thinking_options(spec)
        .into_iter()
        .map(|(level, label)| {
            serde_json::json!({
                "id": level.map(super::composer::thinking_wire),
                "label": label,
            })
        })
        .collect()
}

/// 脱敏后的模型与来源清单（绝不返回 API Key）。
fn models_value(settings: &Settings) -> serde_json::Value {
    let current = settings.builtin.current();
    let profiles: Vec<serde_json::Value> = settings
        .builtin
        .profiles
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let spec = claudesktop_builtin::thinking_spec(p.protocol, p.model.trim());
            let active_level = super::settings_view::active_thinking(&spec, p.params.thinking);
            serde_json::json!({
                "index": i,
                "name": p.display_name(),
                "protocol": p.protocol,
                "base_url": p.base_url.trim(),
                "has_api_key": !p.api_key.trim().is_empty(),
                "magpie": p.magpie,
                "configured": p.is_configured(),
                "active": i == settings.builtin.active,
                "model": p.model.trim(),
                "thinking": active_level.map(super::composer::thinking_wire),
                "thinking_options": thinking_options_json(&spec),
                "models": p.models,
                "menu_models": p.menu_models(),
            })
        })
        .collect();
    let acp_agents: Vec<serde_json::Value> = settings
        .acp
        .agents
        .iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id,
                "name": a.display_name(),
                "last_model": a.last_model,
                "gateway": a.gateway,
            })
        })
        .collect();
    serde_json::json!({
        "default_kernel": settings.kernel().key(),
        "active_profile": settings.builtin.active,
        "default_model": current.model.trim(),
        "default_thinking": current.params.thinking.map(super::composer::thinking_wire),
        "profiles": profiles,
        "acp_agents": acp_agents,
    })
}

/// 脱敏后的应用设置（不含 API Key 与搜索密钥）。
fn settings_value(settings: &Settings) -> serde_json::Value {
    let current = settings.builtin.current();
    serde_json::json!({
        "kernel": settings.kernel().key(),
        "default_profile": settings.builtin.active,
        "default_profile_name": current.display_name(),
        "default_model": current.model.trim(),
        "default_thinking": current.params.thinking.map(super::composer::thinking_wire),
        "max_steps": settings.max_steps,
        "subagent_model": settings.subagent_model,
        "subagent_thinking": settings.subagent_thinking.map(super::composer::thinking_wire),
        "subagent_concurrency": settings.subagent_concurrency,
        "auto_mode": {
            "enabled": settings.auto_mode.enabled,
            "use_session_model": settings.auto_mode.use_session_model,
            "model": settings.auto_mode.model,
            "environment": settings.auto_mode.environment,
        },
        "orchestrator": {
            "enabled": settings.orchestrator.enabled,
            "planner": settings.orchestrator.planner,
            "executor": settings.orchestrator.executor,
        },
        "chat": {
            "model": settings.chat.model,
            "web": settings.chat.web,
            "instructions": settings.chat.instructions,
        },
        "usage_gateway": settings.usage_gateway,
        "gateway_bodies": settings.gateway_bodies,
        "suggestions": settings.suggestions,
        "next_suggestion": settings.next_suggestion,
        "suggest_model": settings.suggest_model,
        "memory_suggest": settings.memory_suggest,
        "view_mode": settings.view_mode,
        "appearance": settings.appearance,
        "theme": settings.theme,
        "code_theme": settings.code_theme,
        "font_scale": settings.font_scale,
        "font_family": settings.font_family,
        "content_align": settings.content_align,
        "wide_reading": settings.wide_reading,
        "sidebar_grouping": settings.sidebar_grouping(),
        "sidebar_kernel_status": settings.sidebar_kernel_status,
        "motion": settings.motion,
        "wheel_motion": settings.wheel_motion,
        "ambient_prism": settings.ambient_prism,
        "show_companion": settings.show_companion,
        "companion": settings.companion,
        "notifications": settings.notifications,
        "permission_sound": settings.permission_sound,
        "auto_load_images": settings.auto_load_images,
        "close_action": settings.close_action,
        "space": settings.space,
        "control_api": settings.control_api,
    })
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
                || s.pending_goal_resume
                || s.resuming
                || s.history_loading
                || s.stopping
                || (s.busy && !waiting_user)
        }
        WaiterKind::Resume => s.stopping || (s.busy && !waiting_user),
        WaiterKind::Goal => {
            s.autoprompt.is_some()
                || s.pending_goal_resume
                || s.resuming
                || s.history_loading
                || s.stopping
                || (!waiting_user && (s.busy || (s.goal.is_some() && !s.goal_recovery)))
        }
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

fn session_executor_info<'a>(
    s: &'a Session,
    settings: &'a Settings,
) -> Option<(usize, &'a ProviderProfile, &'a str)> {
    if s.kernel != KernelChoice::Builtin || s.is_agent_managed() {
        return None;
    }
    let choice = if let Some(choice) = &s.pending_executor {
        choice
    } else if s.builtin_profile.is_none() {
        if !settings.orchestrator.enabled {
            return None;
        }
        settings.orchestrator.executor.as_ref()?
    } else {
        s.builtin_executor.as_ref()?
    };
    let (profile, model) = choice.resolve(&settings.builtin)?;
    Some((choice.profile, profile, model))
}

fn goal_value(s: &Session) -> serde_json::Value {
    let Some(goal) = s.goal.as_ref() else {
        return serde_json::Value::Null;
    };
    let pending_tasks = goal
        .child_tasks
        .iter()
        .filter(|task| s.subagents.get(*task).is_none_or(|run| run.outcome.is_none()))
        .count();
    let state = if s.busy {
        "running"
    } else if s.goal_recovery {
        "recovered"
    } else {
        "waiting"
    };
    let recovered = s.goal_recovery && !s.busy;
    let tasks: Vec<serde_json::Value> = goal
        .child_tasks
        .iter()
        .map(|task| {
            let run = s.subagents.get(task);
            let card = s.subagent_card(task);
            let title = card
                .map(|card| {
                    super::subagent_view::task_title(card, run.map_or("", |r| r.agent.as_ref()))
                        .to_string()
                })
                .unwrap_or_else(|| task.clone());
            let status = if recovered && run.is_none_or(|r| r.outcome.is_none()) {
                "已中断"
            } else if let Some(card) = card {
                super::subagent_view::TaskStatus::new(card, run).label()
            } else if run.is_some_and(|r| r.outcome.is_some()) {
                "已完成"
            } else {
                "运行中"
            };
            serde_json::json!({
                "id": task,
                "title": title,
                "status": status,
            })
        })
        .collect();
    serde_json::json!({
        "id": goal.id,
        "objective": goal.objective,
        "state": state,
        "remaining": goal.remaining,
        "waiting_background": goal.waiting_background,
        "pending_resume": s.pending_goal_resume,
        "running_tasks": if recovered { 0 } else { pending_tasks },
        "interrupted_tasks": if recovered { pending_tasks } else { 0 },
        "child_tasks": tasks,
    })
}

fn session_value(
    s: &Session,
    settings: &Settings,
    recent: Option<Vec<serde_json::Value>>,
) -> serde_json::Value {
    let status = session_status(s);
    let (profile_index, profile_name, effective_model, thinking, thinking_options) = match s.kernel
    {
        KernelChoice::Builtin => {
            let (pi, profile, model) = session_executor_info(s, settings).unwrap_or_else(|| {
                let pi = s.builtin_profile.unwrap_or(settings.builtin.active);
                let profile =
                    settings.builtin.profiles.get(pi).unwrap_or_else(|| settings.builtin.current());
                (pi, profile, s.model_label.as_ref())
            });
            let spec_model =
                if model == crate::session::UNKNOWN_MODEL { profile.model.as_str() } else { model };
            let spec = claudesktop_builtin::thinking_spec(profile.protocol, spec_model);
            let active = super::settings_view::active_thinking(&spec, s.thinking);
            (
                Some(pi),
                Some(profile.display_name().to_string()),
                model.to_string(),
                active.map(super::composer::thinking_wire),
                thinking_options_json(&spec),
            )
        }
        KernelChoice::Acp(_) => {
            let (thinking, opts) = match s.acp_thought_option() {
                Some(opt) => (
                    Some(opt.current_value.clone()),
                    opt.options
                        .iter()
                        .map(|c| serde_json::json!({ "id": c.id, "label": c.name }))
                        .collect(),
                ),
                None => (s.pending_acp_thinking.clone(), Vec::new()),
            };
            (None, None, s.model_label.to_string(), thinking, opts)
        }
        KernelChoice::Demo => (None, None, s.model_label.to_string(), None, Vec::new()),
    };
    let mode =
        s.modes.get(s.permission_mode).map(|m| m.id.clone()).or_else(|| s.pending_mode.clone());
    let modes: Vec<&str> = s.modes.iter().map(|m| m.id.as_str()).collect();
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
        "profile": profile_index,
        "profile_name": profile_name,
        "model": effective_model,
        "thinking": thinking,
        "thinking_options": thinking_options,
        "mode": mode,
        "modes": modes,
        "web": s.is_chat().then_some(s.web),
        "busy": s.busy,
        "status": status,
        "goal": goal_value(s),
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
        assert!(!waiter_still_running(&s, WaiterKind::Goal));
    }

    #[core::prelude::v1::test]
    fn goal_waiter_stays_alive_across_background_yield_and_stops_on_recovery_or_clear() {
        let mut s = demo_session();
        assert!(!waiter_still_running(&s, WaiterKind::Goal));

        // 目标让出主轮等待后台子任务：busy=false 但 goal 在且非恢复态，应继续等
        s.goal = Some(claudesktop_core::GoalProgress {
            id: "g-1".into(),
            objective: "完成回归测试".into(),
            remaining: 150,
            child_tasks: vec!["task-1".into()],
            waiting_background: false,
        });
        assert!(waiter_still_running(&s, WaiterKind::Goal));
        assert_eq!(goal_value(&s)["state"], "waiting");
        assert_eq!(goal_value(&s)["running_tasks"], 1);

        // 停在权限审批：立刻放行给调用方代答
        push_permission(&mut s);
        assert!(!waiter_still_running(&s, WaiterKind::Goal));
        s.transcript.pop();

        // 重启后挂起的恢复态：不挂死
        s.goal_recovery = true;
        assert!(!waiter_still_running(&s, WaiterKind::Goal));
        assert_eq!(goal_value(&s)["state"], "recovered");
        assert_eq!(goal_value(&s)["interrupted_tasks"], 1);

        // 点击恢复后内核重连期间：继续等
        s.pending_goal_resume = true;
        assert!(waiter_still_running(&s, WaiterKind::Goal));
        assert!(waiter_still_running(&s, WaiterKind::Send));
        s.pending_goal_resume = false;

        // 目标结束清空：收尾
        s.goal = None;
        s.goal_recovery = false;
        assert!(!waiter_still_running(&s, WaiterKind::Goal));
        assert!(goal_value(&s).is_null());
    }

    #[core::prelude::v1::test]
    fn settings_patch_validates_and_never_leaks_api_keys() {
        let mut settings = Settings::default();
        settings.builtin.profiles = vec![
            ProviderProfile {
                name: "DeepSeek".into(),
                base_url: "https://api.deepseek.com/v1".into(),
                api_key: "sk-super-secret-key".into(),
                model: "deepseek-chat".into(),
                models: vec!["deepseek-chat".into(), "deepseek-reasoner".into()],
                ..Default::default()
            },
            ProviderProfile {
                name: "Anthropic".into(),
                protocol: claudesktop_builtin::Protocol::Anthropic,
                base_url: "https://api.anthropic.com/v1".into(),
                api_key: "sk-ant-secret".into(),
                model: "claude-sonnet-4-5".into(),
                models: vec!["claude-sonnet-4-5".into()],
                ..Default::default()
            },
        ];

        // 序列化结果绝不能泄漏任何密钥原文
        let models_json = models_value(&settings).to_string();
        let settings_json = settings_value(&settings).to_string();
        assert!(!models_json.contains("sk-super-secret-key"));
        assert!(!models_json.contains("sk-ant-secret"));
        assert!(!settings_json.contains("sk-super-secret-key"));
        assert!(!settings_json.contains("sk-ant-secret"));

        // 按名称切来源 + 模型 + 思考档位 + 偏好项
        let req: PatchSettingsRequest = serde_json::from_str(
            r#"{
                "default_profile": "anthropic",
                "default_model": "claude-sonnet-4-5",
                "default_thinking": "high",
                "subagent_thinking": "low",
                "max_steps": 120,
                "theme": "warm",
                "appearance": "dark"
            }"#,
        )
        .unwrap();
        let patch = validate_settings_patch(&settings, &req, None).unwrap();
        patch.apply(&mut settings);
        assert_eq!(settings.builtin.active, 1);
        assert_eq!(settings.builtin.current().model, "claude-sonnet-4-5");
        assert_eq!(settings.builtin.current().params.thinking, Some(ThinkingLevel::High));
        assert_eq!(settings.subagent_thinking, Some(ThinkingLevel::Low));
        assert_eq!(settings.max_steps, 120);
        assert_eq!(settings.theme, ThemeChoice::Warm);
        assert_eq!(settings.appearance, Appearance::Dark);
        // 显式 null 清除思考档位
        let reset: PatchSettingsRequest =
            serde_json::from_str(r#"{"default_thinking": null}"#).unwrap();
        let patch = validate_settings_patch(&settings, &reset, None).unwrap();
        patch.apply(&mut settings);
        assert_eq!(settings.builtin.current().params.thinking, None);

        // 非法值被拒绝
        let bad: PatchSettingsRequest = serde_json::from_str(r#"{"max_steps": 999999}"#).unwrap();
        assert_eq!(validate_settings_patch(&settings, &bad, None).err().map(|(s, _)| s), Some(400));
    }
}
