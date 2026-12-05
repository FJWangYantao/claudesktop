//! 一次运行的工具循环：提示词进场、并行工具、steer 注入点、压缩与收尾。

use super::*;
use crate::orchestrator::{Routing, Verdict, work_guidance};

/// 发送的后台兜底：先等休眠写盘 / 预恢复结束并恢复完整历史，再追加用户消息。
pub(crate) fn run_pending_prompt(
    inner: Arc<Inner>,
    session: String,
    prompt: claudesktop_core::UserPrompt,
    flag: Arc<AtomicBool>,
    submitted_at: std::time::Instant,
    objective: Option<String>,
) {
    let worker_at = std::time::Instant::now();
    if let Err(err) = inner.wake_history(&session) {
        if !flag.load(Ordering::SeqCst) {
            inner.finish(&session, &flag);
            inner.emit(Some(&session), KernelEvent::PromptFailed { message: format!("{err:#}") });
        }
        return;
    }
    let restored_at = std::time::Instant::now();
    let Some(warnings) = inner.prepare_prompt(&session, prompt, &flag) else {
        return;
    };
    if std::env::var_os("CLAUDESKTOP_HIBERNATE_BENCH").is_some() {
        eprintln!(
            "[hibernate_send] {}",
            json!({
                "session": session,
                "queue_ms": worker_at.duration_since(submitted_at).as_secs_f64() * 1000.,
                "restore_ms": restored_at.duration_since(worker_at).as_secs_f64() * 1000.,
                "prepare_ms": restored_at.elapsed().as_secs_f64() * 1000.,
                "preflight_ms": submitted_at.elapsed().as_secs_f64() * 1000.,
            })
        );
    }
    inner.reset_denials(&session);
    for warning in warnings {
        inner.emit(Some(&session), KernelEvent::Notice(warning));
    }
    if inner.prompt_hooks(&session, &flag) {
        let goal = match objective {
            Some(objective) => {
                let Some(goal) = inner.start_goal(&session, &flag, objective) else { return };
                Some(goal)
            }
            None => None,
        };
        run_turn(inner, session, flag, goal);
    }
}

pub(super) enum BackgroundResume {
    Command(bgtasks::ResumeRequest),
    Subagents(subagent::Resume),
}

/// 完成通知占一轮；不触发用户提交钩子，也不写入自动审批的用户授权历史。
pub(super) fn run_background(
    inner: Arc<Inner>,
    session: String,
    flag: Arc<AtomicBool>,
    resume: BackgroundResume,
) {
    let mut other_receipts = Vec::new();
    let event = match resume {
        BackgroundResume::Command(req) => {
            // 在工作线程发领取后的快照，允许宿主在完成通知的回调里同步领取。
            bgtasks::notify_kernel(Some(inner.kernel_id));
            other_receipts = req.other_receipts;
            KernelEvent::BackgroundResumed {
                id: req.id,
                context: req.context,
                command: req.command,
                exit_code: req.exit_code,
                duration_secs: req.duration_secs,
            }
        }
        BackgroundResume::Subagents(req) => req.event(),
    };
    let (KernelEvent::BackgroundResumed { context, .. }
    | KernelEvent::SubagentResumed { context, .. }) = &event
    else {
        unreachable!("后台续办事件");
    };
    if let Err(error) = inner.wake_history(&session) {
        if !flag.load(Ordering::SeqCst) {
            inner.finish(&session, &flag);
            inner.emit(
                Some(&session),
                KernelEvent::PromptFailed {
                    message: format!("后台续办恢复失败：{error:#}")
                },
            );
        }
        return;
    }
    if !inner.commit(&session, &flag, vec![ChatMessage::new("user", context.clone())]) {
        return;
    }
    inner.emit(Some(&session), event);
    for receipt in other_receipts {
        inner.emit(Some(&session), receipt);
    }
    let goal = inner.resume_waiting_goal(&session, &flag);
    run_turn(inner, session, flag, goal);
}

pub(super) fn run_recovered_goal(
    inner: Arc<Inner>,
    session: String,
    flag: Arc<AtomicBool>,
    goal: Goal,
    context: String,
) {
    if let Err(error) = inner.wake_history(&session) {
        if let Some(state) = inner.sessions.lock().unwrap().get_mut(&session)
            && state.active_goal.as_ref().is_some_and(|active| Arc::ptr_eq(active, &flag))
        {
            state.active_goal = None;
        }
        if inner.finish(&session, &flag) {
            inner.emit(
                Some(&session),
                KernelEvent::PromptFailed { message: format!("恢复目标失败：{error:#}") },
            );
        }
        return;
    }
    if !inner.commit(&session, &flag, vec![ChatMessage::new("user", context.clone())]) {
        return;
    }
    inner.reset_denials(&session);
    inner.emit(Some(&session), KernelEvent::GoalResumed { context });
    inner.mark_goal_evidence_reopened(&session);
    inner.adopt_active_goal_background(&session, &flag);
    run_turn(inner, session, flag, Some(goal));
}

pub(crate) fn run_compact(
    inner: Arc<Inner>,
    session: String,
    models: Arc<super::SessionModels>,
    model: String,
    flag: Arc<AtomicBool>,
) {
    let restored = inner.wake_history(&session);
    if flag.load(Ordering::SeqCst) {
        return;
    }
    if let Err(err) = restored {
        inner.finish(&session, &flag);
        inner.emit(Some(&session), KernelEvent::CompactFailed { message: format!("{err:#}") });
        inner.emit(Some(&session), KernelEvent::TurnEnded { stop_reason: "end_turn".into() });
        return;
    }
    let empty = inner.sessions.lock().unwrap().get(&session).is_none_or(|s| s.history.is_empty());
    if empty {
        inner.finish(&session, &flag);
        inner.emit(
            Some(&session),
            KernelEvent::CompactFailed { message: "还没有可以压缩的对话".into() },
        );
        inner.emit(Some(&session), KernelEvent::TurnEnded { stop_reason: "end_turn".into() });
        return;
    }
    let budget = transcript_budget(models.window(&model));
    let result = inner.compact(&session, &flag, (&models, &model), true, 0, budget);
    if flag.load(Ordering::SeqCst) {
        return;
    }
    inner.finish(&session, &flag);
    if let Ok(Some(u)) = result {
        inner.report_usage(&session, u, 0);
    }
    inner.emit(Some(&session), KernelEvent::TurnEnded { stop_reason: "end_turn".into() });
}

/// 轮末仍读历史的工作用活动计数保护（`turn` 已经先放掉，界面才能接着发下一轮）。
struct HistoryActivityGuard {
    inner: Arc<Inner>,
    session: String,
}

impl Drop for HistoryActivityGuard {
    fn drop(&mut self) {
        self.inner.end_history_activity(&self.session);
    }
}

/// 连续没有新工具/子任务进展却被验收打回的次数上限（允许最多 2 次重试，第 3 次直接熔断）。
const MAX_STALLED_GOAL_REVIEWS: u32 = 3;
/// 单次目标累计被验收打回 `continue` 的总上限（即便中间穿插工具调用也封顶防空转）。
const MAX_GOAL_CONTINUE_REVIEWS: u32 = 8;
/// 单轮内自动压缩的最大次数；失败或压完仍超阈值也会直接停止本轮继续自动压缩。
const MAX_AUTO_COMPACTS_PER_TURN: u32 = 3;
/// 连续全部工具调用都失败的步数上限（涵盖主会话和子会话，防 500 步空烧）。
const MAX_CONSECUTIVE_FAILED_STEPS: u32 = 8;

/// 目标和剩余请求预算。命令等待期间随发起轮保存，结果回来后继续消耗同一份预算。
pub(super) struct Goal {
    pub(super) guidance: Option<String>,
    pub(super) objective: String,
    pub(super) remaining: usize,
    pub(super) continue_reviews: u32,
}

/// 跑工具循环，当场报用量；收尾后再跑钩子、标题和记忆。
fn run_turn(inner: Arc<Inner>, session: String, flag: Arc<AtomicBool>, mut goal: Option<Goal>) {
    let stop = match run_steps_with_goal(&inner, &session, &flag, goal.as_mut()) {
        Steps::Stopped => return, // cancel() 已经报告过 TurnEnded
        Steps::Failed(message) => {
            if goal.is_some() {
                inner.clear_goal(&session, &flag);
            }
            // 和从日志重建的历史一致（见 history::rebuild）：失败也占一条 assistant 消息，
            // 用户点「重试」重发时不会出现两条连着的用户消息（Anthropic 要求交替）
            inner.commit(
                &session,
                &flag,
                vec![ChatMessage::new("assistant", format!("[turn failed: {message}]"))],
            );
            if inner.finish(&session, &flag) {
                inner.emit(Some(&session), KernelEvent::PromptFailed { message });
            }
            return;
        }
        Steps::Done { stop, .. } => stop,
    };

    if !inner.begin_history_activity(&session) {
        return;
    }
    let _activity = HistoryActivityGuard { inner: inner.clone(), session: session.clone() };
    let is_goal = goal.is_some();
    if stop == "waiting_for_task"
        && let Some(goal) = goal
        && let Some(state) = inner.sessions.lock().unwrap().get_mut(&session)
        && !flag.load(Ordering::SeqCst)
    {
        state.waiting_goal = Some((flag.clone(), goal));
    }
    if is_goal && stop != "waiting_for_task" {
        inner.clear_goal(&session, &flag);
    }
    if !inner.finish(&session, &flag) {
        return;
    }
    let cwd = inner.sessions.lock().unwrap().get(&session).map(|s| s.cwd.clone());
    inner.emit(Some(&session), KernelEvent::TurnEnded { stop_reason: stop.clone() });
    // 「一轮结束」钩子只是通知：这一轮已经结束了，结果不影响什么
    if let Some(cwd) = cwd {
        inner.run_hooks(&session, &cwd, HookEvent::Stop, None, json!({"stop_reason": stop}));
    }
    // 第一轮正常结束后让模型给会话起个标题（失败静默，保留截断版）；子会话不用
    if stop == "end_turn" && inner.session_titles && inner.is_first_turn(&session) {
        name_session(&inner, &session);
    }
    // 一轮正常结束：提炼「候选」记忆（默认关；只进待确认区，见 `remember` 模块）
    if stop == "end_turn" && inner.memory_suggest && subagent::split_id(&session).is_none() {
        suggest_memories(&inner, &session);
    }
}

/// 一轮结束后提炼候选记忆：一次小请求，读这一轮的用户消息和最后的回复。
/// 结果作为 `MemorySuggested` 发给界面（只进「待确认」，不写文件）。
fn suggest_memories(inner: &Inner, session: &str) {
    let Some((super::SessionModel { models, model }, user, reply, known)) =
        inner.turn_inputs(session)
    else {
        return;
    };
    let known: Vec<&str> = known.iter().map(String::as_str).collect();
    let no_stop = || false;
    let (config, model) =
        models.orchestrator.as_ref().map_or((&models.provider_config, model.as_str()), |route| {
            (&route.executor.provider, route.executor.provider.model.as_str())
        });
    let candidates = remember::suggest(
        config,
        model,
        session,
        inner.turn_number(session),
        &known,
        &user,
        &reply,
        &no_stop,
    );
    if !candidates.is_empty() {
        inner.emit(Some(session), KernelEvent::MemorySuggested { candidates });
    }
}

/// 用模型给会话起标题：单独发一个 max_tokens 很小的请求，只带第一条用户消息和第一条回复。
/// 成功发 `TitleGenerated`；失败 / 取消 / 内容为空都不吭声（界面保留截断版标题）。
fn name_session(inner: &Inner, session: &str) {
    let Some((super::SessionModel { models, model }, first_user, first_reply)) =
        inner.title_inputs(session)
    else {
        return;
    };
    let prompt = format!(
        "为下面的对话起一个简短的标题（不超过 12 个字，概括用户想要什么，用对话的语言，\
         不加引号和句号）。只输出标题本身。\n\n用户：{}\n\n助手：{}",
        first_user, first_reply
    );
    let messages = vec![ChatMessage::new("user", prompt)];
    let no_stop = || false;
    let mut text = String::new();
    let _tag = gateway::tag(session, "title", 1);
    let (model, provider) =
        models.orchestrator.as_ref().map_or((model.as_str(), models.provider.as_ref()), |route| {
            (route.executor.provider.model.as_str(), route.provider.as_ref())
        });
    let outcome = provider.stream_chat(model, &messages, &[], &no_stop, &mut |event| {
        if let StreamEvent::Text(t) = event {
            text.push_str(&t);
        }
    });
    let title = text.trim().trim_matches(['"', '\'', '「', '」', '『', '』']).trim();
    let title: String = title.chars().take(24).collect();
    if outcome.is_ok() && !title.is_empty() {
        inner.emit(Some(session), KernelEvent::TitleGenerated { title });
    }
}

/// 工具循环：请求模型 → 执行工具 → 再请求，直到不再调用工具。主会话的一轮和子任务（子会话）都走这里。
/// 每一步的用量当场报给界面（`Inner::report_usage`），不攒到一轮结束。
pub(crate) fn run_steps(inner: &Inner, session: &str, flag: &Arc<AtomicBool>) -> Steps {
    run_steps_with_goal(inner, session, flag, None)
}

fn run_steps_with_goal(
    inner: &Inner,
    session: &str,
    flag: &Arc<AtomicBool>,
    goal: Option<&mut Goal>,
) -> Steps {
    let stopped = || flag.load(Ordering::SeqCst);
    // 用量网关的日志按会话、用途归类（子任务的 ID 是 `主会话/调用 ID`）
    let child = subagent::split_id(session).is_some();
    let purpose = if child { "subagent" } else { "turn" };
    let _tag = gateway::tag(session, purpose, inner.turn_number(session));
    let mut stop = "max_turn_requests".to_string();
    let mut reply = String::new();
    // 上一步刚压缩过（不连着压两次）/ 这一轮已经因为超限报错压缩过（只压一次）
    let mut just_compacted = false;
    let mut overflow_compacted = false;
    let mut auto_compacts: u32 = 0;
    let mut auto_compact_disabled = false;
    let mut retrying_empty_length = false;
    let mut retrying_invalid_tool_calls = false;
    // 连着几步的回复被输出上限截断（中间只要有一整步正常就清零）
    let mut truncated_steps: u32 = 0;
    // 连着几步没对用户说话 / 连着几步工具调用全失败（只给主会话的 Code 会话提醒，见下）
    let mut silent_steps: u32 = 0;
    let mut failed_steps: u32 = 0;
    let mut consecutive_failed_steps: u32 = 0;
    // 会话级档位（输入框下拉选的）按轮取：一轮中途换了档，后面的步骤仍用开头那一档
    //（工具循环中途开 / 关思考，Anthropic 会因上一条助手消息没有 thinking 块报 400）
    let Some((models, session_model, thinking)) = inner
        .sessions
        .lock()
        .unwrap()
        .get(session)
        .map(|s| (s.models.clone(), s.model.clone(), s.thinking))
    else {
        return Steps::Stopped;
    };
    let mut normal_budget = inner.max_steps;
    let mut normal_guidance = None;
    let mut normal_continue_reviews = 0u32;
    let (objective, remaining, guidance, continue_reviews) = match goal {
        Some(goal) => (
            Some(goal.objective.as_str()),
            &mut goal.remaining,
            &mut goal.guidance,
            &mut goal.continue_reviews,
        ),
        None => (None, &mut normal_budget, &mut normal_guidance, &mut normal_continue_reviews),
    };
    let routing = Routing::new(&models, &session_model, thinking, session, objective);
    let restrict_subagents = routing.is_some() && objective.is_none();
    let executor = routing.as_ref().and_then(|route| route.executor);
    if let Some(route) = &routing
        && guidance.is_none()
    {
        let required = if objective.is_some() { 3 } else { 2 };
        if *remaining < required {
            return Steps::Failed(format!(
                "本轮至少需要 {required} 次模型请求，请调高设置中的步数上限。"
            ));
        }
        *remaining -= 1;
        if objective.is_some() {
            inner.checkpoint_goal(session, flag, Some(*remaining), None);
        }
        match route.plan(inner, session, objective, &stopped) {
            _ if stopped() => return Steps::Stopped,
            Ok(plan) => *guidance = Some(work_guidance(objective, &plan)),
            Err(err) => return Steps::Failed(format!("没能制定计划：{err:#}")),
        }
    }
    let mut previous_candidate = String::new();
    let mut stalled_reviews: u32 = 0;
    let mut goal_waiting = false;
    let config = executor.map_or(&models.provider_config, |route| &route.executor.provider);
    let mut request_thinking = thinking;
    // 覆盖了档位 / 输出上限时造的 provider，按 (模型, 输出上限, 档位) 缓存（一轮里一般只造一次）
    #[allow(clippy::type_complexity)]
    let mut turn_provider: Option<(
        String,
        Option<u64>,
        Option<ThinkingLevel>,
        Arc<dyn ChatProvider>,
    )> = None;

    for step in 0..inner.max_steps {
        if stopped() {
            return Steps::Stopped;
        }
        if *remaining == 0 {
            break;
        }
        *remaining -= 1;
        if objective.is_some() {
            inner.checkpoint_goal(session, flag, Some(*remaining), None);
        }
        // 插话的安全点：上一步的 assistant(tool_calls) 和它的全部 tool 结果都已经进历史，
        // 下一轮请求还没发。插在这里不会破坏 assistant → tool 的消息配对（见 `Kernel::steer`）。
        // 第 0 步不收：用户消息刚由 `prepare_prompt` 提交，紧跟着再来一条会变成连续两条 user
        // （严格校验角色交替的端点直接 400）；留到第 1 步，或在收尾处继续跑一步。
        if step > 0 {
            if !child && inner.deliver_ready_subagents(session, flag) {
                previous_candidate.clear();
                stalled_reviews = 0;
                consecutive_failed_steps = 0;
            }
            for steer in inner.take_steer(session) {
                previous_candidate.clear();
                stalled_reviews = 0;
                *continue_reviews = 0;
                consecutive_failed_steps = 0;
                retrying_invalid_tool_calls = false;
                let full = if steer.attachments.is_empty() {
                    steer.text.clone()
                } else {
                    claudesktop_core::attach::compose(&steer.text, &steer.attachments)
                };
                inner.push_steered_message(session, full, steer.images);
                inner.emit(Some(session), KernelEvent::SteerInjected { text: steer.text.clone() });
            }
        }
        // 用量快到窗口：先压缩再请求
        if !just_compacted && !auto_compact_disabled && auto_compacts < MAX_AUTO_COMPACTS_PER_TURN {
            let window = match executor {
                Some(route) => route.executor.context_window,
                None => models.window(&session_model),
            };
            if let Some(window) = window.filter(|&window| window > 0)
                && inner.context_estimate(session) * 100 >= window * compact::AUTO_COMPACT_PERCENT
            {
                match inner.compact(
                    session,
                    flag,
                    (&models, &session_model),
                    false,
                    window * compact::KEEP_PERCENT / 100,
                    transcript_budget(Some(window)),
                ) {
                    // 压缩本身的用量也并进这一轮（上下文大小由 `Compacted` 报，这里报 0）
                    Ok(Some(u)) => {
                        inner.report_usage(session, u, 0);
                        auto_compacts += 1;
                        if inner.context_estimate(session) * 100
                            >= window * compact::AUTO_COMPACT_PERCENT
                        {
                            auto_compact_disabled = true;
                        }
                    }
                    Ok(None) => {}
                    // 压缩失败（已报给界面）就带着原样的上下文接着请求，本轮不再反复自动压
                    Err(_) if !stopped() => {
                        auto_compact_disabled = true;
                    }
                    Err(_) => return Steps::Stopped,
                }
                just_compacted = true;
            }
        } else {
            just_compacted = false;
        }
        let Some(Snapshot { mut messages, mode, cwd, agent }) =
            inner.snapshot(session, restrict_subagents)
        else {
            return Steps::Stopped;
        };
        let model = routing
            .as_ref()
            .map_or(session_model.as_str(), |route| route.execution_model())
            .to_owned();
        if retrying_empty_length
            && let Some(system) = messages.iter_mut().rfind(|message| message.role == "system")
        {
            system.append_text(
                "\n\nThe previous request exhausted its output budget before returning an answer. \
                 Keep reasoning brief. Use existing tool results and return the next small tool \
                 call or a concise answer with the work completed and anything still pending.",
            );
        }
        if retrying_invalid_tool_calls {
            const RETRY_NOTE: &str = "\n\n<tool-call-retry>The previous response ended with \
                finish_reason=tool_calls but emitted no valid structured tool call. Do not write \
                tool calls as plain text, JSON, or XML; invoke tools only through the native \
                tool-calling interface, or answer directly if no tool is needed.</tool-call-retry>";
            if let Some(last) = messages.last_mut().filter(|m| m.role == "user" || m.role == "tool")
            {
                last.append_text(RETRY_NOTE);
            } else if let Some(system) =
                messages.iter_mut().rfind(|message| message.role == "system")
            {
                system.append_text(RETRY_NOTE);
            }
        }
        if let Some(guidance) = guidance.as_deref() {
            if let Some(message) =
                messages.last_mut().filter(|m| m.role == "user" || m.role == "tool")
            {
                message.append_text(guidance);
            } else if let Some(message) = messages.iter_mut().rfind(|m| m.is_user_turn()) {
                message.append_text(guidance);
            }
            messages.insert(
                0,
                ChatMessage::new(
                    "system",
                    "Work directly in this conversation using its tools and existing permissions. \
                 Treat work-guidance as provisional, adapt to tool results, and follow the latest \
                 user instructions. When there is an ongoing objective, keep working and verify \
                 it or explain the blocker. Do not mention internal routing or delegation.",
                ),
            );
        }
        // 提醒只挂在这次请求的最后一条（用户消息或工具结果）上，不进历史
        if let Some(reminder) = inner.todo_nudge(session)
            && let Some(last) = messages.last_mut().filter(|m| m.role == "user" || m.role == "tool")
        {
            last.append_text(&reminder);
        }
        // 子会话的话用户看不到、聊天会话没有长工具链：只提醒主会话的 Code 会话。
        // 先看计数（每步都查会话状态要加锁，没必要）
        let blocked = failed_steps >= tools::FAILURE_REMIND_STEPS;
        if (blocked || silent_steps >= tools::PROGRESS_REMIND_STEPS)
            && agent.is_none()
            && inner.chat_web_of(session).is_none()
            && let Some(last) = messages.last_mut().filter(|m| m.role == "user" || m.role == "tool")
        {
            if blocked {
                last.append_text(&tools::blocker_reminder(failed_steps));
                failed_steps = 0;
                silent_steps = 0;
            } else {
                last.append_text(&tools::progress_reminder(silent_steps));
                silent_steps = 0;
            }
        }
        // 当前模型看不了图（能力表知道，或被 400 记过）：历史里的图片换成文字占位，
        // 不让整轮报错。只影响发出去的请求，日志不动（换回能看图的模型又是原图）
        let model_blind = inner.model_blind_to_images(config.protocol, &model);
        if model_blind {
            for m in &mut messages {
                m.replace_images_with_placeholder();
            }
        }
        let (disabled, plugin_scope) = {
            let sessions = inner.sessions.lock().unwrap();
            sessions
                .get(session)
                .map(|s| (s.mcp_disabled.clone(), s.plugins_enabled.clone()))
                .unwrap_or_default()
        };
        // 聊天会话：只有联网（开着时）和记忆，不带 MCP 工具、不带子任务
        let specs = if let Some(web) = inner.chat_web_of(session) {
            tools::chat_specs_with_browser(web, inner.browser.is_some())
        } else {
            let loaded = inner.loaded_tools(session);
            // 延迟工具按预算挑：最近搜到 / 用过的优先，装载太多时旧工具本轮先不声明
            let last_step = inner.tool_last_step(session);
            let active = select_within_budget(&loaded, &last_step, |name| {
                inner.tool_spec_token_cost(
                    name,
                    mode != MODE_PLAN,
                    &disabled,
                    plugin_scope.as_deref(),
                )
            });
            let include = |name: &str| match &agent {
                Some(agent) => subagent::allows(agent, name),
                None => {
                    tools::exposure(name) == tools::Exposure::Direct
                        || active.iter().any(|tool| tool == name)
                }
            };
            let mut specs = tools::specs_with_browser(
                mode != MODE_PLAN,
                agent.is_none() && inner.browser.is_some(),
            );
            if agent.is_none() {
                specs = tools::for_model_within(specs, &loaded, &active);
            } else {
                specs.retain(|spec| include(subagent::spec_name(spec)));
            }
            specs.extend(inner.mcp.specs_for(mode != MODE_PLAN, &disabled, include));
            if agent.is_none() && !restrict_subagents && include(subagent::TASK) {
                specs.push(subagent::spec(&inner.agents(plugin_scope.as_deref())).into());
            }
            // 托管子会话的续发 / 关闭：同样只在主会话里声明（子会话一律不给）
            if agent.is_none() && !restrict_subagents {
                for spec in subagent::child_specs() {
                    if include(subagent::spec_name(&spec)) {
                        specs.push(spec.into());
                    }
                }
            }
            specs
        };
        // 记下本步工具定义的体积（悬停卡的五类拆分按它算工具那一类）
        let tools_tokens = context_breakdown::estimate_specs(&specs);
        if let Some(state) = inner.sessions.lock().unwrap().get_mut(session) {
            state.tools_tokens = tools_tokens;
        }
        let mut text = String::new();
        // 这次请求的输入估算：按模型的输出上限要留出上下文余量（见 `Inner::max_output`）
        let input_tokens = compact::estimate_tokens(&messages);
        // 输出上限：显式设的按用户的来；没设时只有 Anthropic 协议必须带 `max_tokens`
        //（按端点报的该模型真实上限推导）。OpenAI 兼容 / Responses 端点很多不认这个字段
        //（推理模型只接受 `max_completion_tokens`），没设就不发，保持请求原样。
        let explicit = config.params.max_tokens;
        let out_tokens = match (explicit, config.protocol) {
            (Some(n), _) => Some(n),
            (None, crate::provider::Protocol::Anthropic) => Some(executor.map_or_else(
                || models.max_output(&model, input_tokens),
                |route| {
                    clamp_to_window(
                        route.executor.context_window,
                        input_tokens,
                        route.executor.max_output.unwrap_or_else(|| fallback_max_tokens(&model)),
                    )
                },
            )),
            (None, _) => None,
        };
        // 没动档位也没动上限：直接用内核常驻的 provider，不重复造连接
        let override_needed = request_thinking.is_some() || out_tokens != explicit;
        // 按 (模型, 输出上限, 档位) 缓存：同一轮里一般只造一次，连接接着用
        if override_needed
            && turn_provider.as_ref().is_none_or(|(m, n, t, _)| {
                *m != model || *n != out_tokens || *t != request_thinking
            })
        {
            let mut config = config.clone();
            config.model = model.clone();
            config.params.max_tokens = out_tokens;
            // 会话级档位覆盖档案里的那份（工具循环中途开 / 关思考会让 Anthropic 400，
            // 所以按轮取一次，见上面 `thinking` 的来源）
            if let Some(level) = request_thinking {
                config.params.thinking = Some(level);
            }
            turn_provider =
                Some((model.clone(), out_tokens, request_thinking, make_provider(&config)));
        }
        let provider: &dyn ChatProvider = if override_needed {
            turn_provider.as_ref().map(|(_, _, _, p)| p.as_ref()).expect("刚造好")
        } else {
            executor.map_or(models.provider.as_ref(), |route| route.provider.as_ref())
        };
        let mut saw_reasoning = false;
        let mut result = Err(anyhow::anyhow!("未发起请求"));
        for stream_attempt in 0..=crate::provider::BACKOFF_MS.len() {
            text.clear();
            saw_reasoning = false;
            let mut emitted_text = false;
            result = provider.stream_chat(&model, &messages, &specs, &stopped, &mut |event| {
                if stopped() {
                    return;
                }
                match event {
                    StreamEvent::Text(t) => {
                        if objective.is_none() && !t.is_empty() {
                            emitted_text = true;
                            inner.emit(
                                Some(session),
                                KernelEvent::AgentMessageChunk { text: t.clone() },
                            );
                        }
                        text.push_str(&t);
                    }
                    StreamEvent::Reasoning(t) => {
                        saw_reasoning = true;
                        inner.emit(Some(session), KernelEvent::AgentThoughtChunk { text: t })
                    }
                    StreamEvent::Retrying { status, attempt, delay_ms, reason } => inner.emit(
                        Some(session),
                        KernelEvent::Retrying { status, attempt, delay_ms, reason },
                    ),
                }
            });
            if stopped() {
                break;
            }
            if let Err(err) = &result {
                let reason = format!("{err:#}");
                if !emitted_text
                    && stream_attempt < crate::provider::BACKOFF_MS.len()
                    && crate::provider::is_transient_stream_error(&reason)
                {
                    let delay_ms = crate::provider::BACKOFF_MS[stream_attempt];
                    inner.emit(
                        Some(session),
                        KernelEvent::Retrying {
                            status: 0,
                            attempt: stream_attempt + 1,
                            delay_ms,
                            reason,
                        },
                    );
                    if !crate::provider::sleep_with_stop(delay_ms, &stopped) {
                        return Steps::Stopped;
                    }
                    continue;
                }
            }
            break;
        }
        if stopped() {
            return Steps::Stopped;
        }
        let result = result.map_err(|err| format!("{err:#}"));
        // 界面按请求刷新上下文；端点只报输出时，按实际发出的消息估算输入。
        // 只有完整用量才能作为自动压缩的测量基准。
        let measured_tokens =
            result.as_ref().ok().and_then(|outcome| outcome.usage).map_or(0, |u| {
                let measured = if u.input_tokens > 0 {
                    u.input_tokens.saturating_add(u.output_tokens)
                } else {
                    0
                };
                let context = if measured > 0 {
                    measured
                } else {
                    compact::estimate_tokens(&messages).saturating_add(u.output_tokens)
                };
                // 子会话的上下文归主会话的看板，不往主会话推五类拆分；它自己的面板只有总量
                if !child {
                    let breakdown =
                        inner.context_breakdown(session, &messages, tools_tokens, context);
                    inner.emit(Some(session), KernelEvent::ContextBreakdownUpdated { breakdown });
                }
                inner.report_usage(session, u, context);
                measured
            });
        // 有的网关把推理用尽额度的空回复作为 SSE 错误返回，原生协议则以 length 收尾。
        let empty_limit = match &result {
            Ok(outcome) => {
                outcome.finish_reason.as_deref() == Some("length") && outcome.tool_calls.is_empty()
            }
            Err(message) => {
                message.contains("empty reply")
                    && message.contains("whole output spent on reasoning")
            }
        };
        if empty_limit && text.trim().is_empty() {
            if retrying_empty_length || *remaining == 0 {
                let reason = result.err().unwrap_or_else(|| "finish_reason = length".into());
                return Steps::Failed(format!("模型用尽输出额度，未返回正文或工具调用。{reason}"));
            }
            retrying_empty_length = true;
            // 默认档也可能在推理，网关的明确错误或思考流能证实这一点。
            // 只降低已开启的思考；Anthropic 工具链中途切开关会破坏签名块配对。
            let spec = thinking_spec(config.protocol, &model);
            let configured =
                thinking.or(config.params.thinking).and_then(|level| spec.resolve(level));
            if spec.is_known()
                && let Some(low) = spec.resolve(ThinkingLevel::Low).filter(|level| !level.is_off())
                && configured
                    .map_or(result.is_err() || saw_reasoning || !spec.can_disable(), |level| {
                        level > low
                    })
            {
                request_thinking = Some(low);
            }
            retrying_invalid_tool_calls = false;
            inner.emit(
                Some(session),
                KernelEvent::Notice("模型用尽输出额度，正在从当前步骤重试一次。".into()),
            );
            continue;
        }
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(mut message) => {
                // 超出上下文：压缩一次再重发这一步
                if !overflow_compacted && claudesktop_core::is_context_overflow(&message) {
                    overflow_compacted = true;
                    let window = match executor {
                        Some(route) => route.executor.context_window,
                        None => models.window(&model),
                    };
                    let keep = window.unwrap_or_else(|| compact::estimate_tokens(&messages))
                        * compact::KEEP_PERCENT
                        / 100;
                    match inner.compact(
                        session,
                        flag,
                        (&models, &session_model),
                        false,
                        keep,
                        transcript_budget(window),
                    ) {
                        Ok(Some(u)) => {
                            inner.report_usage(session, u, 0);
                            just_compacted = true;
                            continue;
                        }
                        Ok(None) => {}
                        Err(_) if stopped() => return Steps::Stopped,
                        Err(e) => message.push_str(&format!("\n（自动压缩上下文也失败了：{e:#}）")),
                    }
                }
                return Steps::Failed(message);
            }
        };
        retrying_empty_length = false;
        request_thinking = thinking;
        if objective.is_some() && !outcome.tool_calls.is_empty() && !text.is_empty() {
            inner.emit(Some(session), KernelEvent::AgentMessageChunk { text: text.clone() });
        }
        // 回复被输出上限截断（`finish_reason == "length"`）：流式解析器会把半截 JSON 尽量补全成
        // 能过 schema 的参数，`edit_file` 的 `old_string` / `write_file` 的 `content` 可能就是残缺的前半段。
        // 所以这一批调用一个都不执行（不看参数是否合法），全部回错误让模型重发——pi 的
        // `failToolCallsFromTruncatedMessage` 也是这么做的
        if outcome.finish_reason.as_deref() == Some("length") && !outcome.tool_calls.is_empty() {
            truncated_steps += 1;
            if truncated_steps >= MAX_TRUNCATED_STEPS {
                return Steps::Failed(format!(
                    "连续 {truncated_steps} 次回复被输出上限截断（finish_reason = length），已停止。"
                ));
            }
            let contents: Vec<String> = outcome
                .tool_calls
                .iter()
                .map(|c| truncated_tool_message(&c.function.name))
                .collect();
            let results: Vec<_> = outcome
                .tool_calls
                .iter()
                .zip(&contents)
                .map(|(call, content)| ChatMessage::tool_result(call.id.clone(), content.clone()))
                .collect();
            // 界面：每个调用都报一行工具，状态直接是 failed。不走 `start_tool`：截断的参数不该被
            // 解析（`Action::parse` 可能成功），也不该发 diff 预览
            for (call, content) in outcome.tool_calls.iter().zip(&contents) {
                if restrict_subagents && !orchestrator::allows(&call.function.name) {
                    continue;
                }
                inner.emit(
                    Some(session),
                    KernelEvent::ToolCallStarted {
                        id: call.id.clone(),
                        title: call.function.name.clone(),
                        status: "failed".into(),
                        kind: "other".into(),
                        parent: None,
                    },
                );
                inner.emit(
                    Some(session),
                    KernelEvent::ToolCallUpdated {
                        id: call.id.clone(),
                        title: None,
                        status: Some("failed".into()),
                        raw_output: Some("回复被截断，未执行".into()),
                        output: Some(claudesktop_core::output_preview(content)),
                    },
                );
            }
            // assistant 消息 + 这批错误结果照常写进历史：下一步请求里的 tool_calls 必须有对应的
            // tool 消息，否则端点直接报错
            let unmeasured = results.len();
            let mut call = ChatMessage::assistant_tool_calls(text, outcome.tool_calls);
            call.thinking = outcome.thinking;
            let mut step = Vec::with_capacity(unmeasured + 1);
            step.push(call);
            step.extend(results);
            if !inner.commit(session, flag, step) {
                return Steps::Stopped;
            }
            inner.measure(session, measured_tokens, unmeasured);
            inner.count_step(session, false);
            retrying_invalid_tool_calls = false;
            // 继续循环，让模型下一步重发完整的调用
            continue;
        }
        let invalid_tool_calls = outcome.finish_reason.as_deref() == Some("tool_calls")
            && outcome.tool_calls.is_empty()
            && !specs.is_empty();
        if invalid_tool_calls
            && !retrying_invalid_tool_calls
            && *remaining > 0
            && step + 1 < inner.max_steps
        {
            retrying_invalid_tool_calls = true;
            inner.emit(
                Some(session),
                KernelEvent::Notice("模型返回了无效的工具调用，正在从当前步骤重试一次。".into()),
            );
            continue;
        }
        retrying_invalid_tool_calls = false;
        // 这一步没被截断：连续计数清零
        truncated_steps = 0;
        // 这一步对用户说了话就清零；只调工具不说话就加一
        silent_steps = if text.trim().is_empty() { silent_steps + 1 } else { 0 };

        if outcome.tool_calls.is_empty() {
            if let Some((objective, route)) = objective.zip(routing.as_ref()) {
                if inner.has_steer(session) && *remaining > 0 {
                    continue;
                }
                if goal_waiting
                    || inner.has_pending_subagents(session, flag)
                    || bgtasks::has_followup(inner.kernel_id, session, flag)
                {
                    stop = "waiting_for_task".into();
                    break;
                }
                if !outcome.completed
                    || outcome.finish_reason.as_deref() == Some("tool_calls")
                    || stop_reason(outcome.finish_reason.as_deref()) != "end_turn"
                {
                    return Steps::Failed("目标还未验收，模型没有返回完整结果。".into());
                }
                if *remaining == 0 {
                    break;
                }
                *remaining -= 1;
                inner.checkpoint_goal(session, flag, Some(*remaining), None);
                let verdict = route.review(
                    inner,
                    session,
                    objective,
                    &text,
                    (stalled_reviews, *continue_reviews),
                    &stopped,
                );
                if stopped() {
                    return Steps::Stopped;
                }
                if inner.has_steer(session) && *remaining > 0 {
                    continue;
                }
                match verdict {
                    Ok(Verdict::Complete) if !text.trim().is_empty() => {
                        stop = "end_turn".into();
                    }
                    Ok(Verdict::Complete) => {
                        return Steps::Failed("目标验收没有可交付的结果。".into());
                    }
                    Ok(Verdict::Continue { message: next }) => {
                        stalled_reviews += 1;
                        *continue_reviews += 1;
                        let same_candidate = !previous_candidate.is_empty()
                            && previous_candidate.trim() == text.trim();
                        if stalled_reviews >= MAX_STALLED_GOAL_REVIEWS
                            || (stalled_reviews >= 2 && same_candidate)
                        {
                            return Steps::Failed(format!(
                                "目标尚未完成，连续多次没有新的执行进展。\n{next}"
                            ));
                        }
                        if *continue_reviews >= MAX_GOAL_CONTINUE_REVIEWS {
                            return Steps::Failed(format!(
                                "目标多次未通过验收，已停止继续重试。\n{next}"
                            ));
                        }
                        let notice = if stalled_reviews >= 2 {
                            "目标验收仍未通过且无新的工具进展，正在做最后一次复核。"
                        } else {
                            "目标尚未通过验收，正在继续处理。"
                        };
                        inner.emit(Some(session), KernelEvent::Notice(notice.into()));
                        let excerpt = &text[..text.floor_char_boundary(12_000)];
                        let direction = if stalled_reviews >= 2 {
                            format!(
                                "Your previous candidate was rejected without any new tool execution. \
                                 Run the required tool or verification now, or clearly explain the \
                                 specific blocker instead of rephrasing the previous reply.\n\n\
                                 {next}\n\nPrevious candidate:\n{excerpt}"
                            )
                        } else {
                            format!("{next}\n\nPrevious candidate:\n{excerpt}")
                        };
                        *guidance = Some(work_guidance(Some(objective), &direction));
                        previous_candidate = text;
                        continue;
                    }
                    Ok(Verdict::Blocked { message: reason }) => {
                        text = reason;
                        stop = "goal_blocked".into();
                    }
                    Err(err) => return Steps::Failed(format!("没能验收目标：{err:#}")),
                }
                if !inner.commit(session, flag, vec![ChatMessage::new("assistant", text.clone())]) {
                    return Steps::Stopped;
                }
                inner.emit(Some(session), KernelEvent::AgentMessageChunk { text: text.clone() });
                inner.measure(session, measured_tokens, 0);
                reply = text;
                break;
            }
            reply = text.clone();
            if !text.is_empty()
                && !inner.commit(session, flag, vec![ChatMessage::new("assistant", text)])
            {
                return Steps::Stopped;
            }
            inner.measure(session, measured_tokens, 0);
            stop = match outcome.finish_reason.as_deref() {
                Some("tool_calls") => "invalid_tool_calls".into(),
                reason => stop_reason(reason),
            };
            // 模型这一轮只说完了话，但用户插了话：再跑一步把它当成新的用户消息发出去，
            // 别让输入框已清空的插话落空（步数用尽时才交给 `finish` 明确提示丢掉）
            let more_steps = *remaining > 0;
            let has_input = if child {
                inner.continue_subagent_for_input(session, more_steps)
            } else {
                more_steps && inner.has_steer(session)
            };
            if has_input {
                reply.clear();
                continue;
            }
            if !child && stop == "end_turn" && inner.has_pending_subagents(session, flag) {
                stop = "waiting_for_task".into();
            }
            break;
        }

        // 同一步的多个调用执行完（连续的只读调用并行）；assistant 消息和全部结果一起写进历史，
        // 保证 tool_calls 后面总跟着对应的 tool 消息
        let Some(outputs) =
            inner.run_tools(session, &cwd, &outcome.tool_calls, flag, restrict_subagents, &specs)
        else {
            return Steps::Stopped;
        };
        // 用户在提问卡片上选了「自己说」/ 取消：结果写进历史后这一轮就结束
        let waiting = outputs.iter().any(|o| o.wait_background);
        if objective.is_some() && waiting {
            inner.checkpoint_goal(session, flag, None, Some(true));
        }
        goal_waiting |= objective.is_some() && waiting;
        let halt = outputs.iter().any(|o| o.stop_turn);
        // 「连续失败」按步数：同一步里只要有一个调用成功就清零，全部失败（用户叫停的不算）才加一。
        // 按单个调用数会把「一步里并行试探几条路径、都不存在」误判成卡住
        if outputs.iter().any(|o| !o.stop_turn) {
            let any_ok = outputs.iter().any(|o| o.ok);
            failed_steps = if any_ok { 0 } else { failed_steps + 1 };
            consecutive_failed_steps = if any_ok { 0 } else { consecutive_failed_steps + 1 };
        }
        if outputs.iter().any(|o| o.ok) {
            previous_candidate.clear();
            stalled_reviews = 0;
        }
        let results: Vec<_> = outcome
            .tool_calls
            .iter()
            .zip(outputs)
            .map(|(call, output)| {
                if output.images.is_empty() {
                    ChatMessage::tool_result(call.id.clone(), output.content)
                } else {
                    ChatMessage::tool_result_with_images(
                        call.id.clone(),
                        output.content,
                        output.images,
                    )
                }
            })
            .collect();
        // 工具带回来的图片（`read_file` 读到的图、MCP 的多模态结果）能不能真跟在这一步里发出去，
        // 看模型和协议：
        // - 模型看不了图：换成文字说明（图已经在前面的 `ToolCallImages` 里给界面看过了）；
        // - OpenAI 兼容协议：`role: tool` 的 content 只能是字符串，图片另起一条 user 消息；
        // - Anthropic / Responses：本来就能带，留在工具结果里（Responses 会自己拆成 input_image）。
        let mut results = results;
        let mut image_message =
            images_as_user_message(&mut results, config.protocol, &model, model_blind);
        let wrote_todo = outcome.tool_calls.iter().any(|c| c.function.name == tools::TODO_WRITE);
        let mut step = Vec::with_capacity(results.len() + 2);
        let unmeasured = results.len();
        let mut call = ChatMessage::assistant_tool_calls(text, outcome.tool_calls);
        // 思考块跟着工具调用回传（Anthropic 开了思考时缺了它，下一步请求会被拒）
        call.thinking = outcome.thinking;
        step.push(call);
        step.extend(results);
        step.append(&mut image_message);
        if !inner.commit(session, flag, step) {
            return Steps::Stopped;
        }
        // 工具结果还没被端点数过
        inner.measure(session, measured_tokens, unmeasured);
        inner.count_step(session, wrote_todo);
        if waiting && !inner.has_steer(session) && (!halt || objective.is_none()) {
            stop = "waiting_for_task".into();
            break;
        }
        if halt {
            if goal_waiting {
                bgtasks::forget_followups(inner.kernel_id, session, Some(flag));
            }
            stop = if objective.is_some() { "goal_blocked" } else { "end_turn" }.into();
            break;
        }
        if consecutive_failed_steps >= MAX_CONSECUTIVE_FAILED_STEPS {
            if goal_waiting {
                bgtasks::forget_followups(inner.kernel_id, session, Some(flag));
            }
            return Steps::Failed(format!(
                "连续 {consecutive_failed_steps} 步工具调用全部失败，已自动停止。"
            ));
        }
    }
    if objective.is_some() && stop == "max_turn_requests" {
        if goal_waiting {
            bgtasks::forget_followups(inner.kernel_id, session, Some(flag));
        }
        return Steps::Failed("已达到本轮模型请求上限，目标尚未验收。".into());
    }
    Steps::Done { stop, reply }
}
