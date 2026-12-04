//! 用本地会话日志（[`Record`]）重建发给模型的对话历史。
//!
//! 常规工具日志只存了 UI 需要的内容：调用只有标题、状态和一行摘要，没有完整
//! 参数与输出。所以重建成纯文本的 user / assistant 交替消息，工具调用写成
//! `[tool] 标题 → 状态：摘要` 行并入 assistant 消息；系统提示词会告诉模型
//! 这些是摘要，需要细节就重新读。
//!
//! 日志里有压缩记录（`Compacted`）时，摘要另外返回（进系统提示词），记录之前的对话丢掉：
//! 一轮中间的自动压缩保留这一轮，空闲时的手动压缩全部丢掉（规则同 `compact` 模块）。

use crate::ChatMessage;
use crate::auto::UserInput;
use crate::provider::ContentPart;
use claudesktop_core::{KernelEvent, PlanEntryView, QuestionAnswer, QuestionView, Record};

/// 重建历史的总字符上限：超出时从最早的轮次开始丢
const HISTORY_MAX_CHARS: usize = 200_000;

enum Segment {
    Text(String),
    Tool(ToolSummary),
}

#[derive(Default)]
struct ToolSummary {
    id: String,
    title: String,
    status: String,
    output: String,
    subagent: bool,
    dispatched: bool,
}

#[derive(Default)]
struct Assistant {
    segments: Vec<Segment>,
}

impl Assistant {
    fn text(&mut self, t: &str) {
        match self.segments.last_mut() {
            Some(Segment::Text(buf)) => buf.push_str(t),
            _ => self.segments.push(Segment::Text(t.to_string())),
        }
    }

    fn tool(&mut self, id: &str) -> Option<&mut ToolSummary> {
        self.segments.iter_mut().rev().find_map(|s| match s {
            Segment::Tool(tool) if tool.id == id => Some(tool),
            _ => None,
        })
    }

    /// 渲染成一条 assistant 消息；什么都没有返回 None。
    fn take(&mut self) -> Option<ChatMessage> {
        let mut out = String::new();
        for seg in self.segments.drain(..) {
            match seg {
                Segment::Text(t) => out.push_str(&t),
                Segment::Tool(ToolSummary { title, status, output, .. }) => {
                    // 已派发的后台任务有回执；没有回执的悬空调用按中断恢复。
                    let (status, output) = match status.as_str() {
                        "dispatched" | "completed" | "failed" | "cancelled" => (status, output),
                        _ => ("interrupted".to_string(), String::new()),
                    };
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(&format!("[tool] {title} → {status}"));
                    if !output.is_empty() {
                        out.push_str(&format!("：{output}"));
                    }
                    out.push('\n');
                }
            }
        }
        let out = out.trim().to_string();
        (!out.is_empty()).then(|| ChatMessage::new("assistant", out))
    }
}

/// 从日志重建的上下文。
#[derive(Debug, Default)]
pub struct Rebuilt {
    /// 最近一次压缩的摘要
    pub summary: Option<String>,
    /// 对话历史（不含系统提示词和摘要）
    pub messages: Vec<ChatMessage>,
    /// 分类器看的用户消息和答案。聊天压缩前的输入也可保留，回退撤销的输入剔除。
    pub user_inputs: Vec<UserInput>,
    /// 最后一次的待办清单（回退掉的不算；压缩前写的也算）
    pub todos: Vec<PlanEntryView>,
    /// 内核通过 `tool_search` 额外声明给模型的工具（见 `Record::ToolLoadout`；回退掉的不算）。
    /// 续接和回退都拿它恢复，加载过的工具才不会丢、回退掉的才不会留着。
    pub loaded_tools: Vec<String>,
    /// 本会话已派发的子任务；新日志单独记录了最终报告。
    pub subagents: std::collections::HashMap<String, crate::subagent::RunRecord>,
    pub(super) goal_progress: Option<claudesktop_core::GoalProgress>,
    pub(super) goal_evidence: crate::orchestrator::GoalEvidence,
}

/// 日志 → 对话历史。
pub fn rebuild(records: &[Record]) -> Rebuilt {
    let mut messages: Vec<ChatMessage> = Vec::new();
    let mut summary = None;
    let mut user_inputs = Vec::new();
    let mut todos = Vec::new();
    let mut loaded_tools: Vec<String> = Vec::new();
    // 提问的 id → 问了什么（`QuestionAnswered` 只记选了几号，摘要要回到这里拿）
    let mut questions: std::collections::HashMap<u64, Vec<QuestionView>> = Default::default();
    let mut assistant = Assistant::default();
    let mut subagents = std::collections::HashMap::new();
    let mut goal_progress: Option<claudesktop_core::GoalProgress> = None;
    let mut goal_evidence = crate::orchestrator::GoalEvidence::default();
    // 旧日志没有终态事件。可用对应成功摘要核对最后一段子会话正文。
    let mut legacy_reports = std::collections::HashMap::<String, String>::new();
    // 有进行中的一轮（最后一条用户消息之后还没结束）
    let mut in_turn = false;
    for record in claudesktop_core::iter_effective(records) {
        match record {
            Record::User { text, images, sent } => {
                messages.extend(assistant.take());
                questions.clear();
                // 插件命令展开过的，模型当时看到的是展开后的全文
                messages.push(user_message(sent.as_deref().unwrap_or(text), images));
                user_inputs.push(UserInput::Message(sent.as_deref().unwrap_or(text).to_string()));
                in_turn = true;
            }
            Record::Event { event } => match event {
                KernelEvent::BackgroundResumed { context, .. }
                | KernelEvent::SubagentResumed { context, .. }
                | KernelEvent::GoalResumed { context } => {
                    messages.extend(assistant.take());
                    questions.clear();
                    messages.push(ChatMessage::new("user", context.clone()));
                    in_turn = true;
                }
                KernelEvent::GoalChanged { goal } => {
                    if goal.as_ref().map(|goal| &goal.id)
                        != goal_progress.as_ref().map(|goal| &goal.id)
                    {
                        goal_evidence = Default::default();
                    }
                    goal_progress.clone_from(goal);
                }
                KernelEvent::GoalEvidenceUpdated { goal_id, evidence } => {
                    if goal_progress.as_ref().is_some_and(|goal| &goal.id == goal_id)
                        && let Ok(updated) = serde_json::from_value::<
                            crate::orchestrator::GoalEvidence,
                        >(evidence.clone())
                        && updated.revision() > goal_evidence.revision()
                    {
                        goal_evidence = updated;
                    }
                }
                // 普通后台任务的退出回执：只是界面留痕，不进重建的上下文，
                // 也不改变这一轮的位置（模型当时并没有被唤起）
                KernelEvent::BackgroundExited { .. } => {}
                KernelEvent::AgentMessageChunk { text } => assistant.text(text),
                KernelEvent::SubagentStarted { task, agent, prompt, todo_id } => {
                    if let Some(tool) = assistant.tool(task) {
                        tool.subagent = true;
                    }
                    let mut run = crate::subagent::RunRecord::new(agent.clone(), prompt.clone());
                    run.todo_id.clone_from(todo_id);
                    subagents.insert(task.clone(), run);
                }
                KernelEvent::SubagentInstruction { task, text } => {
                    if let Some(run) = subagents.get_mut(task) {
                        run.instructions.push(text.clone());
                    }
                }
                KernelEvent::SubagentChunk { task, text, thought } => {
                    if subagents.get(task).is_some_and(|run| !run.finished) {
                        if *thought {
                            legacy_reports.remove(task);
                        } else {
                            legacy_reports.entry(task.clone()).or_default().push_str(text);
                        }
                    }
                }
                KernelEvent::SubagentFinished { task, outcome, reason, report, .. } => {
                    legacy_reports.remove(task);
                    if let Some(run) = subagents.get_mut(task) {
                        run.finished = true;
                        run.reason.clone_from(reason);
                        run.report.clone_from(report);
                    }
                    if let Some(tool) = assistant.tool(task)
                        && !tool.dispatched
                    {
                        tool.status = outcome.tool_status().into();
                        tool.output =
                            crate::subagent::report_result(*outcome, reason, report.as_deref());
                    }
                }
                // 托管子会话的生命周期事件（新日志）：语义和上面的 `Subagent*` 一样，
                // 老日志里没有这两条时照旧走 `SubagentStarted` / `SubagentFinished`
                KernelEvent::ChildSessionCreated {
                    call_id, agent, prompt, cwd, worktree, ..
                } => {
                    if let Some(tool) = assistant.tool(call_id) {
                        tool.subagent = true;
                    }
                    let run = subagents.entry(call_id.clone()).or_insert_with(|| {
                        crate::subagent::RunRecord::new(agent.clone(), prompt.clone())
                    });
                    run.worktree = worktree.as_ref().map(|meta| (cwd.clone(), meta.clone()));
                }
                KernelEvent::ChildSessionPrompted { child_session_id, .. } => {
                    if let Some((_, task)) = crate::subagent::split_id(child_session_id)
                        && let Some(run) = subagents.get_mut(task)
                    {
                        run.finished = false;
                    }
                }
                KernelEvent::ChildSessionClosed { call_id, outcome, reason, report, .. } => {
                    legacy_reports.remove(call_id);
                    if let Some(run) = subagents.get_mut(call_id) {
                        run.finished = true;
                        run.reason.clone_from(reason);
                        run.report.clone_from(report);
                    }
                    if let Some(tool) = assistant.tool(call_id)
                        && !tool.dispatched
                    {
                        tool.status = outcome.tool_status().into();
                        tool.output =
                            crate::subagent::report_result(*outcome, reason, report.as_deref());
                    }
                }
                // 运行中插话：内核当时就当成一条新的用户消息追加了，续接时按同样的位置重建
                KernelEvent::SteerInjected { text } => {
                    messages.extend(assistant.take());
                    questions.clear();
                    messages.push(user_message(text, &[]));
                    user_inputs.push(UserInput::Message(text.clone()));
                    in_turn = true;
                }
                // 子任务里的调用是子会话的事，主会话只看 task 那一行的结果
                KernelEvent::ToolCallStarted { parent: Some(task), .. } => {
                    legacy_reports.remove(task);
                }
                KernelEvent::ToolCallStarted { id, title, status, .. } => {
                    assistant.segments.push(Segment::Tool(ToolSummary {
                        id: id.clone(),
                        title: title.clone(),
                        status: status.clone(),
                        ..Default::default()
                    }))
                }
                KernelEvent::ToolCallUpdated {
                    id,
                    title: new_title,
                    status: new_status,
                    raw_output,
                    ..
                } => {
                    if let Some(tool) = assistant.tool(id) {
                        if let Some(t) = new_title {
                            tool.title = t.clone();
                        }
                        if tool.subagent
                            && new_status.as_deref() == Some("in_progress")
                            && let Some(receipt) = raw_output
                        {
                            tool.dispatched = true;
                            tool.status = "dispatched".into();
                            tool.output = receipt.clone();
                            continue;
                        }
                        let run = tool.subagent.then(|| subagents.get_mut(id)).flatten();
                        if run.as_ref().is_some_and(|run| run.finished) {
                            continue;
                        }
                        if let Some(s) = new_status {
                            tool.status = s.clone();
                        }
                        if let Some(o) = raw_output {
                            tool.output = o.clone();
                            if let Some(run) = run
                                && tool.status == "completed"
                            {
                                let report = legacy_reports
                                    .remove(id)
                                    .filter(|text| {
                                        !text.trim().is_empty()
                                            && crate::subagent::summary(text) == *o
                                    })
                                    .unwrap_or_else(|| o.clone());
                                tool.output.clone_from(&report);
                                run.report = Some(report);
                                run.finished = true;
                            }
                        }
                    }
                }
                KernelEvent::TurnEnded { stop_reason } => {
                    if stop_reason == "cancelled" {
                        assistant.text("\n[interrupted by the user]");
                    }
                    in_turn = false;
                }
                KernelEvent::PromptFailed { message } => {
                    assistant.text(&format!("\n[turn failed: {message}]"));
                    in_turn = false;
                }
                // 待办清单写成一行工具摘要，续接后模型还知道做到哪了
                KernelEvent::PlanReplaced { entries } => {
                    assistant.segments.push(Segment::Tool(ToolSummary {
                        title: crate::tools::TODO_WRITE.into(),
                        status: "completed".into(),
                        output: crate::tools::todo_summary(entries),
                        ..Default::default()
                    }));
                    todos = entries.clone();
                }
                KernelEvent::Compacted { summary: text, .. } => {
                    summary = Some(text.clone());
                    if in_turn {
                        // 本轮的用户消息起保留（本轮的回复还在 assistant 缓冲里）
                        let turn = messages.iter().rposition(|m| m.role == "user").unwrap_or(0);
                        messages.drain(..turn);
                    } else {
                        assistant.take();
                        messages.clear();
                    }
                }
                // 提问写成一行工具摘要（和待办一样：它没有 ToolCallStarted），
                // 没答完的那一轮续接后是 `interrupted`，模型知道当时停在那里
                KernelEvent::UserQuestion { id, questions: asked, .. } => {
                    questions.insert(*id, asked.clone());
                    assistant.segments.push(Segment::Tool(ToolSummary {
                        id: format!("ask_user/{id}"),
                        title: crate::tools::ASK_USER.into(),
                        status: "pending".into(),
                        ..Default::default()
                    }));
                }
                // 思考、权限请求不进上下文
                _ => {}
            },
            Record::QuestionAnswered { id, answer } => {
                let key = format!("ask_user/{id}");
                let summary = match questions.remove(id) {
                    Some(asked) => {
                        if let Some(input) = UserInput::question_answer(&asked, answer) {
                            user_inputs.push(input);
                        }
                        crate::tools::question_result(&asked, answer).1
                    }
                    None => "问了一下".to_string(),
                };
                if let Some(tool) = assistant.tool(&key) {
                    // 和实时一致（`Inner::ask_user`）：选了 / 让模型定算成功，自己说 / 取消算失败
                    tool.status = match answer {
                        QuestionAnswer::Answers { .. }
                        | QuestionAnswer::Choices { .. }
                        | QuestionAnswer::ModelDecides
                        | QuestionAnswer::Form { .. } => "completed".into(),
                        QuestionAnswer::SelfAnswer | QuestionAnswer::Cancelled => "failed".into(),
                    };
                    tool.output = summary;
                }
            }
            Record::PermissionResolved { .. }
            | Record::Turn { .. }
            | Record::Thought { .. }
            | Record::FileChanged { .. }
            | Record::Rewind { .. }
            | Record::RewindMessage { .. } => {}
            // 工具加载状态不产生消息，只交回给内核（续接时模型手里的工具要和日志一致）
            Record::ToolLoadout { names } => {
                for name in names {
                    if !loaded_tools.contains(name) {
                        loaded_tools.push(name.clone());
                    }
                }
            }
        }
    }
    messages.extend(assistant.take());
    crate::trim_user_inputs(&mut user_inputs);
    Rebuilt {
        summary,
        messages: trim(messages),
        user_inputs,
        todos,
        loaded_tools,
        subagents,
        goal_progress,
        goal_evidence,
    }
}

/// 超出上限时从最早的轮次丢，并保证从一条用户消息开始。
fn trim(mut messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let len = |m: &ChatMessage| m.text().as_deref().map_or(0, str::len);
    let mut total: usize = messages.iter().map(len).sum();
    let mut start = 0;
    while total > HISTORY_MAX_CHARS && start < messages.len() {
        total -= len(&messages[start]);
        start += 1;
    }
    while start < messages.len() && messages[start].role != "user" {
        start += 1;
    }
    messages.drain(..start);
    messages
}

/// 用户记录 → 消息：图片附件从磁盘读回 base64（文件丢了就跳过，对话还能续）。
fn user_message(text: &str, images: &[String]) -> ChatMessage {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    let mut parts = vec![ContentPart::Text(text.to_string())];
    for path in images {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        parts.push(ContentPart::Image { media_type: mime_type(path), data: engine.encode(bytes) });
    }
    ChatMessage::with_parts("user", parts)
}

/// 附件扩展名 → MIME 类型（存的时候就是按扩展名写的）。
fn mime_type(path: &str) -> String {
    match path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/png",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(event: KernelEvent) -> Record {
        Record::Event { event }
    }

    #[test]
    fn background_context_does_not_become_user_authorization() {
        let event = KernelEvent::BackgroundResumed {
            id: "bg-1".into(),
            context: "进程输出".into(),
            command: "npm run dev".into(),
            exit_code: Some(0),
            duration_secs: 3,
        };
        assert!(Record::worth_keeping(&event));
        let rebuilt = rebuild(&[
            Record::user("编译"),
            ev(KernelEvent::AgentMessageChunk { text: "已启动".into() }),
            ev(event),
            ev(KernelEvent::AgentMessageChunk { text: "已完成".into() }),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
        ]);
        assert_eq!(rebuilt.user_inputs.len(), 1);
        assert_eq!(rebuilt.messages[2].text().unwrap(), "进程输出");
    }

    /// 普通后台任务的退出回执：落盘（界面上留一道痕），但不进重建的上下文
    #[test]
    fn background_exit_is_logged_but_not_in_context() {
        let event = KernelEvent::BackgroundExited {
            id: "bg-2".into(),
            command: "npm run dev".into(),
            exit_code: Some(130),
            duration_secs: 7,
        };
        assert!(Record::worth_keeping(&event));
        let rebuilt = rebuild(&[
            Record::user("起个服务"),
            ev(KernelEvent::AgentMessageChunk { text: "已启动".into() }),
            ev(event),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
        ]);
        assert_eq!(rebuilt.user_inputs.len(), 1);
        let texts: Vec<String> = rebuilt.messages.iter().filter_map(|m| m.text()).collect();
        assert_eq!(texts, vec!["起个服务", "已启动"]);
    }

    #[test]
    fn rebuild_omits_rewound_steer_from_context_and_user_inputs() {
        let records = [
            Record::user("第一问"),
            ev(KernelEvent::AgentMessageChunk { text: "保留的回答".into() }),
            ev(KernelEvent::SteerInjected { text: "要撤回的插话".into() }),
            ev(KernelEvent::AgentMessageChunk { text: "要撤回的答案".into() }),
            Record::RewindMessage {
                turn: 1,
                conversation: true,
                files: 0,
                prompt: "要撤回的插话".into(),
            },
            Record::user("改个问法"),
        ];
        let rebuilt = rebuild(&records);
        let texts: Vec<_> = rebuilt.messages.iter().filter_map(|m| m.text()).collect();
        assert_eq!(texts, ["第一问", "保留的回答", "改个问法"]);
        assert!(matches!(rebuilt.user_inputs.as_slice(),
            [UserInput::Message(first), UserInput::Message(next)] if first == "第一问" && next == "改个问法"));
    }

    #[test]
    fn rebuilds_turns_with_tool_summaries() {
        let records = vec![
            Record::user("读一下 notes"),
            ev(KernelEvent::AgentThoughtChunk { text: "想想".into() }),
            ev(KernelEvent::AgentMessageChunk { text: "我先".into() }),
            ev(KernelEvent::AgentMessageChunk { text: "看看。".into() }),
            ev(KernelEvent::ToolCallStarted {
                id: "c1".into(),
                title: "Read notes.txt".into(),
                status: "pending".into(),
                kind: "read".into(),
                parent: None,
            }),
            ev(KernelEvent::ToolCallUpdated {
                id: "c1".into(),
                title: None,
                status: Some("completed".into()),
                raw_output: Some("1 行".into()),
                output: None,
            }),
            ev(KernelEvent::AgentMessageChunk { text: "秘密是 42。".into() }),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::user("再写进文件"),
            ev(KernelEvent::ToolCallStarted {
                id: "c2".into(),
                title: "Write a.txt".into(),
                status: "pending".into(),
                kind: "edit".into(),
                parent: None,
            }),
            ev(KernelEvent::TurnEnded { stop_reason: "cancelled".into() }),
            Record::user("算了"),
        ];
        let msgs = rebuild(&records).messages;
        let got: Vec<_> =
            msgs.iter().map(|m| format!("{}:{}", m.role, m.text().unwrap())).collect();
        assert_eq!(
            got,
            [
                "user:读一下 notes",
                "assistant:我先看看。\n[tool] Read notes.txt → completed：1 行\n秘密是 42。",
                "user:再写进文件",
                "assistant:[tool] Write a.txt → interrupted\n\n[interrupted by the user]",
                "user:算了",
            ]
        );
    }

    /// 提问的结果续接后和实时一致：「你来定」算成功（模型照常往下做），「自己说」算失败
    #[test]
    fn question_answers_rebuild_with_the_live_status() {
        let asked = |id: u64| {
            ev(KernelEvent::UserQuestion {
                id,
                tool: None,
                questions: vec![QuestionView {
                    question: "走哪条？".into(),
                    header: None,
                    options: vec![claudesktop_core::QuestionOptionView {
                        label: "重写".into(),
                        description: None,
                        value: None,
                    }],
                    ..Default::default()
                }],
            })
        };
        let records = vec![
            Record::user("改一下"),
            asked(1),
            Record::QuestionAnswered { id: 1, answer: QuestionAnswer::ModelDecides },
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::user("再改"),
            asked(2),
            Record::QuestionAnswered { id: 2, answer: QuestionAnswer::SelfAnswer },
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::user("还是再改"),
            asked(3),
            Record::QuestionAnswered {
                id: 3,
                answer: QuestionAnswer::Answers {
                    answers: vec![claudesktop_core::QuestionResponse {
                        selected: vec![0],
                        custom: Some("换个说法".into()),
                    }],
                },
            },
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
        ];
        let msgs = rebuild(&records).messages;
        let assistant: Vec<_> =
            msgs.iter().filter(|m| m.role == "assistant").map(|m| m.text().unwrap()).collect();
        assert!(assistant[0].starts_with("[tool] ask_user → completed"), "{assistant:?}");
        assert!(assistant[1].starts_with("[tool] ask_user → failed"), "{assistant:?}");
        // 自研提问的「自己说」是正常答完，不是中止
        assert!(assistant[2].starts_with("[tool] ask_user → completed"), "{assistant:?}");
        assert!(assistant[2].contains("自己说：换个说法"), "{assistant:?}");
    }

    #[test]
    fn keeps_the_last_todo_list_across_compaction() {
        let plan = |items: &[(&str, &str)]| {
            ev(KernelEvent::PlanReplaced {
                entries: items
                    .iter()
                    .map(|(c, s)| PlanEntryView {
                        id: None,
                        content: (*c).into(),
                        priority: "medium".into(),
                        status: (*s).into(),
                    })
                    .collect(),
            })
        };
        let compacted = ev(KernelEvent::Compacted { summary: "摘要".into(), context_tokens: 0 });
        // 写清单的那步被压进摘要了，清单还在
        let r = rebuild(&[Record::user("做"), plan(&[("读", "in_progress")]), compacted.clone()]);
        assert_eq!(r.todos.len(), 1);
        assert_eq!(r.todos[0].content, "读");
        // 后写的覆盖先写的
        let r = rebuild(&[
            Record::user("做"),
            plan(&[("读", "in_progress")]),
            compacted,
            plan(&[("读", "completed"), ("改", "in_progress")]),
        ]);
        assert_eq!(
            r.todos.iter().map(|t| t.status.as_str()).collect::<Vec<_>>(),
            ["completed", "in_progress"]
        );
        assert!(rebuild(&[Record::user("做")]).todos.is_empty());
    }

    #[test]
    fn compaction_keeps_the_running_turn_or_drops_everything() {
        let user = |t: &str| Record::user(t);
        let reply = |t: &str| ev(KernelEvent::AgentMessageChunk { text: t.into() });
        let end = || ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() });
        let compacted =
            |s: &str| ev(KernelEvent::Compacted { summary: s.into(), context_tokens: 0 });
        let texts = |r: &Rebuilt| r.messages.iter().map(|m| m.text().unwrap()).collect::<Vec<_>>();

        // 一轮中间的自动压缩：保留这一轮（含压缩前已有的回复）
        let r = rebuild(&[
            user("一"),
            reply("a"),
            end(),
            user("二"),
            reply("想"),
            compacted("摘要1"),
            reply("好"),
            end(),
        ]);
        assert_eq!(r.summary.as_deref(), Some("摘要1"));
        assert_eq!(texts(&r), ["二", "想好"]);

        // 空闲时的手动压缩：全丢，之后的轮次照常
        let r = rebuild(&[
            user("一"),
            reply("a"),
            end(),
            ev(KernelEvent::Compacting),
            compacted("摘要2"),
            end(),
            user("三"),
            reply("c"),
            end(),
        ]);
        assert_eq!(r.summary.as_deref(), Some("摘要2"));
        assert_eq!(texts(&r), ["三", "c"]);
    }

    #[test]
    fn subagent_calls_stay_out_of_the_main_context() {
        let started = |id: &str, title: &str, parent: Option<&str>| {
            ev(KernelEvent::ToolCallStarted {
                id: id.into(),
                title: title.into(),
                status: "pending".into(),
                kind: "read".into(),
                parent: parent.map(Into::into),
            })
        };
        let done = |id: &str, summary: &str| {
            ev(KernelEvent::ToolCallUpdated {
                id: id.into(),
                title: None,
                status: Some("completed".into()),
                raw_output: Some(summary.into()),
                output: None,
            })
        };
        let records = vec![
            Record::user("找一下"),
            started("t1", "Task 找秘密", None),
            ev(KernelEvent::SubagentStarted {
                todo_id: None,
                task: "t1".into(),
                agent: "general-purpose".into(),
                prompt: "Find it".into(),
            }),
            started("t1/c1", "Read notes.txt", Some("t1")),
            done("t1/c1", "1 行"),
            ev(KernelEvent::SubagentChunk {
                task: "t1".into(),
                text: "秘密是 42\n证据来自 notes.txt".into(),
                thought: false,
            }),
            done("t1", "秘密是 42"),
            started("t1", "Read other.txt", None),
            done("t1", "普通工具复用了调用 ID"),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
        ];
        let msgs = rebuild(&records).messages;
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            msgs[1].text().unwrap(),
            "[tool] Task 找秘密 → completed：秘密是 42\n证据来自 notes.txt\n[tool] Read other.txt → completed：普通工具复用了调用 ID"
        );
    }

    #[test]
    fn trims_oldest_turns_and_starts_with_user() {
        let big = "x".repeat(HISTORY_MAX_CHARS / 2 + 10);
        let records = vec![
            Record::user(big.clone()),
            ev(KernelEvent::AgentMessageChunk { text: big.clone() }),
            Record::user("新问题"),
            ev(KernelEvent::AgentMessageChunk { text: "新回答".into() }),
        ];
        let msgs = rebuild(&records).messages;
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].text().as_deref(), Some("新问题"));
    }

    #[test]
    fn rebuilds_forked_prefix_without_later_turns() {
        let records = vec![
            Record::user("第一问"),
            ev(KernelEvent::AgentMessageChunk { text: "第一答".into() }),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::user("第二问"),
            ev(KernelEvent::AgentMessageChunk { text: "第二答".into() }),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
        ];
        let msgs = rebuild(claudesktop_core::prefix_turns(&records, 1)).messages;
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].text().as_deref(), Some("第一问"));
        assert_eq!(msgs[1].text().as_deref(), Some("第一答"));
    }
}
