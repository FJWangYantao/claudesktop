//! # claudesktop-core
//!
//! 内核边界层：Claude 风格桌面 harness 的「可更换内核」抽象。
//!
//! M1 范围：
//! - [`Kernel`] trait：UI 唯一依赖的内核接口（发送 / 取消 / 关闭）。
//! - [`KernelEvent`]：内核 → UI 的单向事件流，覆盖 ACP `session/update`
//!   全部对 UI 有意义的变体（流式文本 / 思考 / 工具调用 / 计划 / 权限 / fs）。
//! - [`AcpKernel`]：通过 Agent Client Protocol（stdio JSON-RPC）驱动任意
//!   ACP agent 子进程的实现，见 [`acp`] 模块。
//!
//! 设计约束：本 crate 不依赖任何 UI 框架；事件经 [`EventSink`] 回调
//! （内核线程调用），指令经 channel（UI 线程投递）。

mod acp;
pub mod agents;
pub mod attach;
pub mod browser;
pub mod catalog;
pub mod checkpoint;
mod diff;
pub mod git;
pub mod history_search;
pub mod image_prep;
mod json_error;
pub mod math;
pub mod memory;
pub mod plugin;
pub mod plugin_git;
mod process_guard;
pub mod project;
pub mod review;
mod store;

pub use acp::{AcpKernel, AcpKernelConfig};
pub use agents::{AgentPreset, DetectState, Detected};
pub use diff::{
    DiffHunk, DiffLineView, DiffView, HunkRange, hunk_ranges, hunks_with_context, splice_ranges,
};
pub use json_error::json_error_text;
pub use process_guard::kill_children_on_exit;
pub use store::{
    QueuedImageMeta, QueuedPromptMeta, Record, SessionKind, SessionLog, SessionMeta, SessionOrigin,
    SessionStore, WorktreeMeta, default_data_dir, effective, into_effective, iter_effective,
    prefix_turns, read_log,
};

pub use plugin::Plugin;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// 计划条目的 UI 投影（协议无关）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEntryView {
    /// 自研内核给可关联子任务的待办保留的标识。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// 条目内容（人类可读）
    pub content: String,
    /// 优先级（high / medium / low）
    pub priority: String,
    /// 状态（pending / in_progress / completed）
    pub status: String,
}

/// 可从会话日志恢复的目标进度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalProgress {
    pub id: String,
    pub objective: String,
    pub remaining: usize,
    pub child_tasks: Vec<String>,
    pub waiting_background: bool,
}

/// agent 上报的会话模式（ACP `modes`）。含义由 agent 决定：
/// Claude 适配器是权限模式（default / acceptEdits / plan …），
/// pi 适配器是思考强度（off / low / medium / high …）。
///
/// 纯思考强度的 `modes`（判据见 `acp::is_thinking_modes`）不会到达 UI：ACP 层把它并成
/// 一个 `thought_level` 配置项（[`ConfigOptionView`]），由模型菜单的 Effort 底栏统一渲染，
/// 左侧模式菜单只剩真正的权限 / 工作模式。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeView {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMethodView {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub kind: AuthMethodKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthMethodKind {
    Agent,
    Terminal { args: Vec<String>, env: Vec<(String, String)> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigChoiceView {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOptionView {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// model / mode / thought_level / model_config / 其他自定义分类
    pub category: String,
    pub current_value: String,
    pub options: Vec<ConfigChoiceView>,
}

/// 能当分段器用的思考配置：光有分类不够——Boolean 开关（`options` 为空）选不出具体档位，
/// 界面和内核都不能拿它当 Effort 底栏，否则「显示的那一项」和「改到的那一项」会错位。
pub fn is_selectable_thought(option: &ConfigOptionView) -> bool {
    is_thought_config(option) && !option.options.is_empty()
}

/// 这项配置是不是「思考强度」：ACP 的 `thought_level` 分类，或常见自定义 ID。
///
/// 判定口径放在 core 里，ACP 层和桌面端共用，避免两边各认一套。
pub fn is_thought_config(option: &ConfigOptionView) -> bool {
    option.category == "thought_level"
        || matches!(
            option.id.as_str(),
            "thought_level" | "reasoning_effort" | "thinking" | "thinking_level"
        )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableCommandView {
    pub name: String,
    pub description: String,
    pub requires_input: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostView {
    pub amount: f64,
    pub currency: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextUsageView {
    pub used: u64,
    pub size: u64,
    pub cost: Option<CostView>,
}

/// 上下文里某个文件 / 附件占用的 token（悬停卡的「文件」明细）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFileUsage {
    /// 展示名：相对工作目录的路径，或附件的文件名
    pub name: String,
    pub tokens: u64,
}

/// 上下文用量的五类拆分（自研内核每步请求后报一次）。
///
/// 除 `conversation` 外都是本地估算；`conversation` 优先取「端点报告的真实总量 −
/// 其余四类」，此时 `conversation_estimated` 为 true，界面显示 `~` 前缀。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBreakdown {
    pub system_prompt: u64,
    pub tools: u64,
    /// 按 token 从多到少，最多十项（更早的同类已并进合计）
    pub files: Vec<ContextFileUsage>,
    pub memory: u64,
    pub conversation: u64,
    pub conversation_estimated: bool,
}

impl ContextBreakdown {
    /// 文件明细合计。
    pub fn files_total(&self) -> u64 {
        self.files.iter().map(|file| file.tokens).sum()
    }

    /// 五类合计（防溢出归一化后不会超过端点的真实总量）。
    pub fn total(&self) -> u64 {
        self.system_prompt + self.tools + self.files_total() + self.memory + self.conversation
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionView {
    pub id: String,
    pub status: String,
    pub summary: Option<String>,
    pub error: Option<String>,
}

/// 权限请求里的一个可选项（协议无关的 UI 投影）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOptionView {
    /// 选项 ID（回传给内核）
    pub id: String,
    /// 展示名（如「允许一次」）
    pub name: String,
    /// 种类：allow_once / allow_always / reject_once / reject_always
    pub kind: String,
}

/// 按块部分同意：这次只放行这些块，其余块不写盘（等用户先看）。
///
/// 只对自研内核的写文件 / 改文件工具开放（其它内核的工具结果不归我们写，做不到）。
/// 写 / 改文件一次只动一个文件，块编号就是那个文件的。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialGrant {
    /// 放行的块编号（[`PermissionHunks`] 里的 `index`）
    pub hunks: Vec<u32>,
}

/// 向用户提问时的一个选项（`ask_user`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOptionView {
    /// 按钮上的字（一句话）
    pub label: String,
    /// 按钮下面的灰字：说清后果
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 回传给 agent 的枚举值；自研提问回退到 label
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    #[default]
    Choice,
    Text,
    Number,
    Integer,
    Boolean,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormValueView {
    pub id: String,
    pub value: FormValueKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum FormValueKind {
    Text(String),
    Number(f64),
    Integer(i64),
    Boolean(bool),
    Strings(Vec<String>),
}

/// 向用户提的一个问题（一次工具调用里可以有 1～3 个）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionView {
    /// 一句话，界面当标题
    pub question: String,
    /// 12 字以内，给侧栏 / 摘要用
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// 2～4 个选项
    pub options: Vec<QuestionOptionView>,
    /// ACP elicitation 的字段名；自研提问没有
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub kind: QuestionKind,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default_value: Option<String>,
}

impl Default for QuestionView {
    fn default() -> Self {
        Self {
            question: String::new(),
            header: None,
            options: Vec::new(),
            id: None,
            kind: QuestionKind::Choice,
            multi_select: false,
            required: false,
            default_value: None,
        }
    }
}

/// 单题的应答：选了哪些预设项，外加「自己说」填的内容。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionResponse {
    /// 选中的预设选项下标（单选 0～1 个，多选 0～N 个）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<usize>,
    /// 「自己说」填的文本（没填 = None）；多选时可以补充在预设项之外
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
}

impl QuestionResponse {
    /// 这题到底答了什么：有预设项，或者有一段非空的自定义文本。
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty() && self.custom.as_deref().is_none_or(|text| text.trim().is_empty())
    }
}

/// 用户对一次 [`KernelEvent::UserQuestion`] 的应答。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuestionAnswer {
    /// 每题选中 / 自己说的答案（和 `questions` 一一对应，单选、多选、自定义文本都在这里）
    Answers { answers: Vec<QuestionResponse> },
    /// 老版本每题只选一个下标（保留用于读旧日志）
    Choices { choices: Vec<usize> },
    /// 「自己说」：这一轮停在这里，下一条用户消息就是答案
    SelfAnswer,
    /// 「你来定」：让模型自己合理假设并继续
    ModelDecides,
    /// 取消这一轮
    Cancelled,
    /// ACP elicitation 的字段值（保留文本、数字、布尔和数组类型）
    Form { values: Vec<FormValueView> },
}

impl QuestionAnswer {
    /// 是不是真的选了（重放时据此决定卡片还点不点得动）
    pub fn is_choices(&self) -> bool {
        matches!(self, Self::Answers { .. } | Self::Choices { .. } | Self::Form { .. })
    }

    /// 卡片答完那一行的中文说明（`None` = 还没答）
    pub fn label(&self) -> &'static str {
        match self {
            Self::Answers { .. } => "已答",
            Self::Choices { .. } => "已选",
            Self::SelfAnswer => "自己说",
            Self::ModelDecides => "让模型自己定",
            Self::Cancelled => "已取消",
            Self::Form { .. } => "已填写",
        }
    }
}

/// 权限请求里「可以按块同意」的那部分：这次要写哪些文件、每个文件的块。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionHunks {
    /// 一个文件一项（写 / 改都只有一个文件，留成列表是为了以后的多文件工具）
    pub files: Vec<HunkFile>,
}

/// 按块同意里的一个文件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HunkFile {
    /// 显示用路径（和 [`DiffView::path`] 一致，界面上对得上）
    pub path: String,
    /// 这次改动在整个文件里的块（带上下文行，够画出来）
    pub hunks: Vec<crate::DiffHunk>,
    /// 这次要写的内容是不是覆盖整个文件（新建 / 整份重写）；False = 只替换了几处
    pub whole_file: bool,
}

/// 内核 → UI 的事件流。
///
/// 这是「agent UI 事件总线」的第一个版本：类型集合直接对齐
/// ACP v1 `SessionUpdate` 中 UI 真正要渲染的内容，未来内核
/// （自研引擎、其他协议）都映射到这组事件上。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum KernelEvent {
    /// 生命周期 / 诊断文本（连接建立、协议协商结果等）
    Status(String),
    /// 会话里显示的一行提示（插件钩子出错等）；不进日志
    Notice(String),
    /// 与 agent 的连接已建立（`initialize` 完成），可以开始创建会话
    Connected {
        /// agent 自报的名称（`agentInfo.name`）
        agent_name: String,
        #[serde(default)]
        auth_methods: Vec<AuthMethodView>,
    },
    /// 创建会话需要登录；方法由 agent 在 initialize 时上报
    AuthRequired {
        token: u64,
        methods: Vec<AuthMethodView>,
        message: String,
    },
    /// 一次登录流程结束；成功才自动重试此前失败的会话
    AuthCompleted {
        method_id: String,
        success: bool,
        message: String,
    },
    /// 一个会话创建完成（`session/new` 响应到达）；事件的 `session` 即其 ID
    Started {
        /// 创建会话时调用方给的令牌，用来把响应对回发起方
        token: u64,
        /// agent 自报的名称（`agentInfo.name`）
        agent_name: String,
        /// 会话 ID
        session_id: String,
        /// 当前模型（`config_options` 里 category = model 的当前值）
        model: Option<String>,
        /// agent 上报的可用模式；空 = agent 不支持 `session/set_mode`
        modes: Vec<ModeView>,
        /// 当前模式 ID
        current_mode: Option<String>,
        /// 续接了已有会话（agent 保有之前的上下文）；false = 全新会话
        #[serde(default)]
        resumed: bool,
    },
    /// agent 回复的流式文本块（追加渲染）
    AgentMessageChunk {
        text: String,
    },
    /// agent 思考过程的流式文本块
    AgentThoughtChunk {
        text: String,
    },
    /// 用户消息回显块（部分 agent 会流式回显用户输入）
    UserMessageChunk {
        text: String,
    },
    /// 运行中的一轮收到了插话，已在步间作为新的用户消息追加进上下文
    /// （见 [`Kernel::steer`]）。界面把它落成一行真实用户消息。
    SteerInjected {
        text: String,
    },
    /// 本轮由后台结果唤起；上下文不是用户指令。后面的展示字段是界面留痕用的
    /// （旧日志里没有，全部带默认值）
    BackgroundResumed {
        id: String,
        context: String,
        /// 命令行（界面上等价宽显示；旧日志为空）
        #[serde(default, skip_serializing_if = "String::is_empty")]
        command: String,
        /// 退出码；被信号结束 / 未知为 None
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// 从起到结束过了多久（秒）
        #[serde(default)]
        duration_secs: u64,
    },
    /// 子任务报告或等待超时已可领取。只唤醒宿主，不进日志。
    SubagentWaitReady,
    /// 后台子任务唤起主会话。上下文是任务数据，不代表用户授权。
    SubagentResumed {
        context: String,
        count: usize,
    },
    GoalChanged {
        goal: Option<GoalProgress>,
    },
    GoalResumed {
        context: String,
    },
    GoalEvidenceUpdated {
        goal_id: String,
        evidence: serde_json::Value,
    },
    /// 一条普通后台命令自己退出了（没有待续办）：只在对话里留一道轻回执，
    /// 不进重建的上下文，也不切开当前用户轮次
    BackgroundExited {
        id: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default)]
        duration_secs: u64,
    },
    /// 新工具调用开始
    ToolCallStarted {
        /// 工具调用 ID（后续 update 按此关联）
        id: String,
        /// 人类可读标题
        title: String,
        /// 初始状态（pending / in_progress / …）
        status: String,
        /// 工具种类（read / edit / execute / search / fetch / other …）
        kind: String,
        /// 子 agent 的调用：派出它的那个 task 调用的 ID（界面缩进在它下面；不进重建的上下文）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    /// 子 agent（自研内核的 `task` 工具）开始干活：派它的 task 调用 ID、角色名、交给它的任务说明
    /// （界面在子任务详情页显示；不进主会话的上下文）
    SubagentStarted {
        task: String,
        agent: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        todo_id: Option<String>,
    },
    /// 子 agent 的回复 / 思考文本块（`thought` 为真是思考）；同上，只给子任务详情页
    SubagentChunk {
        task: String,
        text: String,
        #[serde(default)]
        thought: bool,
    },
    /// 用户给正在执行的子任务追加的指令。
    SubagentInstruction {
        task: String,
        text: String,
    },
    /// ACP 子会话可以再次工作，活动状态与单次运行的终态分开同步。
    SubagentActivityChanged {
        task: String,
        activity: SubagentActivity,
    },
    /// ACP 会话间消息按消息 ID 更新，流式块追加到同一条消息。
    SubagentMessage {
        task: String,
        message: String,
        from_parent: bool,
        text: String,
        append: bool,
    },
    /// 子任务本次执行的结束原因；报告可为空或为已收到的部分结果。
    SubagentFinished {
        task: String,
        outcome: SubagentOutcome,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report: Option<String>,
        #[serde(default, skip_serializing_if = "is_zero")]
        input_tokens: u64,
        #[serde(default, skip_serializing_if = "is_zero")]
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "is_zero")]
        reasoning_tokens: u64,
    },
    /// 父会话的 agent 创建了一个托管子会话：界面据此建一个只读 `Session`（按普通会话重放
    /// `child_session_id` 的事件），并把父会话里的任务卡片关联到它
    ChildSessionCreated {
        /// 内核侧子会话 ID（与后续 `RoutedEvent.session` 一致，格式 `<父会话>/<调用 ID>`）
        child_session_id: String,
        /// 触发它的父会话工具调用 ID
        call_id: String,
        /// 展示标题（来自 `description`）
        title: String,
        /// 角色名
        agent: String,
        /// 初始任务提示词（界面落成子会话首条任务气泡）
        prompt: String,
        /// 子会话工作目录
        cwd: PathBuf,
        /// 子会话使用的模型
        model: String,
        /// 是否异步后台运行（false = 同步阻塞，true = 异步）
        #[serde(default)]
        async_run: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<WorktreeMeta>,
    },
    /// 父会话 agent 向已有托管子会话追加了一轮指令（多轮协作）
    ChildSessionPrompted {
        child_session_id: String,
        prompt: String,
        #[serde(default)]
        model: String,
    },
    /// 托管子会话结束（完成 / 失败 / 取消 / 被父会话关闭）：界面据此自动归档子会话
    ChildSessionClosed {
        child_session_id: String,
        call_id: String,
        outcome: SubagentOutcome,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report: Option<String>,
        #[serde(default, skip_serializing_if = "is_zero")]
        input_tokens: u64,
        #[serde(default, skip_serializing_if = "is_zero")]
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "is_zero")]
        reasoning_tokens: u64,
    },
    /// 工具调用更新（状态推进、原始输出）
    ToolCallUpdated {
        id: String,
        title: Option<String>,
        status: Option<String>,
        /// 输出摘要：能从结构化输出里取到文本就取文本，否则是 JSON 文本；已截断
        raw_output: Option<String>,
        /// 输出正文预览（界面点开工具行时显示），见 [`output_preview`]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// 运行中的工具到目前为止的输出（预览，见 [`output_tail_preview`]）：只给界面看，不进日志，
    /// 跑完后由带最终输出的 `ToolCallUpdated` 替换
    ToolCallProgress {
        id: String,
        output: String,
    },
    /// 工具调用涉及的文件改动（可能在执行前作为预览发出，同一路径再次发出时替换）
    ToolCallDiff {
        id: String,
        diff: DiffView,
    },
    /// ACP 工具的结构化展示内容（文本、资源说明、终端占位）；和 `raw_output` 分开保存，
    /// 后到的原始输出不会覆盖它。`content` 字段每次全量替换。
    ToolCallContent {
        id: String,
        output: String,
    },
    /// 计划整体替换（ACP 语义：每次都是全量列表）
    PlanReplaced {
        entries: Vec<PlanEntryView>,
    },
    /// 权限请求已按策略自动应答（`auto_approve` 开启时：allow_once 优先）
    PermissionAuto {
        title: String,
        chosen: String,
        /// 触发请求的工具调用 ID（界面把结果并进那一行）；旧日志没有
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    /// agent 请求权限，等待 UI 经 [`Kernel::resolve_permission`] 应答
    PermissionRequest {
        /// 请求 ID（应答时回传）
        id: u64,
        /// 触发请求的工具调用标题
        title: String,
        options: Vec<PermissionOptionView>,
        /// 触发请求的工具调用 ID（应答后界面把结果并进那一行）；旧日志没有
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        /// 这次改动可以按块部分同意：等这行的块（编号同 [`DiffView`](crate::DiffView) 的
        /// `'~'` 分隔段，和逐块审查共用一份划分）。None = 不支持按块（ACP、命令类工具、旧日志）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hunks: Option<PermissionHunks>,
    },
    /// 模型向你提问（`ask_user`）：等你经 [`Kernel::resolve_question`] 应答，这一轮阻塞在这里。
    /// 和权限请求分开：它不进「自动」模式的分类器，也不能存成规则
    UserQuestion {
        /// 请求 ID（应答时回传）
        id: u64,
        /// 触发它的工具调用 ID（应答后结果并进那一行）；旧日志没有
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        questions: Vec<QuestionView>,
    },
    /// 客户端代执行的 fs 读请求结果
    FsRead {
        path: String,
        ok: bool,
    },
    /// 客户端代执行的 fs 写请求结果
    FsWrite {
        path: String,
        ok: bool,
    },
    /// 一轮对话结束（`session/prompt` 响应到达）
    TurnEnded {
        stop_reason: String,
    },
    /// 本轮 token 用量（provider 报告时才有）。自研内核每走完一步工具循环就报一次，
    /// 跑着的时候就能看到用量和上下文在涨；ACP agent 通常只在轮末报
    UsageUpdated {
        input_tokens: u64,
        output_tokens: u64,
        /// 其中思考消耗的 token（不报告为 0）
        reasoning_tokens: u64,
        /// 最近一次请求结束时上下文里的 token（输入 + 输出），即下一次请求大约要带上的量；
        /// `task: Some(..)` 时携带的是该子代理自己的上下文大小，`0` = 这次不更新上下文（如压缩请求）
        #[serde(default)]
        context_tokens: u64,
        /// 本轮输入里命中提示缓存的部分（包含在 `input_tokens` 里；不报告为 0）
        #[serde(default)]
        cache_read_tokens: u64,
        /// 子任务的用量归属（`KernelEvent::for_subagent` 填入）；主会话自身请求为 None
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// agent 的完整配置项变化（模型、思考档位及其他选项）；只更新会话状态，不进模型历史
    ConfigOptionsChanged {
        options: Vec<ConfigOptionView>,
    },
    /// agent 从另一侧改变了权限模式；只同步选择，不回发 set_mode
    CurrentModeChanged {
        mode_id: String,
    },
    /// agent 可执行的斜杠命令 / Skills 全量替换
    AvailableCommandsChanged {
        commands: Vec<AvailableCommandView>,
    },
    /// ACP 的上下文占用与累计费用；不能累加进本轮 token
    ContextUsageUpdated {
        usage: ContextUsageView,
    },
    /// 上下文的五类拆分（自研内核每步请求后报一次；ACP 不报）。
    /// 不进日志：重放的历史会话先用总量画单色，下一轮再来五类
    ContextBreakdownUpdated {
        breakdown: ContextBreakdown,
    },
    /// ACP 按 ID 更新的压缩实体（摘要和错误总是当前完整状态）
    CompactionUpdated {
        compaction: CompactionView,
    },
    /// 创建会话失败（`session/new` 报错）；连接仍然可用
    SessionFailed {
        token: u64,
        message: String,
    },
    /// 本轮提示失败（如未登录、模型报错）；连接仍然可用
    PromptFailed {
        message: String,
    },
    /// 端点返回瞬态错误（限流 / 5xx），内核等 `delay_ms` 后自动第 `attempt` 次重试；
    /// 本轮还在进行，界面据此显示倒计时
    Retrying {
        /// HTTP 状态码（429 为限流）
        status: u16,
        attempt: usize,
        delay_ms: u64,
        /// 上一次的错误（「HTTP 429: …」）
        reason: String,
    },
    /// 开始压缩上下文（把较早的对话总结成摘要）：自动压缩发生在一轮中间，手动压缩自成一轮
    Compacting,
    /// 压缩完成：之后的请求带摘要而不是原来的对话
    Compacted {
        /// 模型写的摘要（Markdown）
        summary: String,
        /// 压缩后上下文的估算 token（输入框旁的用量随之回落）；0 = 不知道
        #[serde(default)]
        context_tokens: u64,
    },
    /// 压缩失败；自动压缩时这一轮照常继续
    CompactFailed {
        message: String,
    },
    /// 内核致命错误（连接断开、初始化失败等，内核不再可用）
    Fatal(String),
    /// 内核改了一个文件：改之前 / 之后的完整内容（None = 文件不存在）。
    /// 给 UI 存检查点用（见 [`checkpoint`]）；内容可能很大，不原样进日志，由 UI 转成 `Record::FileChanged`
    FileChanged {
        path: String,
        before: Option<String>,
        after: Option<String>,
    },
    /// 内核给这一轮的工具清单动了：`names` 是通过 `tool_search` 额外声明给模型的工具
    /// （见「方案-内核提速.md」阶段 2）。不进对话流，由 UI 转成 `Record::ToolLoadout`，
    /// 续接时内核照着它把名单还回去。
    ToolsLoaded {
        names: Vec<String>,
    },
    /// 工具把图片带回来了（`read_file` 读到的图、MCP 的多模态结果）：界面在工具行里画缩略图。
    /// 内容是 base64，可能很大，**不进日志**（续接后缩略图不再有，图还在磁盘上）。
    ToolCallImages {
        id: String,
        images: Vec<PromptImage>,
    },
    /// MCP 服务器的连接状态（连接级事件，配置变了 / 某个服务器状态变了就整份重发）
    McpStatus {
        servers: Vec<McpServerView>,
    },
    /// 内核用模型给会话起了个新标题（第一轮结束后）；界面更新侧栏，失败不发
    TitleGenerated {
        title: String,
    },
    /// 后台命令的状态变了（启动 / 结束 / 被停掉）：整份任务列表（最近的在前）
    BackgroundTasks {
        tasks: Vec<BackgroundTaskView>,
    },
    /// 记忆里多了一条 / 更新了一条（界面刷新计数，不进对话流）
    MemoryChanged {
        /// `project` 或 `global`（见 `memory::Scope::name`）
        scope: String,
        /// 这份文件里现在有几条
        count: usize,
    },
    /// 一轮结束后提炼出的「候选」记忆：只进设置页顶部「待确认」，用户点「收下」才落盘。
    /// 不进对话流、不进日志（误记的代价比漏记大：设计说明第四节）
    MemorySuggested {
        candidates: Vec<MemoryCandidateView>,
    },
    /// 插件目录或启用名单变了：界面重扫插件目录、按需同步 `plugins_enabled` 并把最新启用集推回所有内核。
    /// 不进会话日志、不进对话流。
    PluginsChanged {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        enable: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        disable: Vec<String>,
    },
}

/// 一条待确认的记忆（`KernelEvent::MemorySuggested`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryCandidateView {
    /// 结论（一句话）
    pub text: String,
    /// 标签
    #[serde(default)]
    pub tags: Vec<String>,
    /// 命中的键（同一句再来一次时不重复提示）
    #[serde(default)]
    pub key: String,
}

/// 一条后台命令在界面上的样子（见自研内核的 `bgtasks` 模块）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundTaskView {
    pub id: String,
    /// 起它的会话
    pub session: String,
    pub command: String,
    pub running: bool,
    #[serde(default)]
    pub ready_to_resume: bool,
    /// 退出码；还在跑 / 被信号结束时为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub duration_secs: u64,
    /// 输出末尾几行（预览）
    pub output_tail: String,
    /// 挂了续办且还没失效：给出续办说明（界面标「自动续办」用）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followup: Option<String>,
}

/// 一个 MCP 服务器在界面上的样子。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerView {
    pub name: String,
    pub state: McpState,
    /// 提供几个工具（连上之后才有）
    pub tools: usize,
    /// 来自哪个插件；None = 数据目录的 mcp.json
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// 远程服务的地址；本地命令为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 没连上、可以点「重新连接」（配置本身有问题的不行）
    #[serde(default)]
    pub retry: bool,
    /// 存着这个远程服务的登录令牌（OAuth）：界面据此给「清除登录状态」。
    /// 只看有没有，令牌内容不经过这里（见 `mcp_oauth::has_token`）
    #[serde(default)]
    pub has_auth: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum McpState {
    Connecting,
    Ready,
    /// 工具定义来自有效缓存；进程或连接在首次调用时才建立
    Idle,
    /// 起不来、握手失败或中途退出：原因（含服务器 stderr 的最后几行）
    Failed(String),
    /// 连上过、断了，正在退避重连：断开的原因和下次重连的说明
    Reconnecting(String),
    /// 配置里写了 `"disabled": true`
    Disabled,
    /// 服务器要求 OAuth 授权：在浏览器里打开 `url` 完成登录。
    /// 流程只等 10 分钟，过期后再「重新连接」会重新起一轮、换一个新地址
    NeedsAuth {
        url: String,
    },
}

impl KernelEvent {
    /// 把子会话的过程路由到父会话。工具 ID 加前缀，审批仍用原请求 ID 应答。
    pub fn for_subagent(self, task: &str) -> Option<Self> {
        let scoped = |id: String| format!("{task}/{id}");
        Some(match self {
            Self::ToolCallStarted { id, title, status, kind, .. } => Self::ToolCallStarted {
                id: scoped(id),
                title,
                status,
                kind,
                parent: Some(task.to_owned()),
            },
            Self::ToolCallUpdated { id, title, status, raw_output, output } => {
                Self::ToolCallUpdated { id: scoped(id), title, status, raw_output, output }
            }
            Self::ToolCallProgress { id, output } => {
                Self::ToolCallProgress { id: scoped(id), output }
            }
            Self::ToolCallContent { id, output } => {
                Self::ToolCallContent { id: scoped(id), output }
            }
            Self::ToolCallImages { id, images } => Self::ToolCallImages { id: scoped(id), images },
            Self::ToolCallDiff { id, diff } => Self::ToolCallDiff { id: scoped(id), diff },
            Self::AgentMessageChunk { text } => {
                Self::SubagentChunk { task: task.to_owned(), text, thought: false }
            }
            Self::AgentThoughtChunk { text } => {
                Self::SubagentChunk { task: task.to_owned(), text, thought: true }
            }
            Self::SteerInjected { text } | Self::UserMessageChunk { text } => {
                Self::SubagentInstruction { task: task.to_owned(), text }
            }
            Self::PermissionRequest { id, title, options, tool, hunks } => {
                Self::PermissionRequest {
                    id,
                    title: format!("子任务 · {title}"),
                    options,
                    tool: tool.map(scoped),
                    hunks,
                }
            }
            Self::PermissionAuto { title, chosen, tool } => Self::PermissionAuto {
                title: format!("子任务 · {title}"),
                chosen,
                tool: tool.map(scoped),
            },
            Self::UserQuestion { id, tool, questions } => Self::UserQuestion {
                id,
                tool: Some(scoped(tool.unwrap_or_else(|| "ask_user".into()))),
                questions,
            },
            Self::UsageUpdated {
                input_tokens,
                output_tokens,
                reasoning_tokens,
                context_tokens,
                cache_read_tokens,
                ..
            } => Self::UsageUpdated {
                input_tokens,
                output_tokens,
                reasoning_tokens,
                context_tokens,
                cache_read_tokens,
                task: Some(task.to_owned()),
            },
            event @ (Self::FileChanged { .. }
            | Self::FsRead { .. }
            | Self::FsWrite { .. }
            | Self::Retrying { .. }
            | Self::Status(_)
            | Self::Notice(_)) => event,
            _ => return None,
        })
    }

    /// 事件的简短标签（日志 / 冒烟测试输出用）。
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Status(_) => "status",
            Self::Notice(_) => "notice",
            Self::Connected { .. } => "connected",
            Self::AuthRequired { .. } => "auth_required",
            Self::AuthCompleted { .. } => "auth_completed",
            Self::Started { .. } => "started",
            Self::AgentMessageChunk { .. } => "agent_message_chunk",
            Self::AgentThoughtChunk { .. } => "agent_thought_chunk",
            Self::UserMessageChunk { .. } => "user_message_chunk",
            Self::BackgroundResumed { .. } => "background_resumed",
            Self::SubagentWaitReady => "subagent_wait_ready",
            Self::SubagentResumed { .. } => "subagent_resumed",
            Self::GoalChanged { .. } => "goal_changed",
            Self::GoalResumed { .. } => "goal_resumed",
            Self::GoalEvidenceUpdated { .. } => "goal_evidence_updated",
            Self::BackgroundExited { .. } => "background_exited",
            Self::SteerInjected { .. } => "steer_injected",
            Self::ToolCallStarted { .. } => "tool_call_started",
            Self::SubagentStarted { .. } => "subagent_started",
            Self::SubagentChunk { .. } => "subagent_chunk",
            Self::SubagentInstruction { .. } => "subagent_instruction",
            Self::SubagentActivityChanged { .. } => "subagent_activity_changed",
            Self::SubagentMessage { .. } => "subagent_message",
            Self::SubagentFinished { .. } => "subagent_finished",
            Self::ChildSessionCreated { .. } => "child_session_created",
            Self::ChildSessionPrompted { .. } => "child_session_prompted",
            Self::ChildSessionClosed { .. } => "child_session_closed",
            Self::ToolCallUpdated { .. } => "tool_call_updated",
            Self::ToolCallProgress { .. } => "tool_call_progress",
            Self::ToolCallDiff { .. } => "tool_call_diff",
            Self::ToolCallContent { .. } => "tool_call_content",
            Self::PlanReplaced { .. } => "plan_replaced",
            Self::PermissionAuto { .. } => "permission_auto",
            Self::PermissionRequest { .. } => "permission_request",
            Self::UserQuestion { .. } => "user_question",
            Self::FsRead { .. } => "fs_read",
            Self::FsWrite { .. } => "fs_write",
            Self::TurnEnded { .. } => "turn_ended",
            Self::UsageUpdated { .. } => "usage_updated",
            Self::ConfigOptionsChanged { .. } => "config_options_changed",
            Self::CurrentModeChanged { .. } => "current_mode_changed",
            Self::AvailableCommandsChanged { .. } => "available_commands_changed",
            Self::ContextUsageUpdated { .. } => "context_usage_updated",
            Self::ContextBreakdownUpdated { .. } => "context_breakdown_updated",
            Self::CompactionUpdated { .. } => "compaction_updated",
            Self::SessionFailed { .. } => "session_failed",
            Self::PromptFailed { .. } => "prompt_failed",
            Self::Retrying { .. } => "retrying",
            Self::Compacting => "compacting",
            Self::Compacted { .. } => "compacted",
            Self::CompactFailed { .. } => "compact_failed",
            Self::Fatal(_) => "fatal",
            Self::FileChanged { .. } => "file_changed",
            Self::ToolsLoaded { .. } => "tools_loaded",
            Self::ToolCallImages { .. } => "tool_call_images",
            Self::McpStatus { .. } => "mcp_status",
            Self::TitleGenerated { .. } => "title_generated",
            Self::BackgroundTasks { .. } => "background_tasks",
            Self::MemoryChanged { .. } => "memory_changed",
            Self::MemorySuggested { .. } => "memory_suggested",
            Self::PluginsChanged { .. } => "plugins_changed",
        }
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// 错误信息看起来是「超出模型的上下文长度」（各家网关说法不一，按关键词认）。
pub fn is_context_overflow(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "prompt is too long",
        "input is too long",
        "too many tokens",
        "exceeds the context",
        "上下文长度",
        "超出上下文",
        "超过上下文",
    ]
    .iter()
    .any(|k| m.contains(k))
}

/// 工具输出预览最多保留的行数
pub const OUTPUT_PREVIEW_LINES: usize = 40;
/// 工具输出预览最多保留的字符数（防止少数几行超长）
const OUTPUT_PREVIEW_CHARS: usize = 4000;
/// 预览里单行最多保留的字符数
const OUTPUT_PREVIEW_LINE_CHARS: usize = 240;

/// 工具输出 → 给界面看的预览：去掉首尾空行，制表符按 4 列制表位展开，去掉各行共同的
/// 行首缩进（读文件结果的行号列右对齐补空格，不去掉整段会往右空出一截），最多
/// [`OUTPUT_PREVIEW_LINES`] 行，超长行截断；截掉了内容时末尾注明还剩多少行。
/// 只给人看，不回给模型（模型拿到的是完整输出）。
pub fn output_preview(text: &str) -> String {
    let lines: Vec<&str> = text.trim_matches(['\n', '\r']).lines().collect();
    let mut rows: Vec<String> = Vec::new();
    let mut chars = 0;
    for line in &lines {
        if rows.len() == OUTPUT_PREVIEW_LINES || chars >= OUTPUT_PREVIEW_CHARS {
            break;
        }
        let line = expand_tabs(line.trim_end());
        let line = match line.char_indices().nth(OUTPUT_PREVIEW_LINE_CHARS) {
            Some((cut, _)) => format!("{}…", &line[..cut]),
            None => line,
        };
        chars += line.chars().count();
        rows.push(line);
    }
    let indent = rows
        .iter()
        .filter(|r| !r.is_empty())
        .map(|r| r.len() - r.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    let mut out = rows.iter().map(|r| r.get(indent..).unwrap_or("")).collect::<Vec<_>>().join("\n");
    if rows.len() < lines.len() {
        out.push_str(&format!("\n… 其余 {} 行未显示", lines.len() - rows.len()));
    }
    out
}

/// 运行中的输出预览保留的行数（看最新进展，不铺满屏）
pub const LIVE_PREVIEW_LINES: usize = 12;

/// 还在跑的命令的输出 → 预览：只留最后 [`LIVE_PREVIEW_LINES`] 行（进度条用 `\r` 覆写的行只留最后一截），
/// 前面有省略时开头注明；其余处理同 [`output_preview`]。
pub fn output_tail_preview(text: &str) -> String {
    let lines: Vec<&str> = text
        .trim_matches(['\n', '\r'])
        .lines()
        .map(|l| l.trim_end_matches('\r').rsplit('\r').next().unwrap_or(""))
        .collect();
    let skipped = lines.len().saturating_sub(LIVE_PREVIEW_LINES);
    let body = output_preview(&lines[skipped..].join("\n"));
    if skipped == 0 { body } else { format!("… 前面 {skipped} 行未显示\n{body}") }
}

/// 制表符展开到下一个 4 列制表位（按字符数算列，不管中文宽度）。
fn expand_tabs(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut col = 0;
    for c in line.chars() {
        if c == '\t' {
            let n = 4 - col % 4;
            out.extend(std::iter::repeat_n(' ', n));
            col += n;
        } else {
            out.push(c);
            col += 1;
        }
    }
    out
}

/// 带会话归属的事件：一条连接上可以同时有多个会话。
///
/// `session` 为 ACP 的 sessionId；连接级事件（`Connected` / `Status` /
/// `Fatal` / `SessionFailed`）为 `None`。
#[derive(Debug, Clone, PartialEq)]
pub struct RoutedEvent {
    pub session: Option<String>,
    pub event: KernelEvent,
}

/// 用户消息里的一张图片附件（base64）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptImage {
    /// MIME 类型，如 `image/png`
    pub media_type: String,
    /// 图片字节（base64 编码）
    pub data: String,
}

/// 一条用户提示词：文本 + 可选图片附件 + 聊天的文本附件（内容内联进 `text`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserPrompt {
    pub text: String,
    pub images: Vec<PromptImage>,
    /// 聊天会话带的文本文件（内容拼进 `text`，见 [`attach::compose`]）；代码会话恒为空
    pub attachments: Vec<attach::TextAttachment>,
}

impl UserPrompt {
    /// 纯文本提示词。
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), images: Vec::new(), attachments: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.images.is_empty() && self.attachments.is_empty()
    }
}

/// 子任务一次执行的终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentOutcome {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentActivity {
    Running,
    RequiresAction,
    Idle,
    Unknown,
}

impl SubagentOutcome {
    pub fn tool_status(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// 用户从子任务详情发起的操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentRequest {
    Retry,
    FollowUp(String),
}

impl SubagentRequest {
    pub fn user_message(&self) -> String {
        match self {
            Self::Retry => "重试子任务".into(),
            Self::FollowUp(text) => format!("继续子任务：{text}"),
        }
    }
}

/// 子任务请求的投递位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentDispatch {
    Started { task: String },
    Queued,
}

/// 事件接收端：内核线程内直接调用，实现方负责跨线程投递。
pub type EventSink = Arc<dyn Fn(RoutedEvent) + Send + Sync + 'static>;

/// UI → 内核的指令。
#[derive(Debug, Clone)]
pub enum KernelCommand {
    /// 创建会话；`cwd` 为空用内核的默认工作目录
    NewSession { token: u64, cwd: Option<PathBuf>, kind: SessionKind },
    /// 续接一个已有会话（ACP `session/resume`，其次 `session/load`）；
    /// 都不支持或失败时退回新建，结果经 `Started { resumed }` 报告
    ResumeSession { token: u64, session_id: String, cwd: Option<PathBuf>, kind: SessionKind },
    /// 向某会话发送一轮用户消息
    Prompt { session: String, prompt: UserPrompt },
    /// 请求取消某会话的当前轮
    Cancel { session: String },
    /// 切换某会话的权限模式（ACP `session/set_mode`，如 `default` / `plan`）
    SetMode { session: String, mode_id: String },
    /// 切换某会话的模型（ACP `session/set_config_option`）
    SetModel { session: String, model: String },
    /// 切换某会话的思考档位：原生 `thought_level` 走 ACP `session/set_config_option`，
    /// 把思考强度塞在 `modes` 里的 agent（如 pi-acp）走 `session/set_mode`
    SetThinking { session: String, level: String },
    /// 按 initialize 上报的方法登录
    Authenticate { method_id: String },
    /// 关闭内核（断开连接、终止子进程）
    Shutdown,
}

/// 开会话时交给内核的东西（以后再加会话级选项只往这里添字段）。
#[derive(Debug, Clone, Default)]
pub struct SessionSpec {
    /// None = 内核的默认目录（聊天会话也传 `<数据目录>/chat`，见 [`SessionKind`]）
    pub cwd: Option<PathBuf>,
    /// 会话类型：聊天会话只给联网和全局记忆，不带工作目录相关的东西
    pub kind: SessionKind,
}

impl SessionSpec {
    /// Code 会话（有工作目录那套）。
    pub fn code(cwd: Option<PathBuf>) -> Self {
        Self { cwd, kind: SessionKind::Code }
    }
}

/// 内核保存的完整历史现状；字节数是排查用的估算，不代替进程内存测量。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct KernelHistoryStats {
    pub resident_sessions: usize,
    pub dormant_sessions: usize,
    pub transitioning_sessions: usize,
    pub resident_bytes: usize,
}

/// 可更换内核的统一抽象。
///
/// 实现方负责把指令转发到自己的运行时；事件一律经
/// [`AcpKernel::spawn`] 注入的 [`EventSink`] 异步回报。
pub trait Kernel: Send + Sync {
    /// 内核种类标识（"acp"、"builtin"…，用于 UI 显示与日志）。
    fn kind(&self) -> &'static str;
    /// 展示名（如 agent 自报名称）。
    fn label(&self) -> String;
    /// 创建一个会话；结果经 `Started` / `SessionFailed` 事件异步回报，
    /// 事件里带回同一个 `token`。
    fn new_session(&self, token: u64, spec: SessionSpec) -> anyhow::Result<()>;
    /// 续接之前的会话（`session_id` 为内核侧 ID）；结果经 `Started` 回报，
    /// 其 `resumed` 表示上下文是否得以延续。`history` 是该会话的本地日志：
    /// 自己保有上下文的内核（ACP agent）忽略它，进程内内核用它重建上下文。
    /// 默认实现：不支持续接，直接新建。
    fn resume_session(
        &self,
        token: u64,
        session_id: &str,
        spec: SessionSpec,
        history: &[Record],
    ) -> anyhow::Result<()> {
        let _ = (session_id, history);
        self.new_session(token, spec)
    }
    /// 能不能开聊天会话（[`SessionKind::Chat`]）。ACP agent 都是写代码的，不能 —— 默认不能。
    fn supports_chat(&self) -> bool {
        false
    }
    /// 向某会话发送一轮用户消息（文本 + 可选图片）；返回仅代表「已投递」。
    fn send_prompt(&self, session: &str, prompt: UserPrompt) -> anyhow::Result<()>;
    /// 在同一会话推进目标，直到验收通过、遇到阻塞或用户停止。
    fn send_goal(
        &self,
        _session: &str,
        _prompt: UserPrompt,
        _objective: String,
    ) -> anyhow::Result<()> {
        anyhow::bail!("当前内核不支持 /goal")
    }

    fn resume_goal(&self, _session: &str) -> anyhow::Result<()> {
        anyhow::bail!("当前内核不支持恢复目标")
    }
    /// 请求取消某会话的当前轮（尽力而为）。
    fn cancel(&self, session: &str) -> anyhow::Result<()>;
    /// 当前是否允许单独停止这个子任务。
    fn can_cancel_subagent(&self, _session: &str, _task: &str) -> bool {
        false
    }
    /// 停止这个子任务，主轮和同批其他任务继续运行。
    fn cancel_subagent(&self, _session: &str, _task: &str) -> anyhow::Result<()> {
        anyhow::bail!("当前内核不支持单独停止子任务")
    }
    /// 给活动子任务插话，或在主会话空闲时启动一次重试 / 续跑。
    fn request_subagent(
        &self,
        _session: &str,
        _task: &str,
        _request: SubagentRequest,
    ) -> anyhow::Result<SubagentDispatch> {
        anyhow::bail!("当前内核不支持重试或续跑子任务")
    }
    /// 应答一个 [`KernelEvent::PermissionRequest`]：`Some(选项 ID)` 选择，
    /// `None` 表示取消（等同拒绝且不再追问）。
    fn resolve_permission(&self, request_id: u64, option_id: Option<String>) -> anyhow::Result<()>;

    /// 同 [`resolve_permission`](Self::resolve_permission)，另外带上「只写这些块」。
    /// 只有自研内核的写文件 / 改文件认它；别的内核忽略 `grant`，按整个动作放行。
    fn resolve_permission_with(
        &self,
        request_id: u64,
        option_id: Option<String>,
        grant: Option<PartialGrant>,
    ) -> anyhow::Result<()> {
        let _ = grant;
        self.resolve_permission(request_id, option_id)
    }
    /// 应答一个 [`KernelEvent::UserQuestion`]（自研内核的 `ask_user` 工具）。
    /// 默认不支持：ACP 内核没有对应的提问通道。
    fn resolve_question(&self, request_id: u64, answer: QuestionAnswer) -> anyhow::Result<()> {
        let _ = (request_id, answer);
        anyhow::bail!("这个内核不支持向用户提问")
    }
    /// 运行中插话：把 `prompt` 追加成下一步的用户消息（模型下一轮就能看见）。
    ///
    /// 只在该轮「步间安全点」落地——上一步的 assistant 工具调用和全部结果都已写进历史、
    /// 下一轮请求还没发，所以不会破坏两者的配对；模型刚说完最后一段话时插的话会多跑一步
    /// 再收尾，步数用尽 / 取消则丢弃并发 `Notice` 让用户重发。
    /// 界面目前只让插纯文字（`SteerInjected` 不带附件，带图的历史 / 气泡会缺内容）。
    /// 默认不支持（ACP agent 由对方决定何时读输入）。
    fn steer(&self, session: &str, prompt: UserPrompt) -> anyhow::Result<()> {
        let _ = (session, prompt);
        anyhow::bail!("当前内核不支持运行中插话")
    }
    /// 切换权限模式；结果经 `Status` 事件回报，不支持的 agent 会被忽略。
    fn set_mode(&self, session: &str, mode_id: &str) -> anyhow::Result<()>;
    /// 按 agent 上报的方法登录；终端方法由内核另起交互进程
    fn authenticate(&self, method_id: &str) -> anyhow::Result<()> {
        let _ = method_id;
        anyhow::bail!("当前内核不支持登录")
    }
    /// 切换某会话之后各轮使用的模型；默认不支持。
    fn set_model(&self, session: &str, model: &str) -> anyhow::Result<()> {
        let _ = (session, model);
        anyhow::bail!("当前内核不支持切换模型")
    }
    /// 临时覆盖某会话的思考档位（`None` = 回到档案里的那份）；默认不支持。
    /// 只作用于这一轮之后发出的请求，不改设置文件
    fn set_thinking(&self, session: &str, level: Option<&str>) -> anyhow::Result<()> {
        let _ = (session, level);
        anyhow::bail!("当前内核不支持切换思考强度")
    }
    /// 聊天会话的「联网」开关（会话级，下一轮开头生效）；默认不支持。
    fn set_web(&self, session: &str, web: bool) -> anyhow::Result<()> {
        let _ = (session, web);
        anyhow::bail!("当前内核不支持关联网")
    }
    /// 更新各模型的上下文窗口（模型 ID → token；界面取到模型列表后推过来，自动压缩用）。默认忽略。
    fn set_context_windows(&self, windows: std::collections::HashMap<String, u64>) {
        let _ = windows;
    }
    /// 更新各模型的单次输出上限（模型 ID → token；界面取到模型列表后推过来，请求时下发 `max_tokens`）。
    /// 默认忽略。
    fn set_max_output_tokens(&self, tokens: std::collections::HashMap<String, u64>) {
        let _ = tokens;
    }
    /// 更新「看不了图片」的模型名单（端点回过 400 的，界面记在设置里推过来）：
    /// 这些模型的请求里历史图片换成文字占位。默认忽略。
    fn set_no_vision_models(&self, models: Vec<String>) {
        let _ = models;
    }
    /// 更新每个父会话同时运行的子任务上限，对之后的派发和续跑生效。
    fn set_subagent_concurrency(&self, _limit: usize) {}
    /// 把某会话较早的对话压缩成摘要（手动压缩，会话空闲时）：经 `Compacting` →
    /// `Compacted` / `CompactFailed` → `TurnEnded` 回报。默认不支持。
    fn compact(&self, session: &str) -> anyhow::Result<()> {
        let _ = session;
        anyhow::bail!("当前内核不支持压缩上下文")
    }
    /// 能不能回退对话（[`Kernel::rewind`]）。上下文在 agent 进程里的内核不能。
    fn supports_rewind(&self) -> bool {
        false
    }
    /// 把会话上下文换成 `history`（本地日志）折算出的样子：回退到某条用户消息之前用。
    /// 会话空闲时才调用。默认不支持。
    fn rewind(&self, session: &str, history: &[Record]) -> anyhow::Result<()> {
        let _ = (session, history);
        anyhow::bail!("当前内核不支持回退对话")
    }
    /// 重新读 MCP 配置、重连全部服务器；结果经 `McpStatus` 回报。默认没有 MCP。
    fn reload_mcp(&self) {}
    /// 回收长时间未调用的 MCP 连接；工具缓存保留。默认没有 MCP。
    fn reclaim_idle_mcp(&self) {}
    /// 重连一个没连上的 MCP 服务器（设置页的「重新连接」）。
    fn reconnect_mcp(&self, _server: &str) {}
    /// 清除一个 MCP 服务器存着的登录状态（OAuth 令牌），并重连它：状态回到「没连上 / 需要登录」。
    /// 默认没有 MCP，什么也不做。
    fn clear_mcp_auth(&self, _server: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// 换一批启用的插件（启用 / 停用之后）：自研内核接它们的 MCP 服务、技能和钩子，
    /// ACP 内核在之后新开 / 续接的会话里把插件的 MCP 服务交给 agent。
    fn set_plugins(&self, _plugins: Vec<plugin::Plugin>) {}
    /// 会话不再使用时调用（切走 / 关掉）：内核可以停掉它起的后台命令、释放上下文。
    fn close_session(&self, _session: &str) {}
    /// 停掉一条后台命令（自研内核的 `shell_background` 起的）。默认没有后台命令。
    fn stop_background_task(&self, _id: &str) {}
    /// 撤销一条后台命令的续办（只撤回转交给模型这一步，进程照跑）。默认没有后台命令。
    fn cancel_background_followup(&self, _id: &str) {}

    /// 会话空闲时尝试领取一个已完成任务；重复通知不会重复开轮。
    fn resume_background(&self, _session: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
    /// 只检查后台子任务的续办。后台命令的就绪状态随任务快照送达。
    fn subagent_resume_ready(&self, _session: &str) -> bool {
        false
    }
    /// 把空闲会话的完整历史落盘；默认不实现（ACP 内核不做）。
    /// 实现方在自身工作线程里做磁盘 I/O，调用方不得在界面线程直接调用。
    fn hibernate_session(&self, _session: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// 预恢复休眠的完整历史；会话 ID 和其余状态不变，不产生新的 `Started`。
    fn wake_session(&self, _session: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// 完整历史的驻留 / 休眠现状，供内存日志和压测使用。
    fn history_stats(&self) -> KernelHistoryStats {
        KernelHistoryStats::default()
    }
    /// 空闲时能否关闭并在下次发送时恢复上下文；只有支持续接的外部内核返回 true。
    fn can_idle_shutdown(&self) -> bool {
        false
    }
    /// 关闭内核。
    fn shutdown(&self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_context_overflow() {
        assert!(is_context_overflow(
            "HTTP 400: This model's maximum context length is 128000 tokens. However, your messages resulted in 130000 tokens."
        ));
        assert!(is_context_overflow(
            "HTTP 400: prompt is too long: 210000 tokens > 200000 maximum"
        ));
        assert!(is_context_overflow("HTTP 400: 输入超出上下文长度限制"));
        assert!(!is_context_overflow("HTTP 429: Resource has been exhausted"));
    }

    #[test]
    fn output_preview_keeps_short_output() {
        assert_eq!(output_preview("\n     1\tfn main() {}  \n\n"), "1  fn main() {}");
        assert_eq!(output_preview(""), "");
    }

    #[test]
    fn output_preview_strips_common_indent() {
        // 读文件的行号列：右对齐 + 制表符，去掉共同缩进后行号仍然右对齐
        let read = "     9\tlet a = 1;\n    10\t\tb();\n    11\t";
        assert_eq!(output_preview(read), " 9  let a = 1;\n10      b();\n11");
        // 空行不参与计算共同缩进
        assert_eq!(output_preview("  a\n\n    b"), "a\n\n  b");
    }

    #[test]
    fn output_tail_preview_keeps_the_latest_lines() {
        assert_eq!(output_tail_preview("a\nb"), "a\nb");
        assert_eq!(output_tail_preview("10%\r50%\r100%\ndone\n"), "100%\ndone");
        let text = (1..=20).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
        let out = output_tail_preview(&text);
        assert!(out.starts_with("… 前面 8 行未显示\n9\n"));
        assert!(out.ends_with("\n20"));
    }

    #[test]
    fn output_preview_clips_lines() {
        let text: String = (1..=100).map(|i| format!("line {i}\n")).collect();
        let out = output_preview(&text);
        let rows: Vec<&str> = out.lines().collect();
        assert_eq!(rows.len(), OUTPUT_PREVIEW_LINES + 1);
        assert_eq!(rows[OUTPUT_PREVIEW_LINES - 1], format!("line {OUTPUT_PREVIEW_LINES}"));
        assert_eq!(
            rows[OUTPUT_PREVIEW_LINES],
            format!("… 其余 {} 行未显示", 100 - OUTPUT_PREVIEW_LINES)
        );
    }

    #[test]
    fn output_preview_clips_long_lines_and_total_size() {
        let out = output_preview(&"中".repeat(1000));
        assert_eq!(out.chars().count(), OUTPUT_PREVIEW_LINE_CHARS + 1);
        // 每行都很长时按总字符数提前收住
        let text = vec!["x".repeat(500); 30].join("\n");
        let out = output_preview(&text);
        assert!(
            out.chars().count() < OUTPUT_PREVIEW_CHARS + 2 * OUTPUT_PREVIEW_LINE_CHARS,
            "{}",
            out.len()
        );
        assert!(out.ends_with("行未显示"), "{out}");
    }

    #[test]
    fn subagent_usage_and_finished_serialization_preserve_tokens_and_backcompat() {
        let routed = KernelEvent::UsageUpdated {
            input_tokens: 120,
            output_tokens: 45,
            reasoning_tokens: 15,
            context_tokens: 999,
            cache_read_tokens: 80,
            task: None,
        }
        .for_subagent("t1");
        assert_eq!(
            routed,
            Some(KernelEvent::UsageUpdated {
                input_tokens: 120,
                output_tokens: 45,
                reasoning_tokens: 15,
                context_tokens: 999,
                cache_read_tokens: 80,
                task: Some("t1".into()),
            })
        );

        let legacy_json = r#"{"type":"subagent_finished","data":{"task":"t1","outcome":"completed","reason":"end_turn","report":"ok"}}"#;
        let legacy: KernelEvent = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(
            legacy,
            KernelEvent::SubagentFinished {
                task: "t1".into(),
                outcome: SubagentOutcome::Completed,
                reason: "end_turn".into(),
                report: Some("ok".into()),
                input_tokens: 0,
                output_tokens: 0,
                reasoning_tokens: 0,
            }
        );

        let finished = KernelEvent::SubagentFinished {
            task: "t1".into(),
            outcome: SubagentOutcome::Completed,
            reason: "end_turn".into(),
            report: Some("ok".into()),
            input_tokens: 300,
            output_tokens: 90,
            reasoning_tokens: 20,
        };
        let encoded = serde_json::to_string(&finished).unwrap();
        assert_eq!(serde_json::from_str::<KernelEvent>(&encoded).unwrap(), finished);
    }
}
