//! 单个对话会话的状态，以及把内核事件 / 演示步骤应用到对话记录上。

use crate::demo::*;
use crate::model::*;
use crate::settings::KernelChoice;
use crate::usage::Streamed;
use claudesktop_core::{
    AvailableCommandView, CompactionView, ConfigOptionView, ContextBreakdown, ContextUsageView,
    CostView, DiffView, Kernel, KernelEvent, ModeView, Record, SessionKind, SessionLog,
    SessionMeta,
};
use gpui_kit::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) mod blocks;
pub(crate) mod cache;
pub(crate) mod layout;
pub(crate) mod nav;
pub(crate) mod replay;
pub(crate) mod wheel;
pub(crate) mod wheel_trace;

use layout::new_list_state;
pub use layout::{
    Activity, LIVE_CMD_PREVIEW_LINES, LIVE_PARALLEL_MAX, LIVE_THINK_LINES, ListMetrics,
    LivePreview, LivePreviewContent, Row, RowLayout, StepGroup, TurnSummary, TurnUsage,
};
pub use nav::{RAIL_MAX_BARS, active_bar_for_turn, sample_rail_indices};

pub use wheel::{DEFAULT_FRAME_DT, WheelInput, WheelScroll};

/// 内核没上报模型时显示的模型名（统计时当作「未知模型」）
pub const UNKNOWN_MODEL: &str = "默认模型";

pub(crate) struct PendingSteer {
    pub(crate) text: SharedString,
    pub(crate) queued_at: Instant,
}

/// 一个对话会话：自己的对话记录、忙闲、模式、模型。一条内核连接上可以同时有多个。
pub struct Session {
    pub title: SharedString,
    /// 这个会话跑在哪种内核上（空会话可以换，有对话后固定）
    pub kernel: KernelChoice,
    /// 会话绑定的内核槽 key（[`KernelChoice::key`]）：事件按它找槽
    pub kernel_key: String,
    /// 建立内核会话时选中的来源与编排执行模型。
    pub builtin_profile: Option<usize>,
    pub builtin_executor: Option<crate::settings::OrchestratorModel>,
    /// 会话连接完成后、首条消息发出前提交的执行模型。
    pub pending_executor: Option<crate::settings::OrchestratorModel>,
    /// 创建时的令牌，用来把内核回的 Started / SessionFailed 对回这个会话
    pub token: u64,
    /// 未落盘会话按打开时间参与侧栏排序。
    pub(crate) opened_ms: u64,
    /// 临时会话（侧问用）：不进侧栏、不落盘、不建 `SessionMeta`、不写休眠快照，
    /// 关掉 Pane 就从内存里删掉。**所有落盘 / 列表入口都要先看这一位**
    pub ephemeral: bool,
    /// ACP sessionId（Started 之后才有；演示回放模式为 None）
    pub acp_id: Option<String>,
    /// 已向内核发出 session/new
    pub requested: bool,
    /// 可以发提示词：Started 已到，或演示回放模式
    pub ready: bool,
    pub transcript: Transcript,
    pub(crate) diff_revision: u64,
    pub(crate) diff_epoch: u64,
    pub busy: bool,
    /// 这一轮是手动压缩上下文（没有用户消息；结束时不记用时用量，不钉上一轮的计划）
    pub compact_turn: bool,
    /// 演示回放用：递增即取消正在播放的脚本
    pub cancel_token: u64,
    /// 对话记录的虚拟列表状态（只渲染可见的行）；默认跟随到底，用户往上翻就停，翻回底部再跟
    pub list: ListState,
    /// 每行上次测量时的指纹（[`Session::row_key`]）
    pub measured: Vec<u64>,
    /// 列表里的每一行画哪条记录（[`Row`]）；很大的已完成回复拆成多行后，行数和记录数不一样。
    /// 和 `measured`、`layout` 的下标口径：`rows` / `measured` 用行下标，`layout` / `transcript`
    /// 用记录下标（用 [`Session::row_of`] 换算）
    pub rows: Vec<Row>,
    /// 大回复的拆块结果（记录下标 → 各块文本）
    agent_parts: HashMap<usize, std::rc::Rc<[SharedString]>>,
    /// 每条记录的第一行在 `rows` 里的下标（换算用，和 `transcript` 等长）
    row_start: Vec<usize>,
    /// 上次拆块时的记录形态（条数、是否在跑、末尾回复多长）：没变就不重拆
    rows_sig: Option<(usize, bool, usize)>,
    /// 行划分变了、列表重建之后要恢复的阅读位置：(视口顶那一行, 行内偏移, 是否贴底)
    rows_restore: Option<(Option<Row>, Pixels, bool)>,
    /// 列表末尾的运行状态行上次测量时的指纹（未测量过为 None）
    measured_status: Option<u64>,
    /// 底部思考实时预览的 4 行整块翻页状态
    pub(crate) live_think: Option<layout::LiveThinkPager>,
    /// 思考 / 工具走完后在底部预览槽原地停留的一屏（1.5 秒后收起）
    pub(crate) live_linger: Option<layout::LiveLinger>,
    /// 这一批同时在跑的可预览工具（≥2 才记）；全部结束后整批驻留
    pub(crate) live_parallel_batch: Vec<usize>,
    /// 本帧的排版度量（列宽、rem）：变了就按新字号 / 列宽重估所有行高并重测。
    /// 由内容区每帧交进来（见 [`Session::set_list_metrics`]）。
    metrics: Option<ListMetrics>,
    /// 上次已按它重估过的度量
    applied_metrics: Option<ListMetrics>,
    layout_rev: u64,
    last_sync: Option<SyncSig>,
    pub(crate) body_cache: crate::app::body_cache::BodyViewCache,
    /// 当前可选模式：自研内核按设置补齐，ACP 在 Started 后换成 agent 上报的。
    pub modes: Vec<ModeEntry>,
    pub permission_mode: usize, // modes 下标
    pub model_label: SharedString,
    /// 正在等待用户选择的登录方式；只在内存里，不进入会话日志
    pub auth: Option<AuthRequestView>,
    /// ACP 上报的完整配置（模型、思考档位及其他选项）
    pub config_options: Vec<ConfigOptionView>,
    /// ACP 上报的斜杠命令 / Skills
    pub available_commands: Vec<AvailableCommandView>,
    /// ACP 上报的上下文窗口大小，和本轮 token 分开
    pub context_size: Option<u64>,
    /// ACP 上报的会话累计费用，和本轮 token 分开
    pub context_cost: Option<CostView>,
    /// 自动演示：会话就绪后发送的提示词
    pub autoprompt: Option<claudesktop_core::UserPrompt>,
    /// 会话工作目录（侧栏按它分组；session/new 用它）
    pub cwd: PathBuf,
    /// 会话类型：聊天（没有工作目录那套）还是 Code。建好就定，发过第一条消息后不再改
    pub kind: SessionKind,
    /// 聊天会话的「联网」开关（会话级，下一轮开头生效）
    pub web: bool,
    /// 内核重连 / 会话还没 Started 时先记着，`Started` 时补交（和 `pending_thinking` 一个套路）
    pub pending_web: Option<bool>,
    /// 任务：建立时没为它选过文件夹（跑在默认目录里）。侧栏归到「任务」区，
    /// 在输入框上方的目录菜单里选个文件夹就成了项目会话
    pub task: bool,
    /// 会话跑在自己的 git worktree 里（`cwd` 就是 worktree 目录）：侧栏仍归到主项目组，
    /// 顶栏的分支 chip 用它（见 `app/worktree.rs`）
    pub worktree: Option<claudesktop_core::WorktreeMeta>,
    /// 主工作目录的当前分支（后台读取，不持久化）；worktree 会话由上面的元信息显示
    pub git_branch: Option<SharedString>,
    pub git_detached: bool,
    /// 正在后台建 worktree（建好了 `worktree` 才有值）：目录 chip 显示转圈，消息先排队
    pub worktree_busy: Option<String>,
    /// worktree 的最新状态（脏了几个文件、领先 / 落后）：`None` 内的 `None` = 还没读到，
    /// 外层 `None` = 没刷过。点开分支菜单、一轮结束时刷新，不在 render 里跑
    pub worktree_state: Option<Option<claudesktop_core::git::WorktreeStatus>>,
    /// 现在不能一键合并回主目录的原因（主目录脏了 / 不在 base 上），和 `worktree_state` 一起刷新
    pub worktree_blocker: Option<String>,
    /// 项目配置里的 `worktree` 一栏（`refresh_worktree` 里读好，菜单只看这份，不在 render 里跑 git）
    pub worktree_config: Option<claudesktop_core::project::WorktreeConfig>,
    /// 这次运行里试过重新检出丢了的 worktree 没有（只试一次，见 `ChatApp::repair_worktree`）
    pub worktree_repair_tried: bool,
    /// 持久化元信息：首条消息发出后才建档（空会话不落盘）
    pub meta: Option<SessionMeta>,
    /// 托管子会话的归属（父会话元信息 ID 等）；普通会话为 None
    pub origin: Option<claudesktop_core::SessionOrigin>,
    /// 运行期父会话令牌：`ChildSessionCreated` 时按内核会话 ID 找父会话填上；
    /// 冷启动的历占位按 `origin.parent_id` 反查。用户永远不能操作子会话
    pub parent_token: Option<u64>,
    /// 追加式日志；恢复的会话在第一次写入时才打开
    pub log: Option<SessionLog>,
    /// 从磁盘恢复、还没接上内核会话的历史会话（不自动 session/new）
    pub restored: bool,
    /// 界面显示数据是否已加载；启动历史从日志读取，连接中的休眠会话从显示快照恢复
    pub history_loaded: bool,
    pub history_loading: bool,
    pub history_error: Option<String>,
    pub(crate) display_snapshot: Option<Arc<cache::DisplaySnapshot>>,
    pub(crate) blocks: blocks::BlockCache,
    pub blocks_error: Option<String>,
    pub(crate) display_scroll: Option<(ListOffset, bool)>,
    cached_user_count: usize,
    pub(crate) deferred_events: Vec<(String, claudesktop_core::RoutedEvent)>,
    /// 从磁盘搜索跳过来时，等日志加载完再定位到第几轮
    pub pending_reveal_turn: Option<usize>,
    /// 历史会话正在续接：Started 到达时告诉用户上下文是否延续
    pub resuming: bool,
    /// 正在后台恢复完整历史并回退内核上下文；期间新消息先排队
    pub kernel_rewinding: bool,
    /// 内核会话建立前选的模型：Started 之后再告诉内核
    pub pending_model: Option<String>,
    /// agent 档案记的上次模型（`AcpSettings::last_model` 的快照）：Started 后 agent 没报模型就切过去
    pub last_model: Option<String>,
    /// 待同步给内核的权限模式：新会话默认值、保存的会话选择或连接前新选的模式。
    /// `Started` 时交给内核后清掉。
    pub pending_mode: Option<String>,
    /// 会话级思考档位（输入框那个下拉选的）；`None` = 跟随设置里的档案，
    /// 「默认」这一项也是 `None`（不发字段）
    pub thinking: Option<claudesktop_builtin::ThinkingLevel>,
    /// 会话建立前选的档位：`Started` 时再交给内核（和 `pending_model` 一个套路）
    pub pending_thinking: Option<Option<claudesktop_builtin::ThinkingLevel>>,
    /// ACP 会话在没连上内核（空闲回收 / 内核刚换）时选的思考档位：
    /// `Started` 时补发给 agent，否则用户这次切换会被重连后的旧值无声盖掉
    pub pending_acp_thinking: Option<String>,
    /// 本轮累计的 token，一轮结束时写进日志后清零
    pub turn_usage: TurnUsage,
    /// 本轮收到、端点还没数过的输出（正文 + 思考）：流式期间状态行据此估算 token，
    /// 每次 `UsageUpdated` 到来时清掉（那之前的输出已经被端点数过了）
    turn_streamed: Streamed,
    /// 流式 chunk 的合批缓冲：先攒在这里，每 `STREAM_FLUSH` 才并进正文一次。
    /// chunk 来多快就画多快的话，长回复期间「补齐半截标记」会让整篇 markdown 每个 chunk
    /// 重解析一次（见 chat.rs 的 `reading_markdown`），合批把解析和重画压到每秒约 20 次
    stream_pending: String,
    /// 缓冲喂给哪一行：true = 思考，false = 正文
    stream_pending_thought: bool,
    /// 上一次并进正文的时刻（初始化为「很久以前」，第一个 chunk 立即上屏）
    stream_flushed_at: Instant,
    /// 上次调用方取走进标志（[`Session::take_stream_dirty`]）之后是否又并进过：
    /// 没并进过的 chunk 不改对话内容，不用重画
    stream_dirty: bool,
    /// 本轮开始的时刻（状态条计时用；只在 busy 时有意义）
    pub turn_started: Option<Instant>,
    /// 用户手动改过标题（首条消息不再覆盖）
    pub renamed: bool,
    /// 标题已是模型起的（`TitleGenerated`；之后不再用首条消息覆盖）
    pub title_generated: bool,
    /// 每行在当前视图下怎么画（[`Session::sync_list`] 每帧重算，渲染与测量指纹共用）
    pub layout: Vec<RowLayout>,
    /// 用户点开的过程组（按组第一行的下标）
    pub open_groups: HashSet<usize>,
    /// 用户主动收起的「活跃且只有几步」的过程组（按组第一行的下标）：
    /// 这类组默认展开，点一下收起来（见 `Session::compute_layout`）
    pub folded_live_groups: HashSet<usize>,
    /// 最近一次用户手动点了组头的那一组：只有它播展开 / 收起的弹簧过渡。
    /// 新行涌入、正文到达导致的自动收起不播（否则每出一行列表都抖一下）
    pub animated_group: Option<usize>,
    /// 每轮的用时和用量（按发起消息或后台通知的下标），挂在这一轮回复末尾
    pub turn_summaries: HashMap<usize, TurnSummary>,
    /// 输入框上方的计划收成一行
    pub plan_folded: bool,
    pub(crate) plan_revision: u64,
    /// 上下文里的 token（最近一次请求结束时内核报告的；0 = 不知道，输入框旁不显示用量）。
    /// 自研内核每走完一步工具循环就更新一次，跑着的时候也跟着涨
    pub context_tokens: u64,
    /// 上下文五类拆分（自研内核报的；ACP 外部内核和续接的会话没有，悬停卡降级成单色）。
    /// 和 `context_tokens` 一起更新
    pub context_breakdown: Option<ContextBreakdown>,
    /// 悬停卡里的文件分项展开了（按会话记：切走再切回来还是原样）
    pub context_files_open: bool,
    /// 正在从日志重放：新的思考块不计时（用时从日志里的 `Record::Thought` 取）
    replaying: bool,
    /// 刚收尾的那段思考的用时，等调用方取走写进日志（[`Session::take_thought_done`]）
    thought_done: Option<u64>,
    /// 端点限流 / 出错，内核正等着自动重试（下一个实质事件到达时清掉）
    pub retry: Option<Retry>,
    /// 不在眼前时这一轮结束了（回复完 / 出错），用户还没切过来看；侧栏标点、可按它筛选。只在内存里
    pub unread: bool,
    /// 这一轮跑着时用户又发的消息（先进先出）：这一轮正常结束就发出第一条，见 `ChatApp::dispatch_queued`。只在内存里
    pub queued: Vec<QueuedPrompt>,
    /// 内核已收下、还没注入上下文的插话，只在列表末尾显示。
    pub(crate) pending_steers: VecDeque<PendingSteer>,
    /// 这一轮跑着时点了 `/compact`：排在这轮后面，轮子正常结束后、发排队的消息之前压（见
    /// `ChatApp::queued_compaction`）。用户停下 / 这一轮出错时撤掉并说明。只在内存里
    pub compact_queued: bool,
    /// 用户按了停止、内核还没回这一轮的结束：这期间发的消息先排队，等结束到了再发
    /// （不然迟到的「已取消」会落在新的一轮头上，把它提前收掉）
    pub stopping: bool,
    /// 下次同步列表时滚到这一行（从搜索结果跳过来）
    pub reveal: Option<usize>,
    /// 滚轮平滑滚动进行中（见 [`WheelInput`]）；跳转、回到底部时清掉，免得两边抢
    pub wheel: Option<WheelInput>,
    /// 跟随状态机（滞回 + 方向 + 强制跟随窗口，见 [`ScrollFollow`]）
    pub follow: ScrollFollow,
    /// 对话区导航缓存（用户消息锚点）与上滑提示状态
    pub(crate) nav_anchors: nav::UserAnchorCache,
    pub(crate) nav: nav::ScrollNavState,
    /// 展开 / 收起卡片时把被点的那一行钉在屏幕原位（GPUI 版的 `pinNode`）
    pub pin: Option<RowPin>,
    /// 刚在权限卡上「拒绝并说明」或提问面板「自己说」：输入框的占位文字提示，用户输入或发送时清掉
    pub steering: Option<&'static str>,
    /// 最近一轮输入命中提示缓存的比例（%）；端点没报告时为 None
    pub cache_hit: Option<u32>,
    /// 收到过的内容事件个数，和 `seen_seq` 比较判断往上翻的时候底下有没有来新内容
    content_seq: u64,
    /// 列表最后一次跟在底部时的 `content_seq`
    seen_seq: u64,
    /// 子任务的过程，按 task 调用 ID（见 [`SubagentRun`]）
    pub subagents: HashMap<String, SubagentRun>,
    /// 正在看哪个子任务的详情页（task 调用 ID）；None = 看对话。只在内存里
    pub viewing_task: Option<String>,
    pub pending_subagent: Option<(String, claudesktop_core::SubagentRequest)>,
    /// 上一个目标的进度用日志恢复，用户确认后才交回内核执行。
    pub goal: Option<claudesktop_core::GoalProgress>,
    pub goal_recovery: bool,
    pub pending_goal_resume: bool,
    pub next_subagent_view: Option<String>,
    /// 最新一轮在审查页里撤回过块：下一条消息发出时附上说明（见 `claudesktop_core::review::review_note`）。
    /// 只是「要不要去读日志」的提示，说明本身从日志现算
    pub review_pending: bool,
    /// 展开了全部文件的改动卡片（按回复末尾那一行的下标）。只在内存里
    pub(crate) changes_open: HashSet<usize>,
    /// 最新一轮的改动撤回到了什么程度（审查页或改动卡片上的「撤回」写盘后更新）。
    /// 只在内存里：重启后卡片照常显示「撤回」，再点一次结果不变
    pub undo: Option<TurnUndo>,
    /// 最近一次「看过或有事发生」的时刻（LRU 冷会话回收按它排，见
    /// `ChatApp::reclaim_idle_sessions`）；每秒的计时器在更新，始终有效
    last_touch: Instant,
}

/// Includes in-place changes (streaming, tool output and card expansion) in layout invalidation.
#[derive(Default, serde::Serialize)]
#[serde(transparent)]
pub struct Transcript {
    items: Vec<ChatItem>,
    #[serde(skip)]
    revision: u64,
}

impl std::ops::Deref for Transcript {
    type Target = Vec<ChatItem>;

    fn deref(&self) -> &Self::Target {
        &self.items
    }
}

impl std::ops::DerefMut for Transcript {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.revision = self.revision.wrapping_add(1);
        &mut self.items
    }
}

#[derive(Clone, Copy, PartialEq)]
struct SyncSig {
    layout_rev: u64,
    transcript_rev: u64,
    content_seq: u64,
    rows: usize,
    view: ViewMode,
    metrics: Option<ListMetrics>,
    images: u64,
    status_key: u64,
    busy: bool,
    compact_turn: bool,
    undo: Option<TurnUndo>,
}

/// 某一轮的改动撤回到了什么程度，见 [`Session::undo`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnUndo {
    /// 第几条用户消息那一轮（从 0 数）
    pub turn: usize,
    /// 能撤回的块全撤回了（否则是撤回了一部分）
    pub all: bool,
    /// 对着 diff 数过；重开的会话从日志只看得出「撤回过」，切过来时再数（`ChatApp::settle_undo`）
    pub exact: bool,
}

/// 一个子任务（自研内核的 `task` 调用）的过程：子 agent 的思考、回复和工具调用。
/// 主会话的对话记录里只有 task 那一张卡片，这些在子任务详情页里看。
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct SubagentRun {
    /// 角色名（旧日志里没有 `SubagentStarted`，为空）
    pub agent: SharedString,
    /// 主 agent 交给它的任务说明（同上，旧日志为空）
    pub prompt: SharedString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo_id: Option<String>,
    /// 按发生顺序：`Thinking` / `Agent` / `Tool`
    pub items: Vec<ChatItem>,
    #[serde(default)]
    pub outcome: Option<claudesktop_core::SubagentOutcome>,
    #[serde(default)]
    pub report_index: Option<usize>,
    #[serde(default)]
    pub activity: Option<claudesktop_core::SubagentActivity>,
    #[serde(default)]
    messages: HashMap<String, usize>,
    /// 本子任务累计消耗的 token（实时来自 `UsageUpdated { task: Some(..) }`，重放来自 `SubagentFinished`）
    #[serde(default)]
    pub usage: TurnUsage,
    /// 子任务最近一次请求结束时的上下文 token
    #[serde(default)]
    pub context_tokens: u64,
    /// 端点尚未上报本步用量时的流式输出估算（只在内存里）
    #[serde(skip)]
    pub streamed: Streamed,
    /// 子任务内容变更序号（供详情页自动跟底待命态 & 「回到底部」未读点判断）
    #[serde(skip)]
    pub content_seq: u64,
    /// 仅供右侧栏退场用，历史重放不补播。
    #[serde(skip)]
    pub finished_at: Option<Instant>,
    /// 托管子会话的内核侧 ID（`父会话/调用 ID`）：卡片点开时直接跳到那个只读会话。
    /// 旧日志和老的 `Subagent*` 路径没有，为空
    #[serde(default)]
    pub child_id: SharedString,
    #[serde(default)]
    pub background: bool,
}

impl SubagentRun {
    fn mark_finished(&mut self, replaying: bool) {
        if !replaying {
            self.finished_at.get_or_insert_with(Instant::now);
        }
    }

    pub fn bump_content(&mut self) {
        self.content_seq = self.content_seq.wrapping_add(1);
    }

    /// 子任务当前总消耗 token 及是否为端点准数（`false` = 仅流式估算）。
    pub fn live_total_tokens(&self, running: bool) -> (u64, bool) {
        let reported_total = self.usage.input.saturating_add(self.usage.output);
        if self.usage.reported || reported_total > 0 {
            let extra = if running { self.streamed.tokens() } else { 0 };
            (reported_total.saturating_add(extra), true)
        } else if running {
            (self.streamed.tokens(), false)
        } else {
            (0, false)
        }
    }

    /// 子任务当前上下文大小及是否为端点准数（`false` = 仅流式估算）。
    pub fn live_context_tokens(&self, running: bool) -> (u64, bool) {
        if self.context_tokens > 0 {
            let extra = if running { self.streamed.tokens() } else { 0 };
            (self.context_tokens.saturating_add(extra), true)
        } else if running {
            (self.streamed.tokens(), false)
        } else {
            (0, false)
        }
    }

    fn push_text(&mut self, text: &str, thought: bool) {
        self.bump_content();
        let last = self.items.len().checked_sub(1);
        let keyed = last.is_some_and(|last| self.messages.values().any(|index| *index == last));
        match (self.items.last_mut(), thought) {
            (Some(ChatItem::Thinking { text: buf, streaming: true, .. }), true) => {
                buf.push_str(text)
            }
            (Some(ChatItem::Agent(buf)), false) if !keyed => buf.push_str(text),
            _ => {
                self.finish_thinking();
                self.items.push(if thought {
                    ChatItem::thinking(text, None)
                } else {
                    ChatItem::Agent(text.to_string())
                });
            }
        }
    }

    fn push_tool(&mut self, card: ToolCard) {
        self.bump_content();
        self.finish_thinking();
        self.items.push(ChatItem::Tool(card));
    }

    fn finish_thinking(&mut self) {
        if let Some(ChatItem::Thinking { streaming, .. }) = self.items.last_mut() {
            *streaming = false;
        }
    }

    fn finish(&mut self, outcome: claudesktop_core::SubagentOutcome, report: Option<String>) {
        self.bump_content();
        self.finish_thinking();
        if let Some(report) = report.as_deref()
            && let Some(ChatItem::Agent(last)) = self.items.last_mut()
            && last.ends_with(report)
        {
            last.truncate(last.len() - report.len());
            if last.trim().is_empty() {
                self.items.pop();
            }
        }
        for item in &mut self.items {
            if let ChatItem::Tool(card) = item
                && card.phase == ToolPhase::Running
            {
                card.phase = ToolPhase::Failed;
                card.result = "已中断".into();
            }
        }
        self.outcome = Some(outcome);
        self.report_index = report.map(|text| {
            let index = self.items.len();
            self.items.push(ChatItem::Agent(text));
            index
        });
    }

    fn update_message(&mut self, id: String, from_parent: bool, text: String, append: bool) {
        self.bump_content();
        self.finish_thinking();
        let index = *self.messages.entry(id).or_insert_with(|| {
            let index = self.items.len();
            self.items.push(if from_parent {
                ChatItem::User {
                    text: SharedString::default(),
                    images: Vec::new(),
                    files: Default::default(),
                }
            } else {
                ChatItem::Agent(String::new())
            });
            index
        });
        match self.items.get_mut(index) {
            Some(ChatItem::User { text: previous, .. }) => {
                *previous = if append { format!("{previous}{text}") } else { text }.into();
            }
            Some(ChatItem::Agent(previous)) => {
                if append {
                    previous.push_str(&text);
                } else {
                    *previous = text;
                }
            }
            _ => {}
        }
    }

    /// 调用了几次工具。
    pub fn steps(&self) -> usize {
        self.items.iter().filter(|i| matches!(i, ChatItem::Tool(_))).count()
    }

    /// 交回主会话的报告：最后一段回复（后面没再调工具）。
    pub fn report(&self) -> Option<&str> {
        let item = if self.outcome.is_some() {
            self.report_index.and_then(|index| self.items.get(index))
        } else {
            self.items.last()
        };
        match item {
            Some(ChatItem::Agent(text)) if !text.trim().is_empty() => Some(text),
            _ => None,
        }
    }
}

/// 内核的一次自动重试：状态行显示「网关限流，3 秒后第 1 次重试」。
#[derive(Debug, Clone, PartialEq)]
pub struct Retry {
    /// 上一次失败的 HTTP 状态码
    pub status: u16,
    pub attempt: usize,
    /// 预计重发的时刻
    pub at: Instant,
}

/// 进行中的过程组露出最近几步，其余收在组头里。
/// 露 6 步：命令 / 搜索刚跑完不至于立刻被挤进折叠里。
pub const LIVE_TAIL: usize = 6;

/// 流式文本两次并进正文的最小间隔：界面按这个节奏出字（每秒约 20 次），
/// 而不是 chunk 来多快就画多快（见 `Session::stream_pending`）
const STREAM_FLUSH: std::time::Duration = std::time::Duration::from_millis(50);

/// 合批间隔的上限：消息越长每次并进越贵（整篇重解析，见 `Session::stream_pending`），
/// 刷新率砍到 4 次/秒手感也无差——人眼对文字的流畅感知上限远低于此。
const STREAM_FLUSH_MAX: std::time::Duration = std::time::Duration::from_millis(250);
/// 间隔从这条消息的长度起爬坡（以下恒为 `STREAM_FLUSH`），到 `STREAM_FLUSH_LONG` 封顶。
const STREAM_FLUSH_RAMP: usize = 8 * 1024;
const STREAM_FLUSH_LONG: usize = 64 * 1024;

impl Session {
    pub(crate) fn bind_model_profile(&mut self, settings: &crate::settings::Settings) {
        if self.kernel == KernelChoice::Builtin {
            self.builtin_profile = Some(settings.builtin.active);
            self.builtin_executor =
                settings.orchestrator.executor.clone().filter(|_| settings.orchestrator.enabled);
        }
    }

    pub fn latest_plan_rows(&self) -> &[PlanRow] {
        self.transcript
            .iter()
            .rev()
            .find_map(|item| match item {
                ChatItem::Plan(rows) => Some(rows.as_slice()),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub fn todo_subagents<'a>(
        &'a self,
        row: &'a PlanRow,
    ) -> impl Iterator<Item = (&'a str, &'a SubagentRun)> {
        row.id.iter().flat_map(|id| {
            self.subagents.iter().filter_map(move |(task, run)| {
                (run.todo_id.as_ref() == Some(id)).then_some((task.as_str(), run))
            })
        })
    }

    pub fn subagent_card(&self, task: &str) -> Option<&ToolCard> {
        self.transcript.iter().rev().find_map(|item| match item {
            ChatItem::Tool(card) if card.task && card.id.as_deref() == Some(task) => Some(card),
            _ => None,
        })
    }

    #[cfg(test)]
    pub fn new(token: u64, kernel: KernelChoice, cwd: PathBuf) -> Self {
        Self::of_kind(token, kernel, cwd, SessionKind::Code)
    }

    /// 新会话，按类型：[`SessionKind::Chat`] 的会话没有工作目录那套（`task` 恒为 false），
    /// `cwd` 是数据目录下的 `chat/` 占位（见「设计说明-聊天与Code分离.md」第三章）。
    pub fn of_kind(token: u64, kernel: KernelChoice, cwd: PathBuf, kind: SessionKind) -> Self {
        let kernel_key = kernel.key();
        let is_demo = kernel == KernelChoice::Demo;
        // ACP agent 有哪些权限模式由它自己报，连上之前不预设（更不该填自研那三个）
        let is_acp = matches!(kernel, KernelChoice::Acp(_));
        Self {
            title: "新会话".into(),
            kernel,
            kernel_key,
            builtin_profile: None,
            builtin_executor: None,
            pending_executor: None,
            token,
            opened_ms: crate::app::now_ms(),
            ephemeral: false,
            acp_id: None,
            requested: false,
            ready: is_demo,
            transcript: Transcript::default(),
            diff_revision: 0,
            diff_epoch: 0,
            busy: false,
            compact_turn: false,
            cancel_token: 0,
            list: new_list_state(),
            measured: Vec::new(),
            rows: Vec::new(),
            agent_parts: HashMap::new(),
            row_start: Vec::new(),
            rows_sig: None,
            rows_restore: None,
            measured_status: None,
            live_think: None,
            live_linger: None,
            live_parallel_batch: Vec::new(),
            metrics: None,
            applied_metrics: None,
            layout_rev: 0,
            last_sync: None,
            body_cache: Default::default(),
            modes: if kind == SessionKind::Chat || is_acp {
                // 聊天没有工具要批，也就没有权限模式（Started 报的也是空表）；
                // ACP 会话连上之前不知道 agent 有哪些模式
                Vec::new()
            } else {
                default_modes()
            },
            permission_mode: 0,
            // 演示回放用假模型名；真内核等 Started 上报，没上报就一直显示「默认模型」
            model_label: if is_demo { "GLM-5.3" } else { UNKNOWN_MODEL }.into(),
            auth: None,
            config_options: Vec::new(),
            available_commands: Vec::new(),
            context_size: None,
            context_cost: None,
            autoprompt: None,
            cwd,
            kind,
            web: true,
            pending_web: None,
            task: false,
            worktree: None,
            git_branch: None,
            git_detached: false,
            worktree_busy: None,
            worktree_state: None,
            worktree_blocker: None,
            worktree_config: None,
            worktree_repair_tried: false,
            meta: None,
            origin: None,
            parent_token: None,
            log: None,
            restored: false,
            history_loaded: true,
            history_loading: false,
            history_error: None,
            display_snapshot: None,
            blocks: blocks::BlockCache::new(token),
            blocks_error: None,
            display_scroll: None,
            cached_user_count: 0,
            deferred_events: Vec::new(),
            pending_reveal_turn: None,
            resuming: false,
            kernel_rewinding: false,
            pending_model: None,
            last_model: None,
            pending_mode: None,
            thinking: None,
            pending_thinking: None,
            pending_acp_thinking: None,
            turn_usage: TurnUsage::default(),
            turn_streamed: Streamed::default(),
            stream_pending: String::new(),
            stream_pending_thought: false,
            stream_flushed_at: Instant::now()
                .checked_sub(STREAM_FLUSH)
                .unwrap_or_else(Instant::now),
            stream_dirty: false,
            turn_started: None,
            renamed: false,
            title_generated: false,
            layout: Vec::new(),
            open_groups: HashSet::new(),
            folded_live_groups: HashSet::new(),
            animated_group: None,
            turn_summaries: HashMap::new(),
            plan_folded: false,
            plan_revision: 0,
            context_tokens: 0,
            context_breakdown: None,
            context_files_open: false,
            replaying: false,
            thought_done: None,
            retry: None,
            unread: false,
            queued: Vec::new(),
            pending_steers: VecDeque::new(),
            compact_queued: false,
            reveal: None,
            wheel: None,
            follow: ScrollFollow::default(),
            nav_anchors: nav::UserAnchorCache::default(),
            nav: nav::ScrollNavState::default(),
            pin: None,
            stopping: false,
            steering: None,
            cache_hit: None,
            content_seq: 0,
            seen_seq: 0,
            subagents: HashMap::new(),
            viewing_task: None,
            pending_subagent: None,
            goal: None,
            goal_recovery: false,
            pending_goal_resume: false,
            next_subagent_view: None,
            review_pending: false,
            changes_open: HashSet::new(),
            undo: None,
            last_touch: Instant::now(),
        }
    }

    /// 启动时给侧栏用的历史会话占位：不读日志，也不构造对话行。
    pub fn placeholder(
        token: u64,
        meta: SessionMeta,
        settings: &crate::settings::Settings,
    ) -> Self {
        let mut s = Self::from_records(token, meta, Vec::new(), settings);
        s.history_loaded = false;
        s
    }
}

/// 滚动区内容滚到了哪一档：上边缘 / 下边缘的渐隐条按它收放（贴顶时顶上那条收成 0）。
///
/// 只用来决定覆盖层的高度，**不要**并进 `Session::row_key`——那是布局指纹，变了会整表重测；
/// 滚动时内容区本来就在重画，这里零额外成本。侧栏是缓存 view，档位要并进 `sync_sidebar` 的指纹。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ScrollEdge {
    /// 内容不满一屏（滚不动）：两头都到头了，两条都不画
    Fits,
    Top,
    Middle,
    Bottom,
}

/// 顶上那条渐隐的高度（约一行的上边距）
pub const FADE_TOP: Rems = rems(1.);
/// 底下那条渐隐的高度（状态行下边距）
pub const FADE_BOTTOM: Rems = rems(1.5);

impl ScrollEdge {
    /// `top` = 离顶部多远，`remaining` = 离底部还有多远（都按像素）。
    /// 差 1px 以内就算到头（浮点累加的滚动位置不会正好是 0）。
    pub fn of(top: Pixels, remaining: Pixels) -> Self {
        match (top <= px(1.), remaining <= px(1.)) {
            (true, true) => Self::Fits,
            (true, false) => Self::Top,
            (false, true) => Self::Bottom,
            (false, false) => Self::Middle,
        }
    }

    /// 上下两条渐隐的高度。
    pub fn heights(self) -> (Rems, Rems) {
        match self {
            Self::Fits => (Rems::ZERO, Rems::ZERO),
            Self::Top => (Rems::ZERO, FADE_BOTTOM),
            Self::Middle => (FADE_TOP, FADE_BOTTOM),
            Self::Bottom => (FADE_TOP, Rems::ZERO),
        }
    }
}

/// 连续渐隐高度：贴边时对应那条收成 0，离开 `ramp` 距离后到满格（`FADE_TOP` / `FADE_BOTTOM`）。
/// 比 [`ScrollEdge`] 的四档细，滚动时渐隐跟着位置连续长 / 消，不再一眼看出跳档。
pub fn edge_fades(top: Pixels, remaining: Pixels, rem: Pixels) -> (Pixels, Pixels) {
    // 内容不满一屏（两头都到头）：两条都不画
    if top <= px(1.) && remaining <= px(1.) {
        return (px(0.), px(0.));
    }
    let ramp = (rem * 2.5).max(px(1.));
    let up = (top / ramp).clamp(0., 1.);
    let down = (remaining / ramp).clamp(0., 1.);
    (FADE_TOP.to_pixels(rem) * up, FADE_BOTTOM.to_pixels(rem) * down)
}

impl Session {
    /// 上下两条渐隐的高度（连续，见 [`edge_fades`]）。
    pub fn scroll_fades(&self, rem: Pixels) -> (Pixels, Pixels) {
        list_scroll_fades(&self.list, rem)
    }
}

/// 虚拟列表上下两条渐隐的高度（连续，见 [`edge_fades`]）。
pub fn list_scroll_fades(list: &ListState, rem: Pixels) -> (Pixels, Pixels) {
    let offset = list.scroll_px_offset_for_scrollbar().y;
    let max = list.max_offset_for_scrollbar().y.max(px(0.));
    edge_fades(-offset, max + offset, rem)
}

/// 距虚拟列表末尾还有多少像素（按当前已量 + 估算的高度算）。
pub fn list_distance_to_end(list: &ListState) -> Pixels {
    let offset = list.scroll_px_offset_for_scrollbar().y;
    let max = list.max_offset_for_scrollbar().y.max(px(0.));
    (max + offset).max(px(0.))
}

/// 钉住虚拟列表中的某一行（点开/收起卡片时防止视口跳走）。
pub fn pin_list_row(
    pin: &mut Option<RowPin>,
    follow: &mut ScrollFollow,
    list: &ListState,
    row: usize,
) {
    follow.detach_for_pin(list);
    if let Some(bounds) = list.bounds_for_item(row) {
        *pin =
            Some(RowPin { ix: row, screen_top: bounds.top(), until: Instant::now() + PIN_WINDOW });
    }
}

/// 每帧在列表定位之后调用：把被钉住的行拉回原位。
pub fn step_pin_list(
    pin_slot: &mut Option<RowPin>,
    list: &ListState,
    wheel_active: bool,
    now: Instant,
) -> bool {
    let Some(pin) = *pin_slot else { return false };
    if now >= pin.until || list.is_scrollbar_dragging() || wheel_active {
        *pin_slot = None;
        return false;
    }
    let Some(bounds) = list.bounds_for_item(pin.ix) else {
        *pin_slot = None;
        return false;
    };
    let dy = bounds.top() - pin.screen_top;
    if dy.abs() > px(0.5) {
        list.scroll_by(dy);
    }
    true
}

/// 跟随判定的滞回带：距底这么多以内、并且是往下滚回来的，就重新吸附。
const FOLLOW_ATTACH: Pixels = px(80.);
/// 距底超过视口的这个比例（至少 240px）才认为「翻走了」。
const FOLLOW_DETACH_VIEWPORT: f32 = 0.5;
const FOLLOW_DETACH_MIN: Pixels = px(240.);
/// 程序化滚动 / 跳转之后这段时间不改跟随状态（自己造成的位移不算用户操作）。
const FOLLOW_QUIET: Duration = Duration::from_millis(700);
/// 发送 / 应答之后这段强跟随，抵御输入框骤缩、行高补量引起的瞬时抖动。
const FOLLOW_FORCE: Duration = Duration::from_millis(800);

/// 对话列表的跟随状态机（几何 + 方向驱动，见 [`Session::sync_follow`]）。
#[derive(Clone, Copy, Debug, Default)]
pub struct ScrollFollow {
    /// 「回到底部」按钮显不显示：进入脱离带才置位，回到吸附带才清掉，中间带保持
    pub away: bool,
    /// 用户往下滚进了距底 80px 的吸附带、但还没到 1px 处：**不立刻把视口吸到底**，
    /// 等真正有新内容到来（`content_seq > armed_seq`）时再平滑接回跟底。
    armed: bool,
    /// 进入待命态那一刻的内容序号
    armed_seq: u64,
    quiet_until: Option<Instant>,
    force_until: Option<Instant>,
    /// 最近一次用户输入的方向（Some(true) = 向下）；只有向下滚回底部才自动吸附
    last_input_down: Option<bool>,
}

/// 展开 / 收起卡片时钉住标题行：把被点行的屏幕 Y 记住，之后几帧按偏差反向补偿。
/// 跟底态点开一张卡片，内容在下面长高，不钉住的话视口会被拽到末尾、卡片飞出屏幕。
#[derive(Clone, Copy, Debug)]
pub struct RowPin {
    pub ix: usize,
    /// 点下时这一行的窗口坐标顶部
    pub screen_top: Pixels,
    pub until: Instant,
}

/// 弹簧展开 / 收起的时长上限，覆盖整个过渡
const PIN_WINDOW: Duration = Duration::from_millis(300);

impl Session {
    /// 用户点开 / 收起某一行之前调用：停止跟底并记住这一行的屏幕位置。
    pub fn pin_row(&mut self, ix: usize) {
        self.pin_at_row(self.row_of(ix));
    }

    /// 钉住记录 `ix` 的**最后一行**：改动卡片挂在拆块回复的最后一块上，钉第一块会钉到屏幕外。
    pub fn pin_last_row(&mut self, ix: usize) {
        let row = self.row_of(ix) + self.part_count(ix).map_or(0, |count| count - 1);
        self.pin_at_row(row);
    }

    fn pin_at_row(&mut self, row: usize) {
        pin_list_row(&mut self.pin, &mut self.follow, &self.list, row);
    }

    /// 每帧在列表定位之后调用：把被钉住的行拉回原位。
    /// 返回 true 表示这一帧之后还要再排一帧——点击后的第一帧量到的还是展开前的位置，
    /// 必须等 `prepaint` 把新高度排出来，下一帧才补得上（没有弹簧动画时也一样）。
    pub fn step_pin(&mut self, now: Instant) -> bool {
        step_pin_list(&mut self.pin, &self.list, self.wheel.is_some(), now)
    }

    /// 用户自己开始滚动 / 换会话：钉住状态作废。
    pub fn release_pin(&mut self) {
        self.pin = None;
    }
}

/// `sync_follow` 拿到几何量之后要做的动作（纯函数，方便单测）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FollowStep {
    /// 什么都不做（钉在中间带，或已经在待命）
    Hold,
    /// 几何上已经贴底：直接交回跟底，没有视觉跳变
    Attach,
    /// 停在吸附带里等新内容
    Arm,
    /// 待命期间真来了新内容：平滑滑回底部
    GlideToTail,
    /// 翻走了：脱离跟底
    Detach,
}

/// 跟随判定的核心规则（见 [`Session::sync_follow`]）。
fn follow_step(
    remaining: Pixels,
    detach: Pixels,
    tail_known: bool,
    last_input_down: Option<bool>,
    armed: bool,
    new_content: bool,
) -> FollowStep {
    // 已经贴到 1px 以内：直接交回跟底，没有视觉跳变
    if remaining <= px(1.) {
        return FollowStep::Attach;
    }
    if armed {
        // 待在吸附带里等新内容：只有真来了新内容才滑回底部，松手那一刻绝不瞬移。
        // 期间不动视口，也不重新记 `armed_seq`（否则新内容永远算「没变化」）。
        if new_content {
            return FollowStep::GlideToTail;
        }
        return if remaining > detach { FollowStep::Detach } else { FollowStep::Hold };
    }
    if remaining <= FOLLOW_ATTACH && last_input_down == Some(true) && tail_known {
        return FollowStep::Arm;
    }
    if remaining > detach {
        return FollowStep::Detach;
    }
    FollowStep::Hold
}

impl ScrollFollow {
    pub fn note_input(&mut self, down: bool) {
        self.last_input_down = Some(down);
        if !down {
            // 用户自己往上翻了：发消息后的强跟随窗口当场作废，别跟用户抢
            self.force_until = None;
            self.armed = false;
        }
    }

    /// 用户自己开始滚动 / 跳转 / 点开卡片：作废强跟随窗口。
    pub fn drop_force_follow(&mut self) {
        self.force_until = None;
        self.armed = false;
    }

    /// 程序化定位（搜索跳转、显示恢复）之后的一小段安静期，别被自动吸附拉走。
    pub fn quiet(&mut self, duration: Duration) {
        self.quiet_until = Some(Instant::now() + duration);
    }

    pub fn follow_tail(&mut self, list: &ListState) {
        list.set_follow_mode(FollowMode::Tail);
        let now = Instant::now();
        self.away = false;
        self.armed = false;
        self.quiet_until = Some(now + FOLLOW_QUIET);
        self.force_until = Some(now + FOLLOW_FORCE);
    }

    pub fn detach_for_pin(&mut self, list: &ListState) {
        list.pause_following_tail();
        self.force_until = None;
        self.armed = false;
        self.away = self.away || list_distance_to_end(list) > FOLLOW_ATTACH;
    }

    pub fn scrolled_away(&self, list: &ListState) -> bool {
        self.away && !list.is_following_tail()
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// 每帧在列表定位推进之后调用：按距底距离和输入方向决定吸附 / 脱离，中间带保持原状。
    /// 返回 `true` 表示「待命态下刚来了新内容，请外层平滑滑回底部」。
    pub fn sync(
        &mut self,
        list: &ListState,
        now: Instant,
        moving: bool,
        wheel_active: bool,
        content_seq: u64,
    ) -> bool {
        let dragging = list.is_scrollbar_dragging();
        // 用户正拖着滚动条：强跟随作废，跟随判定让位，别把人拽回去
        if dragging {
            self.force_until = None;
            self.armed = false;
        } else if let Some(until) = self.force_until
            && now < until
        {
            if !list.is_following_tail() {
                list.set_follow_mode(FollowMode::Tail);
            }
            self.away = false;
            self.armed = false;
            return false;
        }
        if list.is_following_tail() {
            self.away = false;
            self.armed = false;
            return false;
        }
        let remaining = list_distance_to_end(list);
        let viewport = list.viewport_bounds().size.height;
        let detach = (viewport * FOLLOW_DETACH_VIEWPORT).max(FOLLOW_DETACH_MIN);
        // 先按几何滞回定按钮显隐：不要求静止，也不要求方向
        if remaining <= FOLLOW_ATTACH {
            self.away = false;
        } else if remaining > detach {
            self.away = true;
        }
        let settling = moving || wheel_active || self.quiet_until.is_some_and(|until| now < until);
        if dragging || settling {
            return false;
        }
        let tail_known = list.is_tail_measured();
        let step = follow_step(
            remaining,
            detach,
            tail_known,
            self.last_input_down,
            self.armed,
            content_seq > self.armed_seq,
        );
        match step {
            FollowStep::GlideToTail => {
                self.armed = false;
                self.away = false;
                return true;
            }
            // 真滚到 1px 处 / 待命期间新内容已经贴底：没有视觉跳变，直接交回跟底
            FollowStep::Attach => {
                list.set_follow_mode(FollowMode::Tail);
                self.armed = false;
                self.away = false;
                self.quiet_until = Some(now + FOLLOW_QUIET);
            }
            // 停在 1..=80px 之间：视口原地不动，只进入待命态
            FollowStep::Arm => {
                if !self.armed {
                    self.armed = true;
                    self.armed_seq = content_seq;
                }
                self.away = false;
            }
            FollowStep::Detach => {
                self.armed = false;
                list.pause_following_tail();
            }
            FollowStep::Hold => {}
        }
        false
    }
}

impl Session {
    pub fn note_input(&mut self, down: bool) {
        self.follow.note_input(down);
    }

    /// 用户自己开始滚动 / 跳转 / 点开卡片：作废强跟随窗口。
    pub fn drop_force_follow(&mut self) {
        self.follow.drop_force_follow();
    }

    /// 程序化定位（搜索跳转、显示恢复）之后的一小段安静期，别被自动吸附拉走。
    pub fn quiet_follow(&mut self, duration: Duration) {
        self.follow.quiet(duration);
    }

    /// 每帧在列表定位推进之后调用：按距底距离和输入方向决定吸附 / 脱离，中间带保持原状。
    /// 返回 `true` 表示「待命态下刚来了新内容，请外层平滑滑回底部」。
    ///
    /// 按钮显隐（`away`）和自动吸附是两件事：前者只按几何滞回更新，滚轮还在缓出、正拖
    /// 滚动条时也要立刻变（否则连续翻页要等 200 多毫秒才冒出按钮）；吸附才要求方向向下、
    /// 静止、尾部已实测。
    pub fn sync_follow(&mut self, now: Instant, moving: bool) -> bool {
        self.follow.sync(&self.list, now, moving, self.wheel.is_some(), self.content_seq)
    }
}

/// 某个 `ScrollHandle` 滚到哪一档（首页、侧栏这类普通滚动区用它）。
pub fn scroll_handle_edge(handle: &ScrollHandle) -> ScrollEdge {
    let offset = handle.offset().y;
    let max = handle.max_offset().y.max(px(0.));
    ScrollEdge::of(-offset, max + offset)
}

/// 某个 `ScrollHandle` 的连续渐隐高度（首页这类普通滚动区用它，见 [`edge_fades`]）。
pub fn scroll_handle_fades(handle: &ScrollHandle, rem: Pixels) -> (Pixels, Pixels) {
    let offset = handle.offset().y;
    let max = handle.max_offset().y.max(px(0.));
    edge_fades(-offset, max + offset, rem)
}

impl Session {
    /// 展开 / 收起从 `start` 开始的过程组。活跃的小组（`live_small`）默认展开，
    /// 收起状态另存一份，免得和用户点开的旧组混在一起。
    pub fn toggle_group(&mut self, start: usize) {
        self.layout_rev = self.layout_rev.wrapping_add(1);
        self.animated_group = Some(start);
        let live_small = self.layout.get(start).and_then(|l| l.head).is_some_and(|h| h.live_small);
        if live_small {
            if !self.folded_live_groups.remove(&start) {
                self.folded_live_groups.insert(start);
            }
        } else if !self.open_groups.remove(&start) {
            self.open_groups.insert(start);
        }
    }

    pub fn toggle_changes(&mut self, idx: usize) {
        if !self.changes_open.remove(&idx) {
            self.changes_open.insert(idx);
        }
        self.layout_rev = self.layout_rev.wrapping_add(1);
    }

    /// 最后一条用户消息的下标。
    fn last_user(&self) -> Option<usize> {
        self.transcript.iter().rposition(|i| matches!(i, ChatItem::User { .. }))
    }

    /// 本轮（最后一条用户消息之后）的第一行。
    fn turn_start(&self) -> usize {
        self.transcript.iter().rposition(ChatItem::starts_turn).map_or(0, |i| i + 1)
    }

    /// 这条事件值不值得发系统通知（窗口不在前台时用）：要授权、本轮出错、回复完了。
    /// 返回通知正文；在 `apply_event` 之前调用（看的是事件到达前的状态）。
    /// 用户自己停下的、手动压缩那一轮不算。
    pub fn attention(&self, event: &KernelEvent) -> Option<String> {
        match event {
            KernelEvent::PermissionRequest { title, .. } => Some(format!("等你授权：{title}")),
            KernelEvent::UserQuestion { questions, .. } => {
                let first = questions.first().map(|q| q.question.as_str()).unwrap_or("");
                Some(format!("等你回答：{first}"))
            }
            KernelEvent::PromptFailed { message } => {
                Some(format!("出错了：{}", preview_line(message).unwrap_or_default()))
            }
            KernelEvent::TurnEnded { stop_reason }
                if !matches!(stop_reason.as_str(), "cancelled" | "waiting_for_task")
                    && !self.compact_turn =>
            {
                let reply =
                    self.transcript[self.turn_start()..].iter().rev().find_map(|i| match i {
                        ChatItem::Agent(text) => preview_line(text),
                        _ => None,
                    });
                Some(reply.map_or_else(|| "回复完了".into(), |r| format!("回复完了：{r}")))
            }
            _ => None,
        }
    }

    /// 进行中这一轮的计划（钉在输入框上方，对话里那份只留一行进度）；不忙或本轮没有计划时为 None。
    pub fn pinned_plan(&self) -> Option<usize> {
        // 手动压缩时上一轮的计划已经过去了，不钉
        if !self.busy || self.compact_turn {
            return None;
        }
        let start = self.turn_start();
        self.transcript[start..]
            .iter()
            .rposition(|i| matches!(i, ChatItem::Plan(_)))
            .map(|i| i + start)
    }

    /// 本轮输出已经有多少 token：端点上一次的 `UsageUpdated`（已经算准的部分）
    /// + 之后又流式收到、端点还没数的那部分估算。
    pub fn live_output_tokens(&self) -> u64 {
        self.turn_usage.output + self.turn_streamed.tokens()
    }

    /// 一轮结束：取走本轮用量、算出用时，记到这一轮名下（回复末尾显示），也交给调用方写日志。
    pub fn close_turn(&mut self) -> TurnSummary {
        self.flush_stream();
        let summary = TurnSummary {
            elapsed_ms: self.turn_started.take().map(|t| t.elapsed().as_millis() as u64),
            usage: std::mem::take(&mut self.turn_usage),
        };
        self.turn_streamed.clear();
        self.live_think = None;
        if let Some(start) = self.transcript.iter().rposition(ChatItem::starts_turn) {
            self.turn_summaries.insert(start, summary);
            self.layout_rev = self.layout_rev.wrapping_add(1);
        }
        summary
    }

    /// `ix` 所在这一轮的用时和用量（这一轮结束后才有）。
    pub fn turn_summary(&self, ix: usize) -> Option<&TurnSummary> {
        let user = self.transcript[..ix].iter().rposition(ChatItem::starts_turn)?;
        self.turn_summaries.get(&user)
    }

    /// `ix` 是不是一轮回复的最后一段正文：它后面（跳过备注和纯空白正文）紧跟用户消息，
    /// 或者它就是最后一段且这一轮已经结束。这样的回复下面挂「复制」等操作。
    pub fn is_turn_end(&self, ix: usize) -> bool {
        if !matches!(self.transcript.get(ix), Some(ChatItem::Agent(t)) if !t.trim().is_empty()) {
            return false;
        }
        match self.transcript[ix + 1..].iter().find(|i| {
            !matches!(
                i,
                ChatItem::Note(_)
                    | ChatItem::Failed { .. }
                    | ChatItem::Compaction { .. }
                    | ChatItem::Question { .. }
            ) && !matches!(i, ChatItem::Agent(t) if t.trim().is_empty())
        }) {
            Some(next) => next.starts_turn(),
            None => !self.busy,
        }
    }

    /// 这一轮没有正文回复（被打断，或者只跑了工具）时，把回合末尾挂在这一行上：
    /// 它之后没有别的要画、有内容的行，这一轮也已经结束。
    pub fn is_turn_fallback_tail(&self, ix: usize, view: ViewMode) -> bool {
        let t = &self.transcript;
        let Some(item) = t.get(ix) else { return false };
        // 用户气泡、正文有自己的末尾；当前视图看不见的行（如 `AutoApproved`）不能当锚点
        if item.starts_turn()
            || matches!(item, ChatItem::Agent(_))
            || !item.visible_in(view)
            || !item.has_content()
        {
            return false;
        }
        let start = t[..ix].iter().rposition(ChatItem::starts_turn).map_or(0, |p| p + 1);
        let end =
            t[ix + 1..].iter().position(ChatItem::starts_turn).map_or(t.len(), |p| ix + 1 + p);
        if end == t.len() && self.busy {
            return false;
        }
        if t[start..end]
            .iter()
            .any(|i| matches!(i, ChatItem::Agent(text) if !text.trim().is_empty()))
        {
            return false;
        }
        !t[ix + 1..end].iter().any(|i| i.visible_in(view) && i.has_content())
    }

    /// 最新一轮的末尾：优先带正文的那一行，没有正文就退到这一轮最后一个可见步骤。
    pub fn latest_turn_anchor(&self, view: ViewMode) -> Option<usize> {
        (0..self.transcript.len())
            .rev()
            .find(|&i| self.is_turn_end(i) || self.is_turn_fallback_tail(i, view))
    }

    /// 某个工具行的输出这会儿真的画在屏幕上（展开、行可见）：用来跳过看不见的进度重绘。
    pub fn is_tool_output_visible(&self, id: &str, view: ViewMode) -> bool {
        if let Some(ix) = self
            .transcript
            .iter()
            .position(|i| matches!(i, ChatItem::Tool(c) if c.id.as_deref() == Some(id)))
        {
            if matches!(self.live_preview(view), LivePreview::Tool(live_ix) if live_ix == ix) {
                return true;
            }
            // 刚跑完还在底部驻留：那一屏照样得跟着输出刷新
            if matches!(
                self.live_preview_content(view),
                LivePreviewContent::Tool(live_ix) if live_ix == ix
            ) {
                return true;
            }
            let ChatItem::Tool(card) = &self.transcript[ix] else { return false };
            // 详细视图里工具行总是展开的，不用 `expanded` 也画
            return (card.expanded || view == ViewMode::Verbose)
                && self.transcript[ix].visible_in(view)
                && self.layout.get(ix).is_some_and(|l| l.body);
        }
        // 子任务详情页里的工具行单独记在 `subagents` 里，页开着并且这条展开了才算看得见
        let Some(task) = self.viewing_task.as_deref() else { return false };
        self.subagents.get(task).is_some_and(|run| {
            run.items.iter().any(|i| {
                matches!(
                    i,
                    ChatItem::Tool(c) if c.id.as_deref() == Some(id) && c.expanded
                )
            })
        })
    }

    /// 屏幕上有没有正在转的过程行（运行中的工具 / 压缩），状态条据此避免再画一个转圈。
    /// 思考中的扫光不是转圈（见 `render_thinking`），不算。
    pub fn has_visible_running_spinner(&self) -> bool {
        let subagent =
            self.viewing_task.as_deref().and_then(|task| self.subagents.get(task)).is_some_and(
                |run| {
                    run.items
                        .iter()
                        .any(|i| matches!(i, ChatItem::Tool(c) if c.phase == ToolPhase::Running))
                },
            );
        subagent
            || self.transcript.iter().enumerate().any(|(i, item)| {
                if !self.layout.get(i).is_some_and(|l| l.body) {
                    return false;
                }
                match item {
                    ChatItem::Tool(c) => c.phase == ToolPhase::Running,
                    ChatItem::Compaction { state, .. } => matches!(state, CompactState::Running),
                    _ => false,
                }
            })
    }

    /// 对话里最后一条用户消息是第几条（从 0 数）。
    pub fn latest_turn(&self) -> Option<usize> {
        self.transcript.iter().filter(|i| matches!(i, ChatItem::User { .. })).count().checked_sub(1)
    }

    /// 最新一轮的撤回情况（[`Session::undo`] 记的是更早一轮时不算）。
    pub fn latest_undo(&self) -> Option<TurnUndo> {
        self.undo.filter(|u| Some(u.turn) == self.latest_turn())
    }

    /// `ix` 所在这一轮（上一条用户消息之后、下一条之前）改过的文件。
    pub fn turn_files(&self, ix: usize) -> Vec<TurnFile> {
        let is_user = |i: &ChatItem| matches!(i, ChatItem::User { .. });
        let start = self.transcript[..ix].iter().rposition(is_user).map_or(0, |p| p + 1);
        let end = self.transcript[ix..]
            .iter()
            .position(is_user)
            .map_or(self.transcript.len(), |p| ix + p);
        turn_files(&self.transcript[start..end], start)
    }

    /// 一轮回复里的全部正文（从上一条用户消息到 `ix`），段与段之间空一行；「复制」用。
    pub fn turn_text(&self, ix: usize) -> String {
        let start = self.transcript[..ix]
            .iter()
            .rposition(|i| matches!(i, ChatItem::User { .. }))
            .map_or(0, |p| p + 1);
        self.transcript[start..=ix]
            .iter()
            .filter_map(|i| match i {
                ChatItem::Agent(t) => Some(t.trim()),
                _ => None,
            })
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// 发消息时重新跟到底部（哪怕之前往上翻过）
    pub fn follow_tail(&mut self) {
        self.display_scroll = None;
        self.wheel = None;
        self.nav.disarm();
        self.follow.follow_tail(&self.list);
    }

    /// 往上翻过、离开了底部（列表不再自动跟随）：显示「回到底部」按钮。
    /// 用滞回状态（见 [`ScrollFollow`]），不是逐帧拿几何距离判——否则按钮会一直闪。
    pub fn scrolled_away(&self) -> bool {
        self.follow.scrolled_away(&self.list)
    }

    /// 离开底部之后又来了新内容（「回到底部」按钮上带个点）
    pub fn has_unseen(&self) -> bool {
        self.content_seq > self.seen_seq
    }

    pub fn user_message_count(&self) -> usize {
        if !self.history_loaded && self.display_snapshot.is_some() {
            self.cached_user_count
        } else {
            self.transcript.iter().filter(|item| matches!(item, ChatItem::User { .. })).count()
        }
    }

    pub fn has_user_message(&self) -> bool {
        (!self.history_loaded && self.meta.is_some())
            || self.transcript.iter().any(|i| matches!(i, ChatItem::User { .. }))
    }

    /// 最近一轮（最后一条用户消息之后）的正文：拼接所有非空 `Agent` 段；
    /// 还没合批并进正文的流式缓冲接在末尾，读取方不会拿到半截旧快照。
    pub fn latest_turn_reply(&self) -> Option<String> {
        let start = self
            .transcript
            .iter()
            .rposition(|i| matches!(i, ChatItem::User { .. }))
            .map_or(0, |i| i + 1);
        let mut text = String::new();
        let mut last_agent = false;
        for item in &self.transcript[start..] {
            match item {
                ChatItem::Agent(body) if !body.trim().is_empty() => {
                    if !text.is_empty() {
                        text.push_str("\n\n");
                    }
                    text.push_str(body);
                    last_agent = true;
                }
                _ => last_agent = false,
            }
        }
        if !self.stream_pending.is_empty() && !self.stream_pending_thought {
            // 流式缓冲本来就是最后一段正文的续写，直接接上，不插段间距。
            if !text.is_empty() && !last_agent {
                text.push_str("\n\n");
            }
            text.push_str(&self.stream_pending);
        }
        (!text.trim().is_empty()).then_some(text)
    }

    /// 最近一轮的错误：这一轮最后一条 `Failed` 的原因，没有就回退到读取历史时的错误。
    pub fn latest_turn_error(&self) -> Option<String> {
        let start = self
            .transcript
            .iter()
            .rposition(|i| matches!(i, ChatItem::User { .. }))
            .map_or(0, |i| i + 1);
        self.transcript[start..]
            .iter()
            .rev()
            .find_map(|item| match item {
                ChatItem::Failed { message, .. } => Some(message.to_string()),
                _ => None,
            })
            .or_else(|| self.history_error.clone())
    }

    /// 离开时可以直接回收的空会话：没落盘、没有用户消息，也没挂着任何进行中的状态。
    /// 改过名、建过 worktree、有排队消息 / 待应答的都留着。
    /// 草稿、分屏、当前活跃这三样不在 `Session` 手里，由
    /// `ChatApp::reclaim_blank_sessions` 补齐。
    pub fn is_reclaimable_blank(&self) -> bool {
        !self.ephemeral
            && self.meta.is_none()
            && !self.has_user_message()
            && !self.busy
            && !self.stopping
            && !self.resuming
            && !self.renamed
            && self.worktree.is_none()
            && self.worktree_busy.is_none()
            && self.queued.is_empty()
            && self.autoprompt.is_none()
            && !self.compact_queued
            && !self.kernel_rewinding
            && !self.waiting_permission()
            && !self.waiting_question()
            // 托管子会话不归用户回收（存储不可用时它也没有 meta，别被当成空会话删掉）
            && !self.is_agent_managed()
    }

    /// 项目和分支只在还没开始对话时提供切换；worktree 建立期间保留进度。
    pub fn show_context_bar(&self) -> bool {
        !self.is_chat() && (!self.has_user_message() || self.worktree_busy.is_some())
    }

    /// 能否在空闲回收时断开外部 agent；任何待发送、待应答或进行中的状态都排除。
    pub fn idle_detachable(&self) -> bool {
        self.history_loaded
            && self.has_user_message()
            && self.acp_id.is_some()
            && !self.busy
            && !self.stopping
            && !self.resuming
            && (!self.requested || self.ready)
            && self.autoprompt.is_none()
            && self.queued.is_empty()
            && self.worktree_busy.is_none()
            && !self.waiting_permission()
            && !self.waiting_question()
    }

    /// 能否把自研内核的完整历史休眠；连接和会话 ID 保留，显示缓存可另行暂存。
    pub fn idle_hibernatable(&self) -> bool {
        self.idle_detachable()
            && !self.history_loading
            && self.history_error.is_none()
            && !self.compact_queued
            && !self.kernel_rewinding
            && !self.transcript.iter().any(|item| {
                matches!(item, ChatItem::Tool(card) if card.task && card.phase == ToolPhase::Running)
            })
    }

    /// 能否把显示数据（正文、布局表、子任务过程）换成磁盘占位：冷会话化。
    /// 忙、有排队的消息 / 压缩、等应答、正在建 worktree、正在读日志、上次读取失败
    /// （重读同一份多半还失败，先留着错误行）、还连着内核的会话都排除；
    /// 连接中的自研会话走 `display_evictable`，不能用这条整对象替换的路径。
    /// 没落盘的（`meta` 不在）也不动——换占位会把活会话标成「历史会话」。
    /// 换成占位后一切走 `ensure_history_loaded` 的重读路径，和启动占位完全一样。
    pub fn evictable(&self) -> bool {
        self.history_loaded
            && !self.history_loading
            && self.meta.is_some()
            && !self.busy
            && !self.stopping
            && !self.resuming
            && self.autoprompt.is_none()
            && self.queued.is_empty()
            && !self.compact_queued
            && !self.kernel_rewinding
            && self.worktree_busy.is_none()
            && self.history_error.is_none()
            && self.acp_id.is_none()
            && !self.waiting_permission()
            && !self.waiting_question()
            // 托管子会话可能还在跑（界面不显示忙）：冷回收会把它读成历史会话
            && !self.is_agent_managed()
    }

    /// 显示数据换回占位会话（元信息、模式、滚动、展开状态保留；正文释放）。
    /// 令牌不变，侧栏和 `last_active` 的引用不受影响。
    pub fn evict_to_placeholder(&mut self, settings: &crate::settings::Settings) {
        let Some(meta) = self.meta.clone() else { return };
        let reveal = self.pending_reveal_turn.take();
        // 显示状态不跟着正文释放：下一次读到日志后仍回到原来的位置和展开状态
        let scroll = Some((self.list.logical_scroll_top(), self.list.is_following_tail()));
        let follow = self.follow;
        let open_groups = std::mem::take(&mut self.open_groups);
        let folded_live_groups = std::mem::take(&mut self.folded_live_groups);
        let changes_open = std::mem::take(&mut self.changes_open);
        let plan_folded = self.plan_folded;
        let parent_token = self.parent_token;
        let mut cold = Self::placeholder(self.token, meta, settings);
        cold.parent_token = parent_token;
        cold.pending_reveal_turn = reveal;
        cold.display_scroll = scroll;
        cold.follow = follow;
        cold.open_groups = open_groups;
        cold.folded_live_groups = folded_live_groups;
        cold.changes_open = changes_open;
        cold.plan_folded = plan_folded;
        // 正在看的子任务详情页是内存态：重开时回到对话本身
        cold.viewing_task = None;
        *self = cold;
    }

    pub fn retained_breakdown(&self) -> DisplayBytes {
        let mut out = DisplayBytes::default();
        for item in self.transcript.iter().chain(self.subagents.values().flat_map(|run| &run.items))
        {
            out.add(item.heap_breakdown());
        }
        out.other += self.layout.len() * std::mem::size_of::<RowLayout>()
            + self.measured.len() * std::mem::size_of::<u64>()
            // 拆块后的文本是复制出来的（渲染要整块 &str），大回复会多占一份
            + self.agent_parts.values().map(|c| c.iter().map(|s| s.len()).sum::<usize>()).sum::<usize>()
            + self
                .subagents
                .values()
                .map(|run| run.prompt.len() + run.agent.len() + 64)
                .sum::<usize>();
        out
    }

    /// 这一页显示数据保留的堆字节（估算，见 [`ChatItem::heap_bytes`]）。
    pub fn retained_bytes(&self) -> usize {
        self.retained_breakdown().total()
    }

    /// 侧栏分组按哪个目录算：worktree 会话归到**主仓库**那一组（`cwd` 是数据目录里的 worktree，
    /// 不该单独占一组），其余就是工作目录。聊天会话没有工作目录（`cwd` 是占位目录），不按它分组。
    pub fn group_dir(&self) -> &std::path::Path {
        self.worktree.as_ref().map_or(self.cwd.as_path(), |w| w.repo.as_path())
    }

    /// 是不是聊天会话（没有工作目录：没有目录 chip、权限模式、`@` 文件补全那套）。
    pub fn is_chat(&self) -> bool {
        self.kind == SessionKind::Chat
    }

    /// 托管子会话（`task` 工具开的）：用户只能看，不能发消息、停止、改名、归档、删除。
    pub fn is_agent_managed(&self) -> bool {
        self.origin.as_ref().is_some_and(|origin| origin.managed)
    }

    /// 托管子会话的父 ID，重启后用它恢复侧栏归属。
    pub(crate) fn managed_parent_id(&self) -> Option<&str> {
        let origin = self.origin.as_ref()?;
        origin.managed.then_some(origin.parent_id.as_str())
    }

    pub fn mode_id(&self) -> Option<&str> {
        if self.is_chat() {
            return None;
        }
        self.modes.get(self.permission_mode).map(|m| m.id.as_str())
    }

    pub fn sync_builtin_modes(&mut self, auto_available: bool) {
        if self.kernel != KernelChoice::Builtin || self.is_chat() {
            return;
        }
        let selected = self.mode_id().map(str::to_string);
        self.replace_modes(
            claudesktop_builtin::permission_modes(auto_available),
            selected.as_deref(),
        );
    }

    /// ACP 上报的、能当分段器用的思考强度配置项（Boolean 开关没有选项，不算）。
    pub fn acp_thought_option(&self) -> Option<&ConfigOptionView> {
        self.config_options.iter().find(|option| claudesktop_core::is_selectable_thought(option))
    }

    fn replace_modes(&mut self, modes: Vec<ModeView>, current: Option<&str>) {
        self.modes = modes
            .into_iter()
            .map(|m| ModeEntry {
                icon: mode_icon(&m.id),
                desc: m.description.unwrap_or_default().into(),
                name: m.name.into(),
                id: m.id,
            })
            .collect();
        self.permission_mode =
            current.and_then(|id| self.modes.iter().position(|m| m.id == id)).unwrap_or(0);
    }

    fn remember_mode(&mut self) {
        let mode = self.mode_id().map(str::to_string);
        if let Some(meta) = &mut self.meta {
            meta.mode = mode;
        }
    }

    /// 新会话默认的权限模式（设置里开着「自动」时是「自动」）：先把这一项补进模式表并选中
    /// （chip、下拉立刻显示它），内核会话建立（Started）后再交给内核；
    /// 内核没提供这个模式就退回它报的那个。
    pub fn default_to(&mut self, mode: &str) {
        let i = match self.modes.iter().position(|m| m.id == mode) {
            Some(i) => i,
            None => {
                self.modes.push(auto_mode_entry());
                self.modes.len() - 1
            }
        };
        self.permission_mode = i;
        self.pending_mode = Some(mode.to_string());
    }

    /// 用户选了模式（下标）：立即生效，与「新对话的默认模式」无关了
    pub fn choose_mode_index(&mut self, i: usize) {
        if i >= self.modes.len() {
            return;
        }
        self.permission_mode = i;
        self.pending_mode = None;
        self.remember_mode();
    }

    /// 有还没应答的权限请求
    pub fn waiting_permission(&self) -> bool {
        self.pending_permission().is_some()
    }

    /// 最早一条还没应答的权限请求（Alt+数字键应答的就是它）
    pub fn pending_permission(&self) -> Option<usize> {
        self.transcript
            .iter()
            .position(|i| matches!(i, ChatItem::Permission { resolved: None, .. }))
    }

    /// 在等用户处理：授权或回答问题（侧栏红点、通知都看这个）
    pub fn waiting_user(&self) -> bool {
        self.waiting_permission() || self.waiting_question() || self.auth.is_some()
    }

    /// 有还没回答的提问
    pub fn waiting_question(&self) -> bool {
        self.pending_question().is_some()
    }

    /// 最早一条还没回答的提问（数字键 / 回车应答的就是它）
    pub fn pending_question(&self) -> Option<usize> {
        self.transcript.iter().position(|i| matches!(i, ChatItem::Question { answer: None, .. }))
    }

    /// 第 `idx` 条是刚发出去、这一轮还在跑的用户消息：返回发出的时刻（入场动画用）。
    pub fn fresh_user(&self, idx: usize) -> Option<Instant> {
        (self.busy && self.last_user() == Some(idx)).then_some(self.turn_started).flatten()
    }

    pub(crate) fn note_pending_steer(&mut self, text: impl Into<SharedString>) {
        self.pending_steers
            .push_back(PendingSteer { text: text.into(), queued_at: Instant::now() });
        self.content_seq += 1;
    }

    /// 一轮开始：置忙并开始计时。
    pub fn begin_turn(&mut self) {
        self.flush_stream();
        self.pending_steers.clear();
        self.busy = true;
        self.compact_turn = false;
        self.retry = None;
        self.turn_streamed.clear();
        self.turn_started = Some(Instant::now());
        // 上一轮留下的组折叠状态（按行下标）对新一轮没有意义
        self.folded_live_groups.clear();
        self.animated_group = None;
        self.live_think = None;
        self.live_linger = None;
        self.live_parallel_batch.clear();
    }

    /// 本轮此刻的活动：等授权 > 等自动重试 > 正在输出正文（且没有工具在跑）> 其余都算「工作中」。
    /// 只看本轮（最后一条用户消息之后）。
    pub fn activity(&self) -> Activity {
        if self.waiting_permission() {
            return Activity::WaitingPermission;
        }
        if self.waiting_question() {
            return Activity::WaitingQuestion;
        }
        if self.retry.is_some() {
            return Activity::Retrying;
        }
        let turn = &self.transcript[self.turn_start()..];
        if turn
            .iter()
            .any(|i| matches!(i, ChatItem::Compaction { state: CompactState::Running, .. }))
        {
            return Activity::Compacting;
        }
        let running =
            turn.iter().any(|i| matches!(i, ChatItem::Tool(c) if c.phase == ToolPhase::Running));
        match turn.last() {
            Some(ChatItem::Agent(text)) if !running && !text.trim().is_empty() => {
                Activity::Replying
            }
            _ => Activity::Working,
        }
    }

    pub fn note(&mut self, text: impl Into<SharedString>) {
        self.transcript.push(ChatItem::Note(text.into()));
    }

    /// 记一次「用过」（切到、来事件、收尾一轮）：LRU 回收把最久没碰的先冷掉。
    pub fn touch(&mut self) {
        self.last_touch = Instant::now();
    }

    /// 最近一次用过（或来过事件）的时刻。
    pub fn last_touched(&self) -> Instant {
        self.last_touch
    }

    /// 本轮失败：对话流里放一张带「重试」的卡片（超出上下文的另给「新开会话」）。
    pub fn fail(&mut self, message: impl Into<String>) {
        let message = message.into();
        let kind = FailureKind::of(&message);
        self.transcript.push(ChatItem::Failed { message: message.into(), kind });
    }

    /// 最近一条进行中的压缩行收尾（完成 / 失败）；没有进行中的就什么都不做。
    pub fn settle_compaction(&mut self, result: CompactState) {
        if let Some(ChatItem::Compaction { state, .. }) = self
            .transcript
            .iter_mut()
            .rev()
            .find(|i| matches!(i, ChatItem::Compaction { state: CompactState::Running, .. }))
        {
            *state = result;
        }
    }

    fn apply_acp_compaction(&mut self, compaction: CompactionView) {
        let state = match compaction.status.as_str() {
            "completed" => CompactState::Done(compaction.summary.unwrap_or_default().into()),
            "failed" | "cancelled" => CompactState::Failed(
                compaction.error.or(compaction.summary).unwrap_or(compaction.status.clone()).into(),
            ),
            _ => CompactState::Running,
        };
        if let Some(ChatItem::Compaction { state: current, .. }) =
            self.transcript.iter_mut().find(|item| {
                matches!(item, ChatItem::Compaction { id: Some(id), .. } if *id == compaction.id)
            })
        {
            *current = state;
            return;
        }
        self.transcript.push(ChatItem::Compaction { id: Some(compaction.id), state, open: false });
    }

    /// 第 `ix` 行（失败卡片）所在这一轮在失败前有没有进展（说了话，或者有工具做完了）。
    /// 有的话「重试」会把做过的事再做一遍，失败卡片改给「继续」。
    pub fn turn_progressed(&self, ix: usize) -> bool {
        let start = self.turn_prompt(ix).map_or(0, |u| u + 1);
        self.transcript[start..ix.min(self.transcript.len())].iter().any(|i| match i {
            ChatItem::Agent(text) => !text.trim().is_empty(),
            ChatItem::Tool(card) => card.phase == ToolPhase::Done,
            _ => false,
        })
    }

    /// 第 `ix` 行（失败卡片）是不是最近一轮的：后面没有用户消息了。更早的失败卡片后面
    /// 已经接着聊过，不再给按钮（「重试」会把那一轮的提问在末尾再发一遍，容易误点）。
    /// 卡片上的按钮组受它影响，所以 `row_key` 也读它。
    pub fn failure_is_latest(&self, ix: usize) -> bool {
        matches!(self.transcript.get(ix), Some(ChatItem::Failed { .. }))
            && !self.transcript[ix..].iter().any(|i| matches!(i, ChatItem::User { .. }))
    }

    /// 第 `ix` 行（失败卡片）要不要给「继续」：得是最近一轮而且失败前有进展。
    pub fn failure_resume(&self, ix: usize) -> bool {
        self.failure_is_latest(ix) && self.turn_progressed(ix)
    }

    /// 第 `ix` 行（失败卡片）所在这一轮的用户消息：往前找最近的一条。
    pub fn turn_prompt(&self, ix: usize) -> Option<usize> {
        self.transcript[..ix.min(self.transcript.len())]
            .iter()
            .rposition(|i| matches!(i, ChatItem::User { .. }))
    }

    /// 整段对话导出为 Markdown（「分享」按钮用）。
    pub fn to_markdown(&self, acp: &crate::settings::AcpSettings) -> String {
        let mut out = format!(
            "# {}\n\n> 内核：{} · 模型：{}\n\n",
            self.title,
            self.kernel.label(acp),
            self.model_label
        );
        for item in self.transcript.iter() {
            match item {
                ChatItem::User { text, images, .. } => {
                    out += &format!("## 我\n\n{text}\n\n");
                    if !images.is_empty() {
                        out += &format!("（{} 张图片附件）\n\n", images.len());
                    }
                }
                ChatItem::Agent(text) => out += &format!("## Claude\n\n{text}\n\n"),
                ChatItem::Thinking { text, .. } => {
                    out += &format!(
                        "<details><summary>思考过程</summary>\n\n{text}\n\n</details>\n\n"
                    );
                }
                ChatItem::Info { text, .. } => {
                    out += &format!(
                        "<details><summary>启动信息</summary>\n\n```{text}```\n\n</details>\n\n"
                    );
                }
                ChatItem::Tool(card) => {
                    out += &format!("> **{}** `{}` → {}", card.name, card.arg, card.result);
                    if let Some(grant) = &card.grant {
                        out += &format!("（{}）", grant.label);
                    }
                    out += "\n\n";
                }
                ChatItem::AutoApproved { title, chosen } => {
                    out += &format!("> 已自动批准 `{title}`（{chosen}）\n\n");
                }
                ChatItem::Permission { merged: true, .. } => {}
                ChatItem::Permission { title, resolved, .. } => {
                    let state = resolved.as_deref().unwrap_or("待处理");
                    out += &format!("> 权限请求 `{title}`（{state}）\n\n");
                }
                ChatItem::Question { questions, answer, .. } => {
                    out += "> **提问**\n";
                    for (n, q) in questions.iter().enumerate() {
                        let picked = match answer {
                            Some(claudesktop_core::QuestionAnswer::Answers { answers }) => {
                                match answers.get(n) {
                                    Some(response) => {
                                        let mut parts: Vec<String> = response
                                            .selected
                                            .iter()
                                            .filter_map(|i| q.options.get(*i))
                                            .map(|o| o.label.clone())
                                            .collect();
                                        if let Some(custom) = response
                                            .custom
                                            .as_deref()
                                            .map(str::trim)
                                            .filter(|text| !text.is_empty())
                                        {
                                            parts.push(format!("自己说：{custom}"));
                                        }
                                        if parts.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" → {}", parts.join("、"))
                                        }
                                    }
                                    None => String::new(),
                                }
                            }
                            Some(claudesktop_core::QuestionAnswer::Choices { choices }) => choices
                                .get(n)
                                .and_then(|i| q.options.get(*i))
                                .map(|o| format!(" → {}", o.label))
                                .unwrap_or_default(),
                            Some(a) => format!("（{}）", a.label()),
                            None => "（待回答）".to_string(),
                        };
                        out += &format!("> - {}{}\n", q.question, picked);
                    }
                    out += "\n";
                }
                ChatItem::Plan(rows) => {
                    out += "**计划**\n\n";
                    for row in rows.iter() {
                        out += &match row.status {
                            PlanStatus::Done => format!("- [x] {}\n", row.text),
                            PlanStatus::InProgress => format!("- [ ] {}（进行中）\n", row.text),
                            PlanStatus::Pending => format!("- [ ] {}\n", row.text),
                        };
                    }
                    out += "\n";
                }
                ChatItem::Note(text) => out += &format!("*{text}*\n\n"),
                ChatItem::BackgroundResume(receipt) if receipt.goal_resumed => {
                    out += "*已继续目标*\n\n";
                }
                ChatItem::BackgroundResume(receipt) if receipt.subagent_count.is_some() => {
                    out += &format!("*{} · 自动续办*\n\n", receipt.label());
                }
                ChatItem::BackgroundResume(receipt) => {
                    let code = match receipt.exit_code {
                        Some(code) => format!("退出码 {code}"),
                        None => "已中断".into(),
                    };
                    let tag = if receipt.resumed { "自动续办" } else { "已结束" };
                    out += &format!(
                        "*后台任务 `{}` {code} · {}{tag}*\n\n",
                        receipt.label(),
                        receipt.elapsed()
                    )
                }
                ChatItem::Failed { message, .. } => out += &format!("*本轮失败：{message}*\n\n"),
                ChatItem::Compaction { state, .. } => {
                    out += &match state {
                        CompactState::Done(summary) => format!(
                            "*上下文已压缩*\n\n<details><summary>摘要</summary>\n\n{summary}\n\n</details>\n\n"
                        ),
                        CompactState::Failed(message) => format!("*压缩上下文失败：{message}*\n\n"),
                        CompactState::Running => "*正在压缩上下文…*\n\n".into(),
                    }
                }
            }
        }
        out
    }

    /// 把一个流式 chunk 攒进缓冲；距离上次并进够 `STREAM_FLUSH` 了就并进正文。
    /// 重放不缓冲：那是一次性补完，只画一次。
    fn buffer_chunk(&mut self, text: String, thought: bool) {
        if !self.stream_pending.is_empty() && self.stream_pending_thought != thought {
            self.flush_stream();
        }
        let gpt_heading_mark = thought && self.uses_gpt_thinking_status() && text.contains('*');
        self.stream_pending_thought = thought;
        self.stream_pending.push_str(&text);
        if self.replaying
            || gpt_heading_mark
            || self.stream_flushed_at.elapsed() >= self.stream_flush_interval()
        {
            self.flush_stream();
        }
    }

    /// 当前该用的合批间隔：随正在写的那条消息的长度在
    /// `STREAM_FLUSH..STREAM_FLUSH_MAX` 之间线性爬坡。
    fn stream_flush_interval(&self) -> std::time::Duration {
        let len = match self.transcript.last() {
            Some(ChatItem::Agent(t)) | Some(ChatItem::Info { text: t, .. }) => t.len(),
            Some(ChatItem::Thinking { text, .. }) => text.len(),
            _ => 0,
        } + self.stream_pending.len();
        let ramp = (STREAM_FLUSH_LONG - STREAM_FLUSH_RAMP) as u64;
        let extra = len.saturating_sub(STREAM_FLUSH_RAMP).min(ramp as usize) as u64;
        STREAM_FLUSH + (STREAM_FLUSH_MAX - STREAM_FLUSH).mul_f64(extra as f64 / ramp as f64)
    }

    /// 把缓冲的流式文本并进正文（思考或回复行）。任何实质事件、回退、停止、轮末到来前
    /// 都必须先并进，让对话状态始终一致；调用方在并进后需要重画（[`Session::take_stream_dirty`]）。
    pub fn flush_stream(&mut self) {
        if self.stream_pending.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.stream_pending);
        if self.stream_pending_thought {
            match self.transcript.last_mut() {
                Some(ChatItem::Thinking { text: buf, streaming: true, .. }) => buf.push_str(&text),
                // 默认收起：流式时只扫光「思考中…」，不先展开再收回（那样每段思考都会跳一下）
                _ => {
                    let started = (!self.replaying).then(Instant::now);
                    self.transcript.push(ChatItem::thinking(text, started));
                }
            }
        } else {
            // 首条提示之前到达的文本是 agent 的启动信息，折叠显示
            let before_first_prompt = !self.has_user_message();
            match self.transcript.last_mut() {
                Some(ChatItem::Info { text: buf, .. }) if before_first_prompt => {
                    buf.push_str(&text)
                }
                Some(ChatItem::Agent(buf)) => buf.push_str(&text),
                _ if text.trim().is_empty() => {
                    // 模型在工具调用之间常吐出纯换行/空白：不单独起一条空白正文，
                    // 免得拆断连续过程组并在界面留下空白行
                    self.stream_flushed_at = Instant::now();
                    return;
                }
                _ if before_first_prompt => {
                    self.transcript.push(ChatItem::Info { text, open: false })
                }
                _ => self.transcript.push(ChatItem::Agent(text)),
            }
        }
        self.stream_dirty = true;
        self.stream_flushed_at = Instant::now();
    }

    /// 上次取走进标志之后，流式缓冲是否又并进过正文。`false` 表示 chunk 只是进了缓冲，
    /// 对话内容没变，调用方不用重画。
    pub fn take_stream_dirty(&mut self) -> bool {
        std::mem::take(&mut self.stream_dirty)
    }

    /// 正在流式的思考块收尾，记下想了多久（计时的才有）。
    /// 展开与否保持原样（默认就是收起的，用户点开过的不替他收）。
    pub fn finish_thinking(&mut self) {
        // 收尾前先把最后一块记进驻留：底部再停 1.5 秒，不要一结束就消失
        let linger = self.thinking_linger_snapshot();
        self.live_think = None;
        if let Some(snapshot) = linger {
            self.live_linger = Some(layout::LiveLinger {
                snapshot,
                until: std::time::Instant::now() + layout::LIVE_PREVIEW_LINGER,
            });
        }
        if let Some(ChatItem::Thinking { streaming, started, elapsed_ms, .. }) =
            self.transcript.last_mut()
        {
            *streaming = false;
            if let Some(t) = started.take() {
                let ms = t.elapsed().as_millis() as u64;
                *elapsed_ms = Some(ms);
                self.thought_done = Some(ms);
            }
        }
    }

    /// 取走刚收尾的那段思考的用时（调用方写进日志，重放时还原「已思考 N 秒」）。
    pub fn take_thought_done(&mut self) -> Option<u64> {
        self.thought_done.take()
    }

    /// 应答某条权限请求：`Some((选项 ID, 展示名))` 选择，`None` 取消。
    /// 选的是「允许一次」而且卡片上取消勾选了一部分块时，把剩下的块作为按块同意交给内核。
    pub fn resolve_permission(
        &mut self,
        idx: usize,
        choice: Option<(String, String)>,
        kernel: Option<&Arc<dyn Kernel>>,
    ) {
        let Some(kernel) = kernel else {
            return;
        };
        let Some(ChatItem::Permission { id, resolved, keep, .. }) = self.transcript.get_mut(idx)
        else {
            return;
        };
        if resolved.is_some() {
            return;
        }
        let id = *id;
        let label: SharedString = match &choice {
            Some((_, name)) => name.clone().into(),
            None => "已取消".into(),
        };
        // 只有「允许一次」才按块写：选「总是允许」是存规则，之后整个动作都放行
        let allow_once = choice.as_ref().is_some_and(|(id, _)| id == "allow_once");
        let (grant, label) = match (allow_once, keep.take()) {
            (true, Some(hunks)) => {
                let text: SharedString = format!("{label}（只写 {} 块）", hunks.len()).into();
                (Some(claudesktop_core::PartialGrant { hunks }), text)
            }
            _ => (None, label),
        };
        *resolved = Some(match kernel.resolve_permission_with(id, choice.map(|(i, _)| i), grant) {
            Ok(()) => label,
            Err(err) => format!("应答失败：{err}").into(),
        });
        self.merge_permission(idx);
    }

    /// 回答一次提问：把答案交给内核，卡片收成一行。
    /// 内核那边已经不在了（重放出来的、或这一轮刚被停掉）时按取消收尾并说明一句。
    pub fn resolve_question(
        &mut self,
        idx: usize,
        answer: claudesktop_core::QuestionAnswer,
        kernel: Option<&Arc<dyn Kernel>>,
    ) {
        let Some(ChatItem::Question { id, answer: slot, .. }) = self.transcript.get_mut(idx) else {
            return;
        };
        if slot.is_some() {
            return;
        }
        let id = *id;
        let Some(kernel) = kernel else {
            return;
        };
        let (answer, err) = match kernel.resolve_question(id, answer.clone()) {
            Ok(()) => (answer, None),
            Err(err) => (claudesktop_core::QuestionAnswer::Cancelled, Some(err)),
        };
        if let Some(ChatItem::Question { answer: slot, .. }) = self.transcript.get_mut(idx) {
            *slot = Some(answer);
        }
        if let Some(err) = err {
            self.note(format!("这个提问已经不在内核那边了：{err}"));
        }
    }

    /// 点选提问里第 `q` 题的第 `option` 个选项（还没提交时才动）。
    /// 单选点完就前进到下一道没答的题并取消「自己说」；多选只切换勾选，停在本题。
    pub fn pick_question(&mut self, idx: usize, q: usize, option: usize) {
        let Some(ChatItem::Question {
            questions,
            picks,
            multi_picks,
            answered,
            custom_selected,
            answer: None,
            ..
        }) = self.transcript.get_mut(idx)
        else {
            return;
        };
        let Some(question) = questions.get(q) else {
            return;
        };
        if option >= question.options.len() {
            return;
        }
        if question.multi_select {
            if let Some(selected) = multi_picks.get_mut(q) {
                if let Some(existing) = selected.iter().position(|value| *value == option) {
                    selected.remove(existing);
                } else {
                    selected.push(option);
                }
            }
            // ACP 多选：勾完还要点一次确认才算填好
            if question.id.is_some()
                && let Some(done) = answered.get_mut(q)
            {
                *done = false;
            }
            return;
        }
        if let Some(slot) = picks.get_mut(q) {
            *slot = Some(option);
        }
        if let Some(flag) = custom_selected.get_mut(q) {
            *flag = false;
        }
        if let Some(done) = answered.get_mut(q) {
            *done = true;
        }
        self.advance_question_cursor(idx, q);
    }

    /// 把面板移到从 `from` 起下一道还空着的题（都答完就停在原地）。
    fn advance_question_cursor(&mut self, idx: usize, from: usize) {
        let next = self.transcript.get(idx).map_or(from, |item| item.next_open_question(from));
        if let Some(ChatItem::Question { cursor, .. }) = self.transcript.get_mut(idx) {
            *cursor = next;
        }
    }

    /// 点「自己说」那一行：单选与预设项互斥，多选可以和勾上的项共存。
    pub fn toggle_custom_question(&mut self, idx: usize, q: usize) {
        let Some(ChatItem::Question { questions, picks, custom_selected, answer: None, .. }) =
            self.transcript.get_mut(idx)
        else {
            return;
        };
        let Some(question) = questions.get(q) else {
            return;
        };
        let multi = question.multi_select;
        let Some(flag) = custom_selected.get_mut(q) else {
            return;
        };
        *flag = !*flag;
        if !multi
            && *flag
            && let Some(slot) = picks.get_mut(q)
        {
            *slot = None;
        }
    }

    /// 写入第 `q` 题「自己说」的文本；有内容就等于选中了那一行（单选同时清掉预设项）。
    pub fn set_custom_question_text(&mut self, idx: usize, q: usize, text: String) {
        let Some(ChatItem::Question {
            questions,
            picks,
            custom_answers,
            custom_selected,
            answer: None,
            ..
        }) = self.transcript.get_mut(idx)
        else {
            return;
        };
        let Some(question) = questions.get(q) else {
            return;
        };
        if let Some(slot) = custom_answers.get_mut(q) {
            *slot = text;
        }
        let filled = custom_answers.get(q).is_some_and(|text| !text.trim().is_empty());
        // 打了字就算选中这一行（单选同时让出预设项）；删空不反过来取消勾选，
        // 否则整行高亮和底栏会跟着消失、卡片跳一下。空文本本来也不算答好。
        if filled && let Some(flag) = custom_selected.get_mut(q) {
            *flag = true;
        }
        if filled
            && !question.multi_select
            && let Some(slot) = picks.get_mut(q)
        {
            *slot = None;
        }
    }

    /// 直接切到第 `q` 题（点顶部的题签），已选的内容一个都不清。
    pub fn set_question_cursor(&mut self, idx: usize, q: usize) {
        let Some(ChatItem::Question { questions, cursor, answer: None, .. }) =
            self.transcript.get_mut(idx)
        else {
            return;
        };
        if q < questions.len() {
            *cursor = q;
        }
    }

    /// 数字键选选项：选第一道还没选的题，都选过了就改最后一题。
    pub fn pick_question_key(&mut self, idx: usize, option: usize) {
        let Some(q) = self.question_cursor(idx) else {
            return;
        };
        self.pick_question(idx, q, option);
    }

    /// 多选保留当前面板，点「提交 / 继续」后才进入下一项。
    pub fn confirm_question(&mut self, idx: usize) -> bool {
        let Some(q) = self.question_cursor(idx) else {
            return false;
        };
        let Some(ChatItem::Question { questions, multi_picks, answered, answer: None, .. }) =
            self.transcript.get_mut(idx)
        else {
            return false;
        };
        let Some(question) = questions.get(q).filter(|question| question.multi_select) else {
            return false;
        };
        if question.required && multi_picks.get(q).is_none_or(|selected| selected.is_empty()) {
            return false;
        }
        let Some(done) = answered.get_mut(q) else {
            return false;
        };
        *done = true;
        self.advance_question_cursor(idx, q);
        true
    }

    pub fn answer_text_question(&mut self, idx: usize, q: usize, text: String) {
        let Some(ChatItem::Question { questions, text_answers, answered, answer: None, .. }) =
            self.transcript.get_mut(idx)
        else {
            return;
        };
        if !questions.get(q).is_some_and(|question| {
            matches!(
                question.kind,
                claudesktop_core::QuestionKind::Text
                    | claudesktop_core::QuestionKind::Number
                    | claudesktop_core::QuestionKind::Integer
            )
        }) {
            return;
        }
        if let Some(value) = text_answers.get_mut(q) {
            *value = Some(text);
        }
        if let Some(done) = answered.get_mut(q) {
            *done = true;
        }
        self.advance_question_cursor(idx, q);
    }

    /// 当前这题「自己说」的文本（切题 / 选中那一行时回填行内输入框）。
    pub fn custom_answer(&self, idx: usize) -> Option<String> {
        let ChatItem::Question { questions, custom_answers, cursor, .. } =
            self.transcript.get(idx)?
        else {
            return None;
        };
        let q = (*cursor).min(questions.len().checked_sub(1)?);
        Some(custom_answers.get(q).cloned().unwrap_or_default())
    }

    /// 每题都答好了才能提交：返回每题的回答（预设选项 + 「自己说」）。
    pub fn question_answers(&self, idx: usize) -> Option<Vec<claudesktop_core::QuestionResponse>> {
        match self.transcript.get(idx)? {
            ChatItem::Question { answer: None, .. } => self.transcript[idx].question_answers(),
            _ => None,
        }
    }

    pub fn pending_freeform(&self) -> Option<(usize, usize, claudesktop_core::QuestionKind)> {
        self.transcript.iter().enumerate().find_map(|(idx, item)| {
            let ChatItem::Question { questions, answer: None, .. } = item else {
                return None;
            };
            let q = self.question_cursor(idx)?;
            let question = questions.get(q)?;
            matches!(
                question.kind,
                claudesktop_core::QuestionKind::Text
                    | claudesktop_core::QuestionKind::Number
                    | claudesktop_core::QuestionKind::Integer
            )
            .then_some((idx, q, question.kind))
        })
    }

    pub fn form_answers(&self, idx: usize) -> Option<Vec<claudesktop_core::FormValueView>> {
        let ChatItem::Question {
            questions, picks, multi_picks, text_answers, answer: None, ..
        } = self.transcript.get(idx)?
        else {
            return None;
        };
        let mut answers = Vec::with_capacity(questions.len());
        for (q, question) in questions.iter().enumerate() {
            let id = question.id.clone()?;
            let option = |index: usize| {
                let option = question.options.get(index)?;
                Some(option.value.clone().unwrap_or_else(|| option.label.clone()))
            };
            let value = match (question.kind, question.multi_select) {
                (_, true) => {
                    let selected = multi_picks.get(q)?;
                    if question.required && selected.is_empty() {
                        return None;
                    }
                    claudesktop_core::FormValueKind::Strings(
                        selected.iter().map(|index| option(*index)).collect::<Option<Vec<_>>>()?,
                    )
                }
                (claudesktop_core::QuestionKind::Choice, false) => {
                    let Some(selected) = picks.get(q).copied().flatten() else {
                        if question.required {
                            return None;
                        }
                        continue;
                    };
                    claudesktop_core::FormValueKind::Text(option(selected)?)
                }
                (claudesktop_core::QuestionKind::Boolean, false) => {
                    let Some(selected) = picks.get(q).copied().flatten() else {
                        if question.required {
                            return None;
                        }
                        continue;
                    };
                    claudesktop_core::FormValueKind::Boolean(selected == 0)
                }
                (kind, false) => {
                    let text = match text_answers.get(q).and_then(|text| text.clone()) {
                        Some(text) => text,
                        None if question.required => return None,
                        None => continue,
                    };
                    if question.required && text.trim().is_empty() {
                        return None;
                    }
                    match kind {
                        claudesktop_core::QuestionKind::Text => {
                            claudesktop_core::FormValueKind::Text(text)
                        }
                        claudesktop_core::QuestionKind::Number => {
                            if text.trim().is_empty() && !question.required {
                                continue;
                            }
                            let number =
                                text.trim().parse::<f64>().ok().filter(|n| n.is_finite())?;
                            claudesktop_core::FormValueKind::Number(number)
                        }
                        claudesktop_core::QuestionKind::Integer => {
                            if text.trim().is_empty() && !question.required {
                                continue;
                            }
                            claudesktop_core::FormValueKind::Integer(text.trim().parse().ok()?)
                        }
                        _ => return None,
                    }
                }
            };
            answers.push(claudesktop_core::FormValueView { id, value });
        }
        Some(answers)
    }

    /// 提问面板当前停在哪一题（点题签切换、答完一题自动前进）。
    pub fn question_cursor(&self, idx: usize) -> Option<usize> {
        let ChatItem::Question { questions, cursor, answer: None, .. } =
            self.transcript.get(idx)?
        else {
            return None;
        };
        if questions.is_empty() {
            return None;
        }
        Some((*cursor).min(questions.len() - 1))
    }
}

/// 权限应答的展示名去掉按块写的后缀（「允许一次（只写 2 块）」→「允许一次」），
/// 用来对回内核给的选项名。只认这一种后缀：agent 自己的选项名里也可能带括号（「允许（本次会话）」）。
fn partial_base(label: &SharedString) -> SharedString {
    let base = label.strip_suffix(" 块）").and_then(|rest| {
        let at = rest.rfind("（只写 ")?;
        let n = &rest[at + "（只写 ".len()..];
        (!n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).then(|| &rest[..at])
    });
    base.map_or_else(|| label.clone(), SharedString::from)
}

/// 一段（Markdown）文字的第一行有内容的话，去掉标题 / 列表 / 引用记号，截到通知里放得下。
fn preview_line(text: &str) -> Option<String> {
    const MAX_CHARS: usize = 80;
    let line = text
        .lines()
        .map(|l| l.trim_start_matches(['#', '>', '-', '*', ' ']).trim())
        .find(|l| !l.is_empty() && !l.starts_with("```"))?;
    let line = line.replace("**", "").replace('`', "");
    Some(match line.char_indices().nth(MAX_CHARS) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    })
}

/// 回退后对话里的那行备注（实时回退和重放日志共用）。
pub fn rewind_note(conversation: bool, files: usize, prompt: &str) -> String {
    let prompt = crate::model::title_from_prompt(prompt);
    match (conversation, files) {
        (true, 0) => format!("已回退到「{prompt}」之前"),
        (true, n) => format!("已回退到「{prompt}」之前，还原了 {n} 个文件"),
        (false, n) => format!("已把 {n} 个文件还原到「{prompt}」之前的样子"),
    }
}

#[cfg(test)]
mod tests {
    use super::layout::split_markdown;
    use super::*;
    use claudesktop_core::{ConfigChoiceView, PermissionOptionView};

    // 注意：本文件顶层 `use gpui_kit::*` 会把 gpui 的 test 宏带进作用域，
    // 遮蔽内建 #[test]，必须用全路径（原文件其他测试同理）。

    /// 空会话回收集：只收「没落盘、没用户消息、没挂着任何状态」的；
    /// 用户投入过一点意图的都留着。草稿 / 分屏 / 活跃由 `ChatApp` 那一层补齐。
    #[core::prelude::v1::test]
    fn reclaimable_blank_only_before_any_intent() {
        let blank =
            || Session::of_kind(1, KernelChoice::Demo, PathBuf::from("/proj"), SessionKind::Code);
        assert!(blank().is_reclaimable_blank());
        // 已经向内核要过会话（Started 之前 requested 就是 true）仍算空会话
        let mut s = blank();
        s.requested = true;
        s.ready = true;
        assert!(s.is_reclaimable_blank());
        // 用户改过名 / 建过 worktree：留着
        let mut s = blank();
        s.renamed = true;
        assert!(!s.is_reclaimable_blank());
        let mut s = blank();
        s.worktree_busy = Some("claudesktop/1".into());
        assert!(!s.is_reclaimable_blank());
        // 任何进行中的状态都排除
        for apply in [
            (|s: &mut Session| s.busy = true) as fn(&mut Session),
            |s| s.stopping = true,
            |s| s.resuming = true,
            |s| s.compact_queued = true,
            |s| s.kernel_rewinding = true,
            |s| s.ephemeral = true,
        ] {
            let mut s = blank();
            apply(&mut s);
            assert!(!s.is_reclaimable_blank());
        }
        // 发过消息 / 已落盘（回退到 0 轮的空壳要保留回填的草稿）：留着
        let mut chat =
            Session::of_kind(2, KernelChoice::Demo, PathBuf::from("/chat"), SessionKind::Chat);
        chat.transcript.push(ChatItem::User {
            text: "嗨".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        assert!(!chat.is_reclaimable_blank());
        let mut saved = blank();
        saved.meta = Some(
            serde_json::from_str(
                r#"{"id":"s","title":"t","cwd":".","agent":"a",
                "created_ms":1,"updated_ms":2}"#,
            )
            .unwrap(),
        );
        assert!(!saved.is_reclaimable_blank());
    }

    /// 项目 / 分支顶盖只在 Code 空会话显示；开始对话后收起，建 worktree 期间例外。
    #[core::prelude::v1::test]
    fn context_bar_only_before_the_first_message() {
        let code =
            || Session::of_kind(1, KernelChoice::Demo, PathBuf::from("/proj"), SessionKind::Code);
        let mut s = code();
        assert!(s.show_context_bar());
        s.transcript.push(ChatItem::User {
            text: "开始".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        assert!(!s.show_context_bar());
        s.worktree_busy = Some("claudesktop/1".into());
        assert!(s.show_context_bar());
        let chat =
            Session::of_kind(2, KernelChoice::Demo, PathBuf::from("/chat"), SessionKind::Chat);
        assert!(!chat.show_context_bar());
    }

    /// 渐隐跟着滚动位置收放：滚不动时两条都不画（不然最后一行会被底下那条盖住一截）。
    #[core::prelude::v1::test]
    fn scroll_edge_hides_fades_at_the_ends() {
        assert_eq!(ScrollEdge::of(px(0.), px(0.)), ScrollEdge::Fits);
        assert_eq!(ScrollEdge::Fits.heights(), (Rems::ZERO, Rems::ZERO));
        // 差 1px 以内算到头
        assert_eq!(ScrollEdge::of(px(0.5), px(300.)), ScrollEdge::Top);
        assert_eq!(ScrollEdge::Top.heights(), (Rems::ZERO, FADE_BOTTOM));
        assert_eq!(ScrollEdge::of(px(300.), px(0.5)), ScrollEdge::Bottom);
        assert_eq!(ScrollEdge::Bottom.heights(), (FADE_TOP, Rems::ZERO));
        assert_eq!(ScrollEdge::of(px(40.), px(40.)), ScrollEdge::Middle);
        assert_eq!(ScrollEdge::Middle.heights(), (FADE_TOP, FADE_BOTTOM));
    }

    #[core::prelude::v1::test]
    fn edge_fades_ramp_with_distance() {
        let rem = px(16.);
        // 不满一屏：两条都不画
        assert_eq!(edge_fades(px(0.), px(0.), rem), (px(0.), px(0.)));
        // 贴顶：顶上那条 0，底下满格
        let (top, bottom) = edge_fades(px(0.), px(1000.), rem);
        assert_eq!(top, px(0.));
        assert_eq!(bottom, FADE_BOTTOM.to_pixels(rem));
        // 中间：顶上那条按距离连续长高，不到满格
        let (top, _) = edge_fades(px(12.), px(1000.), rem);
        assert!(top > px(1.) && top < FADE_TOP.to_pixels(rem));
        // 贴底：底下那条 0
        let (_, bottom) = edge_fades(px(1000.), px(0.), rem);
        assert_eq!(bottom, px(0.));
    }

    #[core::prelude::v1::test]
    fn split_markdown_breaks_at_paragraphs() {
        let para = "这是一段很长的说明文字，用来把回复撑过长回复的阈值。".repeat(12);
        let text: String = (0..12).map(|_| format!("{para}\n\n")).collect();
        let chunks = split_markdown(&text);
        assert!(chunks.len() > 1, "{}", chunks.len());
        assert!(chunks.iter().all(|c| !c.is_empty()));
        // 空行处断，拼回去和原文一字不差
        assert_eq!(chunks.concat(), text);
    }

    #[core::prelude::v1::test]
    fn split_markdown_reopens_code_fences() {
        let code: String = (0..400).map(|_| "let value = compute(1);\n").collect();
        let text = format!("# 示例\n\n```rust\n{code}```\n");
        let chunks = split_markdown(&text);
        assert!(chunks.len() > 1);
        // 每块的围栏行成对（断在代码块里时补了收尾、下一块重开）
        for chunk in &chunks {
            let fences = chunk.lines().filter(|l| l.trim_start().starts_with("```")).count();
            assert_eq!(fences % 2, 0, "围栏没配平：{chunk:?}");
        }
        assert!(chunks.iter().all(|c| c.contains("let value")));
    }

    #[core::prelude::v1::test]
    fn split_markdown_repeats_table_header() {
        let head = "| 名称 | 说明 |\n| --- | --- |\n";
        let rows: String = (0..600).map(|i| format!("| 行 {i} | 说明文字 |\n")).collect();
        let text = format!("{head}{rows}");
        let chunks = split_markdown(&text);
        assert!(chunks.len() > 1);
        for chunk in chunks.iter().skip(1) {
            assert!(chunk.starts_with(head), "表格块缺表头：{chunk:?}");
        }
    }

    #[core::prelude::v1::test]
    fn split_markdown_has_no_ghost_header_blocks() {
        let head = "| a | b |\n| --- | --- |\n";
        let rows: String = (0..500).map(|i| format!("| {i} | x |\n")).collect();
        let text = format!("{head}{rows}\n收尾段落。\n");
        let chunks = split_markdown(&text);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            if chunk.starts_with(head) {
                assert!(chunk.len() > head.len() + 2, "只有表头没有表格行的块：{chunk:?}");
            }
        }
        // 表格后面的正文没有被空表头隔开
        assert!(chunks.iter().any(|c| c.contains("收尾段落")));
    }

    #[core::prelude::v1::test]
    fn split_markdown_matches_fence_char_and_length() {
        // 4 个反引号开的块里，3 个反引号的行不能当收尾
        let inner: String = (0..400).map(|_| "```\nlet x = 1;\n").collect();
        let text = format!("````markdown\n{inner}````\n");
        let chunks = split_markdown(&text);
        assert!(chunks.len() > 1);
        let fences = |c: &str| c.lines().filter(|l| l.trim_start().starts_with("````")).count();
        for chunk in &chunks {
            assert_eq!(fences(chunk) % 2, 0, "4 反引号围栏没配平：{chunk:?}");
        }
    }

    #[core::prelude::v1::test]
    fn user_input_cancels_force_follow() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.follow_tail();
        assert!(s.follow.force_until.is_some());
        // 往上滚（以及 Ctrl+Home 走的 note_input(false)）当场作废
        s.note_input(false);
        assert!(s.follow.force_until.is_none());
        s.follow_tail();
        s.pin_row(0);
        assert!(s.follow.force_until.is_none());
        s.follow_tail();
        s.drop_force_follow();
        assert!(s.follow.force_until.is_none());
    }

    /// 按钮显隐只按几何滞回：滚轮余量还在、也没有向下的输入方向时，
    /// 只要已经回到距底 80px 内，「回到底部」也要立刻消失（拖滚动条回底部同理）。
    #[core::prelude::v1::test]
    fn away_clears_near_bottom_while_wheel_is_settling() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.list.pause_following_tail();
        s.follow.away = true;
        // 未布局时距底按 0 算；余量是往上翻，且 last_input_down 不是 Some(true)
        let now = Instant::now();
        s.wheel = Some(WheelInput::new(now, -px(10.)));
        s.sync_follow(now, false);
        assert!(!s.follow.away, "距底 80px 内按钮要消失");
        // 只清按钮，不自动吸附（没有向下的输入方向）
        assert!(!s.list.is_following_tail());
    }

    /// 距底 80px 内松手：不瞬移视口，只进入待命；真来了新内容才平滑滑回底部。
    #[core::prelude::v1::test]
    fn sync_follow_arms_within_80px_without_teleporting() {
        let detach = px(600.);
        // 往下滚停在距底 50px：原地待命，不吸底
        assert_eq!(follow_step(px(50.), detach, true, Some(true), false, false), FollowStep::Arm);
        // 待命期间没有新内容：保持在待命态（不重复置位、也不吸底）
        assert_eq!(follow_step(px(50.), detach, true, Some(true), true, false), FollowStep::Hold);
        // 待命期间真来了新内容：平滑滑回底部
        assert_eq!(
            follow_step(px(50.), detach, true, Some(true), true, true),
            FollowStep::GlideToTail
        );
        // 已经贴到 1px 内：直接交回跟底，没有视觉跳变
        assert_eq!(follow_step(px(0.5), detach, true, Some(true), true, true), FollowStep::Attach);
        // 没往下滚（往上翻）别自动吸附
        assert_eq!(follow_step(px(50.), detach, true, Some(false), false, false), FollowStep::Hold);
        // 尾部还没测出来时不吸附（估算高度会让「到底了」说谎）
        assert_eq!(follow_step(px(50.), detach, false, Some(true), false, false), FollowStep::Hold);
        // 翻出一屏半：脱离跟底
        assert_eq!(
            follow_step(px(900.), detach, true, Some(true), false, false),
            FollowStep::Detach
        );
    }

    /// 用户主动往上翻 / 重定位会当场清掉吸附带的待命态。
    #[core::prelude::v1::test]
    fn user_actions_clear_the_armed_state() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.follow.armed = true;
        s.note_input(false);
        assert!(!s.follow.armed);
        s.follow.armed = true;
        s.drop_force_follow();
        assert!(!s.follow.armed);
        s.follow.armed = true;
        s.follow_tail();
        assert!(!s.follow.armed);
    }

    #[core::prelude::v1::test]
    fn large_finished_reply_splits_into_rows() {
        let para = "拆块之后每行只排自己那一块，滚动时不用整篇重排。".repeat(10);
        let text: String = (0..20).map(|_| format!("{para}\n\n")).collect();
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::Agent(text.clone()));
        s.transcript.push(ChatItem::Agent("短回复不拆".into()));
        s.sync_list(ViewMode::Normal);
        let parts = s.part_count(0).expect("大回复要拆块");
        assert!(parts > 1);
        assert_eq!(s.rows.len(), parts + 1, "第二条整条一行");
        assert_eq!(s.row_of(0), 0);
        assert_eq!(s.row_of(1), parts);
        assert_eq!(s.list.item_count(), parts + 2, "末尾还有运行状态行");
        assert_eq!(s.measured.len(), s.rows.len());
        // 记录下标仍能在 `layout` 里查（渲染用）
        assert_eq!(s.layout.len(), 2);
        let joined: String =
            (0..parts).filter_map(|p| s.part_text(0, p)).map(|t| t.to_string()).collect();
        assert_eq!(joined, text);
    }

    #[core::prelude::v1::test]
    fn streaming_reply_is_not_split() {
        let para = "流式写的时候每来一个 chunk 都要重排，拆了反而白花功夫。".repeat(10);
        let text: String = (0..20).map(|_| format!("{para}\n\n")).collect();
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::Agent(text));
        s.busy = true;
        s.sync_list(ViewMode::Normal);
        assert_eq!(s.part_count(0), None);
        assert_eq!(s.rows.len(), 1);
        // 这一轮结束：同一段文本开始拆块，行数跟着变
        s.busy = false;
        s.sync_list(ViewMode::Normal);
        assert!(s.part_count(0).is_some_and(|n| n > 1));
        assert_eq!(s.rows.len(), s.part_count(0).unwrap());
    }

    #[core::prelude::v1::test]
    fn markdown_export_covers_item_kinds() {
        let mut s = Session::new(1, KernelChoice::Demo, PathBuf::from("C:/proj"));
        s.title = "测试会话".into();
        s.note("一条备注");
        let user =
            ChatItem::User { text: "你好".into(), images: Vec::new(), files: Default::default() };
        let agent = ChatItem::Agent("**回复**".into());
        let card = ToolCard {
            id: None,
            kind: "read".into(),
            name: "Read".into(),
            arg: "README.md".into(),
            result: "12 行".into(),
            output: SharedString::default(),
            content: SharedString::default(),
            phase: ToolPhase::Done,
            diffs: Vec::new(),
            expanded: false,
            task: false,
            grant: None,
            images: Vec::new(),
        };
        let tool = ChatItem::Tool(card);
        let row = PlanRow { id: None, status: PlanStatus::Pending, text: "第一步".into() };
        let plan = ChatItem::Plan(vec![row]);
        s.transcript.push(user);
        s.transcript.push(agent);
        s.transcript.push(tool);
        s.transcript.push(plan);
        let md = s.to_markdown(&Default::default());
        assert!(md.starts_with("# 测试会话"));
        assert!(md.contains("## 我"));
        assert!(md.contains("你好"));
        assert!(md.contains("**Read**"));
        assert!(md.contains("README.md"));
        assert!(md.contains("- [ ] 第一步"));
        assert!(md.contains("一条备注"));
    }

    /// 失败卡片只在「最近一轮 + 失败前有进展」时给「继续」；更早的失败后面已经接着聊过了。
    #[core::prelude::v1::test]
    fn failure_resume_needs_progress_and_latest_turn() {
        let mut s = Session::new(1, KernelChoice::Demo, PathBuf::from("C:/proj"));
        let user = |t: &str| ChatItem::User {
            text: t.into(),
            images: Vec::new(),
            files: Default::default(),
        };
        let tool = || {
            ChatItem::Tool(ToolCard {
                id: None,
                kind: "edit".into(),
                name: "Edit".into(),
                arg: "a.rs".into(),
                result: "ok".into(),
                output: SharedString::default(),
                content: SharedString::default(),
                phase: ToolPhase::Done,
                diffs: Vec::new(),
                expanded: false,
                task: false,
                grant: None,
                images: Vec::new(),
            })
        };
        *s.transcript = vec![
            user("改一下"),
            tool(),
            ChatItem::Failed {
                message: "读取流失败: reset".into(),
                kind: crate::model::FailureKind::Interrupted,
            },
        ];
        // 最近一轮、有进展 → 给「继续」
        assert!(s.failure_resume(2));
        assert!(s.failure_is_latest(2));
        // 后面又聊过了 → 不给「继续」，卡片上也不再有按钮
        s.transcript.push(user("再来"));
        assert!(!s.failure_resume(2));
        assert!(!s.failure_is_latest(2));
        // 不是失败卡片
        assert!(!s.failure_is_latest(0));
        // 失败前什么都没做 → 不给（那会儿该「重试」）
        let mut fresh = Session::new(2, KernelChoice::Demo, PathBuf::from("C:/proj"));
        *fresh.transcript = vec![
            user("改一下"),
            ChatItem::Failed {
                message: "HTTP 500".into(),
                kind: crate::model::FailureKind::Server,
            },
        ];
        assert!(!fresh.failure_resume(1));
        // 不是失败卡片 → 不给
        assert!(!fresh.failure_resume(0));
    }

    fn meta() -> SessionMeta {
        SessionMeta {
            id: "s1".into(),
            title: "读 README".into(),
            cwd: "C:/proj".into(),
            agent: "mock".into(),
            kernel_session_id: Some("acp-1".into()),
            kernel_sessions: Vec::new(),
            created_ms: 0,
            updated_ms: 0,
            archived: false,
            task: false,
            worktree: None,
            kind: SessionKind::Code,
            web: None,
            mode: None,
            queued: Vec::new(),
            origin: None,
        }
    }

    fn ev(event: KernelEvent) -> Record {
        Record::Event { event }
    }

    fn permission(id: u64) -> Record {
        ev(KernelEvent::PermissionRequest {
            id,
            title: "Write a.txt".into(),
            options: vec![PermissionOptionView {
                id: "allow".into(),
                name: "Yes".into(),
                kind: "allow_once".into(),
            }],
            // 旧日志：不知道是哪个工具调用的，应答后照旧单独一行
            tool: None,
            hunks: None,
        })
    }

    #[core::prelude::v1::test]
    fn placeholder_keeps_history_identity_without_transcript() {
        let s = Session::placeholder(3, meta(), &Default::default());
        assert!(s.restored && s.has_user_message());
        assert!(!s.history_loaded && !s.history_loading);
        assert!(s.transcript.is_empty());
        assert_eq!(s.title.as_ref(), "读 README");
    }

    #[core::prelude::v1::test]
    fn replayed_goal_keeps_reports_and_marks_only_unfinished_children() {
        let report = "配置已核对";
        let snapshot = claudesktop_core::GoalProgress {
            id: "saved-goal".into(),
            objective: "核对配置与测试环境".into(),
            remaining: 8,
            child_tasks: vec!["config".into(), "test".into()],
            waiting_background: false,
        };
        let mut records = vec![
            Record::user("/goal 核对配置与测试环境"),
            ev(KernelEvent::GoalChanged { goal: Some(snapshot.clone()) }),
        ];
        for task in &snapshot.child_tasks {
            records.push(ev(KernelEvent::ToolCallStarted {
                id: task.clone(),
                title: task.clone(),
                status: "in_progress".into(),
                kind: "think".into(),
                parent: None,
            }));
            records.push(ev(KernelEvent::SubagentStarted {
                task: task.clone(),
                agent: "explore".into(),
                prompt: task.clone(),
                todo_id: None,
            }));
        }
        records.push(ev(KernelEvent::SubagentFinished {
            task: "config".into(),
            outcome: claudesktop_core::SubagentOutcome::Completed,
            reason: "end_turn".into(),
            report: Some(report.into()),
            input_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
        }));
        records.push(ev(KernelEvent::TurnEnded { stop_reason: "waiting_for_task".into() }));
        let mut m = meta();
        m.agent = "builtin:test".into();
        let mut session = Session::from_records(1, m.clone(), records.clone(), &Default::default());
        assert!(session.goal_recovery);
        assert_eq!(session.goal.as_ref(), Some(&snapshot));
        assert_eq!(
            session.subagents["config"].outcome,
            Some(claudesktop_core::SubagentOutcome::Completed)
        );
        assert!(session.subagents["test"].outcome.is_none());
        assert_eq!(session.subagents["config"].report(), Some(report));
        assert_eq!(session.user_message_count(), 1);

        session.apply_event(KernelEvent::GoalResumed { context: "resumed".into() }, None);
        assert!(!session.goal_recovery);
        assert_eq!(session.user_message_count(), 1);
        assert!(session.transcript.last().is_some_and(ChatItem::starts_turn));
        records.push(ev(KernelEvent::GoalChanged { goal: None }));
        let ended = Session::from_records(1, m, records, &Default::default());
        assert!(!ended.goal_recovery && ended.goal.is_none());
    }

    #[core::prelude::v1::test]
    fn managed_child_sessions_restore_origin_and_read_only() {
        let mut m = meta();
        m.origin = Some(claudesktop_core::SessionOrigin {
            parent_id: "p".into(),
            role: "explore".into(),
            call_id: "c1".into(),
            managed: true,
        });
        let mut s = Session::placeholder(9, m, &Default::default());
        assert!(s.is_agent_managed());
        assert_eq!(s.origin.as_ref().unwrap().parent_id, "p");
        // 冷回收换占位：归属留着，父链接也留着
        s.parent_token = Some(42);
        s.evict_to_placeholder(&Default::default());
        assert!(s.is_agent_managed());
        assert_eq!(s.parent_token, Some(42));
        // 老元信息 / 普通会话不受影响
        assert!(!Session::placeholder(10, meta(), &Default::default()).is_agent_managed());
    }

    /// 重放托管子会话的日志：建会话时记下内核子会话 ID，关闭时把卡片收成终态。
    #[core::prelude::v1::test]
    fn replay_keeps_managed_child_id_and_terminal_report() {
        let records = vec![
            Record::user("查样本"),
            Record::Event {
                event: KernelEvent::SubagentStarted {
                    todo_id: None,
                    task: "t1".into(),
                    agent: "explore".into(),
                    prompt: "Inspect".into(),
                },
            },
            Record::Event {
                event: KernelEvent::ChildSessionCreated {
                    child_session_id: "s1/t1".into(),
                    call_id: "t1".into(),
                    title: "查样本".into(),
                    agent: "explore".into(),
                    prompt: "Inspect".into(),
                    cwd: PathBuf::from("."),
                    model: String::new(),
                    async_run: true,
                    worktree: None,
                },
            },
            Record::Event {
                event: KernelEvent::ChildSessionClosed {
                    child_session_id: "s1/t1".into(),
                    call_id: "t1".into(),
                    outcome: claudesktop_core::SubagentOutcome::Completed,
                    reason: "end_turn".into(),
                    report: Some("报告".into()),
                    input_tokens: 1,
                    output_tokens: 2,
                    reasoning_tokens: 0,
                },
            },
        ];
        let s = Session::from_records(1, meta(), records, &crate::settings::Settings::default());
        let run = s.subagents.get("t1").expect("重放保留子任务记录");
        assert_eq!(run.child_id, "s1/t1");
        assert_eq!(run.agent.as_ref(), "explore");
        assert_eq!(run.outcome, Some(claudesktop_core::SubagentOutcome::Completed));
        assert_eq!(run.report(), Some("报告"));
        assert!(run.finished_at.is_none(), "重放已经结束的子任务时不播退场");
        assert_eq!(run.usage.input, 1);
        assert_eq!(run.usage.output, 2);
    }

    #[core::prelude::v1::test]
    fn todo_subagent_links_follow_task_ids_after_reordering_and_replay() {
        use claudesktop_core::{PlanEntryView, SubagentOutcome};
        let plan = |rows: [&str; 2]| {
            ev(KernelEvent::PlanReplaced {
                entries: rows
                    .into_iter()
                    .map(|id| PlanEntryView {
                        id: Some(id.into()),
                        content: format!("检查 {id}"),
                        priority: "medium".into(),
                        status: "in_progress".into(),
                    })
                    .collect(),
            })
        };
        let mut records = vec![Record::user("检查前端和内核"), plan(["ui", "kernel"])];
        for (id, task) in [("ui", "first"), ("kernel", "second")] {
            let title = format!("检查 {id}");
            records.extend([
                ev(KernelEvent::ToolCallStarted {
                    id: task.into(),
                    title: format!("Task {title}"),
                    status: "in_progress".into(),
                    kind: "subagent".into(),
                    parent: None,
                }),
                ev(KernelEvent::SubagentStarted {
                    task: task.into(),
                    agent: "explore".into(),
                    prompt: title.clone(),
                    todo_id: Some(id.into()),
                }),
                ev(KernelEvent::ChildSessionCreated {
                    child_session_id: format!("parent/{task}"),
                    call_id: task.into(),
                    title: title.clone(),
                    agent: "explore".into(),
                    prompt: title,
                    cwd: PathBuf::from("."),
                    model: String::new(),
                    async_run: true,
                    worktree: None,
                }),
            ]);
        }
        records.push(plan(["kernel", "ui"]));
        for (task, outcome, reason, report) in [
            ("second", SubagentOutcome::Completed, "end_turn", Some("内核报告")),
            ("first", SubagentOutcome::Failed, "no_final_report", None),
        ] {
            records.push(ev(KernelEvent::ChildSessionClosed {
                child_session_id: format!("parent/{task}"),
                call_id: task.into(),
                outcome,
                reason: reason.into(),
                report: report.map(str::to_owned),
                input_tokens: 0,
                output_tokens: 0,
                reasoning_tokens: 0,
            }));
        }
        let s = Session::from_records(1, meta(), records, &Default::default());
        let rows = s
            .transcript
            .iter()
            .rev()
            .find_map(|item| match item {
                ChatItem::Plan(rows) => Some(rows),
                _ => None,
            })
            .expect("重放保留待办");
        let links = |row| {
            s.todo_subagents(row)
                .map(|(task, run)| (task, run.outcome, run.report()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            links(&rows[0]),
            vec![("second", Some(SubagentOutcome::Completed), Some("内核报告"))]
        );
        assert_eq!(links(&rows[1]), vec![("first", Some(SubagentOutcome::Failed), None)]);
        assert_eq!(s.subagent_card("first").unwrap().result.as_ref(), "子任务没有给出结果");
        assert!(rows.iter().all(|row| row.status == PlanStatus::InProgress));
    }

    #[core::prelude::v1::test]
    fn subagent_terminal_receipts_do_not_restart_its_exit_animation() {
        use claudesktop_core::SubagentOutcome;
        let mut session = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        session.apply_event(
            KernelEvent::ToolCallStarted {
                id: "task-1".into(),
                title: "查样本".into(),
                status: "in_progress".into(),
                kind: "subagent".into(),
                parent: None,
            },
            None,
        );
        let child = "parent/task-1";
        session.apply_event(
            KernelEvent::ChildSessionCreated {
                child_session_id: child.into(),
                call_id: "task-1".into(),
                title: "查样本".into(),
                agent: "explore".into(),
                prompt: "查样本".into(),
                cwd: PathBuf::from("."),
                model: String::new(),
                async_run: true,
                worktree: None,
            },
            None,
        );
        let closed = || KernelEvent::ChildSessionClosed {
            child_session_id: child.into(),
            call_id: "task-1".into(),
            outcome: SubagentOutcome::Completed,
            report: Some("报告".into()),
            reason: "end_turn".into(),
            input_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
        };
        session.apply_event(closed(), None);
        let first_end = session.subagents["task-1"].finished_at.expect("收到终态才开始退场");
        session.apply_event(closed(), None);
        assert_eq!(session.subagents["task-1"].finished_at, Some(first_end));
        session.apply_event(
            KernelEvent::ChildSessionPrompted {
                child_session_id: child.into(),
                prompt: "继续".into(),
                model: String::new(),
            },
            None,
        );
        assert!(session.subagent_card("task-1").unwrap().phase == ToolPhase::Running);
        assert!(session.subagents["task-1"].finished_at.is_none());
        // 父会话已空闲时，内核退出也要收掉还在跑的子任务。
        session.on_fatal("内核已断开", None);
        assert!(session.subagent_card("task-1").unwrap().phase == ToolPhase::Failed);
        assert!(session.subagents["task-1"].finished_at.is_some());
    }

    #[core::prelude::v1::test]
    fn idle_detachable_excludes_unloaded_and_busy_sessions() {
        let mut s = Session::new(4, KernelChoice::Acp("a".into()), PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "已结束".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.acp_id = Some("remote".into());
        s.requested = true;
        s.ready = true;
        assert!(s.idle_detachable());
        s.busy = true;
        assert!(!s.idle_detachable());
        s.busy = false;
        s.history_loaded = false;
        assert!(!s.idle_detachable());
    }

    #[core::prelude::v1::test]
    fn idle_hibernatable_excludes_compaction_and_kernel_rewind() {
        let mut s = Session::new(4, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "已结束".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.acp_id = Some("builtin-1-1".into());
        s.requested = true;
        s.ready = true;
        assert!(s.idle_hibernatable());
        s.compact_queued = true;
        assert!(!s.idle_hibernatable());
        s.compact_queued = false;
        s.kernel_rewinding = true;
        assert!(!s.idle_hibernatable());
    }

    #[core::prelude::v1::test]
    fn evictable_excludes_live_and_connected_sessions() {
        let mut s = Session::from_records(1, meta(), vec![Record::user("问")], &Default::default());
        assert!(s.evictable(), "未连内核的历史会话可冷");
        // 连着内核会话的（ACP 或自研）不动：内核上下文还活着，界面上丢了正文对不上
        s.acp_id = Some("remote".into());
        assert!(!s.evictable());
        s.acp_id = None;
        s.busy = true;
        assert!(!s.evictable());
        s.busy = false;
        s.queued.push(crate::model::QueuedPrompt {
            text: "排队".into(),
            images: Vec::new(),
            files: Vec::new(),
        });
        assert!(!s.evictable());
        s.queued.clear();
        s.compact_queued = true;
        assert!(!s.evictable());
        s.compact_queued = false;
        s.history_loading = true;
        assert!(!s.evictable());
        s.history_loading = false;
        s.history_error = Some("读不了".into());
        assert!(!s.evictable());
        s.history_error = None;
        s.stopping = true;
        assert!(!s.evictable());
        s.stopping = false;
        assert!(s.evictable());
    }

    #[core::prelude::v1::test]
    fn evict_to_placeholder_keeps_identity_and_frees_transcript() {
        let records = vec![
            Record::user("读 README"),
            ev(KernelEvent::AgentMessageChunk { text: "总结完毕".into() }),
            Record::Turn {
                at_ms: 0,
                model: Some("m".into()),
                input_tokens: 1,
                output_tokens: 2,
                elapsed_ms: Some(3),
                context_tokens: Some(4),
                forked: false,
            },
        ];
        let mut s = Session::from_records(9, meta(), records, &Default::default());
        let before = s.retained_bytes();
        assert!(before > 0);
        let token = s.token;
        let title = s.title.clone();
        let view = s.viewing_task.is_some();
        s.evict_to_placeholder(&Default::default());
        assert_eq!(s.token, token, "令牌不变（侧栏和 last_active 的引用不受影响）");
        assert_eq!(s.title, title);
        assert!(s.transcript.is_empty());
        assert!(!s.history_loaded && !s.history_loading);
        assert!(s.has_user_message(), "占位对删除保护也算已发过消息");
        assert!(s.retained_bytes() < before);
        assert!(!view);
    }

    #[core::prelude::v1::test]
    fn retained_bytes_counts_tools_and_subagents() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        assert_eq!(s.retained_bytes(), 0);
        s.transcript.push(ChatItem::Agent("一句话".into()));
        let one = s.retained_bytes();
        assert!(one > 0);
        s.transcript.push(ChatItem::Tool(ToolCard {
            id: None,
            kind: "read".into(),
            name: "Read".into(),
            arg: "src/a.rs".into(),
            result: "120 行".into(),
            output: SharedString::default(),
            content: SharedString::default(),
            phase: ToolPhase::Done,
            diffs: vec![DiffView {
                path: "src/a.rs".into(),
                created: false,
                added: 1,
                removed: 0,
                lines: vec![claudesktop_core::DiffLineView {
                    tag: '+',
                    no: 1,
                    text: "let x = 1;".into(),
                }],
                truncated: false,
            }],
            expanded: false,
            task: false,
            grant: None,
            images: Vec::new(),
        }));
        assert!(s.retained_bytes() > one);
        s.subagents.insert(
            "t1".into(),
            SubagentRun {
                agent: "explore".into(),
                prompt: "找一找".into(),
                items: vec![ChatItem::Agent("找到了".into())],
                ..Default::default()
            },
        );
        assert!(s.retained_bytes() > s.transcript.iter().map(ChatItem::heap_bytes).sum::<usize>());
    }

    #[core::prelude::v1::test]
    fn replay_rebuilds_transcript() {
        let records = vec![
            Record::user("读 README"),
            ev(KernelEvent::AgentThoughtChunk { text: "想一想".into() }),
            ev(KernelEvent::ToolCallStarted {
                id: "t1".into(),
                title: "Read README.md".into(),
                status: "in_progress".into(),
                kind: "read".into(),
                parent: None,
            }),
            // 思考的用时记在收尾它的那条事件后面
            Record::Thought { elapsed_ms: 4_200 },
            ev(KernelEvent::ToolCallUpdated {
                id: "t1".into(),
                title: None,
                status: Some("completed".into()),
                raw_output: Some("# claudesktop".into()),
                output: Some(
                    "# claudesktop

桌面端"
                        .into(),
                ),
            }),
            permission(1),
            Record::PermissionResolved { id: 1, label: "Yes".into() },
            ev(KernelEvent::AgentMessageChunk { text: "总结完毕".into() }),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::Turn {
                at_ms: 1,
                model: None,
                input_tokens: 900,
                output_tokens: 80,
                elapsed_ms: Some(6_000),
                context_tokens: Some(520),
                forked: false,
            },
            // 上次退出时没应答的请求；前面那段思考没记用时（旧日志）
            Record::user("再写个文件"),
            ev(KernelEvent::AgentThoughtChunk { text: "旧的".into() }),
            permission(2),
        ];
        let s = Session::from_records(7, meta(), records, &Default::default());

        assert!(s.restored && !s.ready && !s.busy);
        assert_eq!(s.title.as_ref(), "读 README");
        assert_eq!(s.cwd, PathBuf::from("C:/proj"));
        let kinds: Vec<&str> = s
            .transcript
            .iter()
            .map(|i| match i {
                ChatItem::User { .. } => "user",
                ChatItem::Thinking { .. } => "thinking",
                ChatItem::Tool(_) => "tool",
                ChatItem::Permission { .. } => "permission",
                ChatItem::Agent(_) => "agent",
                ChatItem::Failed { kind: FailureKind::Unfinished, .. } => "unfinished",
                _ => "other",
            })
            .collect();
        // 上次退出时那一轮没做完：末尾补一张「没做完」的卡片
        assert_eq!(
            kinds,
            [
                "user",
                "thinking",
                "tool",
                "permission",
                "agent",
                "user",
                "thinking",
                "permission",
                "unfinished"
            ]
        );
        // 用时从日志还原；重放本身不计时，没记用时的就不知道
        assert!(matches!(
            &s.transcript[1],
            ChatItem::Thinking { streaming: false, elapsed_ms: Some(4_200), started: None, .. }
        ));
        assert!(matches!(&s.transcript[6], ChatItem::Thinking { elapsed_ms: None, .. }));
        assert_eq!(s.context_tokens, 520);
        assert!(matches!(&s.transcript[2], ChatItem::Tool(c) if c.phase == ToolPhase::Done));
        // 输出预览随记录恢复，点开工具行还能看
        assert!(
            matches!(&s.transcript[2], ChatItem::Tool(c) if c.output.as_ref() == "# claudesktop

桌面端")
        );
        let labels: Vec<_> = s
            .transcript
            .iter()
            .filter_map(|i| match i {
                ChatItem::Permission { resolved, .. } => resolved.as_ref().map(|r| r.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Yes", "已取消"]);
    }

    #[core::prelude::v1::test]
    fn diffs_attach_to_tool_card_and_replace_by_path() {
        let started = ev(KernelEvent::ToolCallStarted {
            id: "e1".into(),
            title: "Edit a.txt".into(),
            status: "pending".into(),
            kind: "edit".into(),
            parent: None,
        });
        let diff = |new: &str| {
            ev(KernelEvent::ToolCallDiff {
                id: "e1".into(),
                diff: DiffView::compute(
                    "a.txt",
                    Some(
                        "x
",
                    ),
                    new,
                ),
            })
        };
        let records = vec![
            Record::user("改"),
            started,
            diff(
                "y
",
            ),
            diff(
                "z
",
            ),
            ev(KernelEvent::ToolCallDiff {
                id: "e1".into(),
                diff: DiffView::compute(
                    "b.txt", None, "b
",
                ),
            }),
        ];
        let s = Session::from_records(1, meta(), records, &Default::default());
        let ChatItem::Tool(card) = &s.transcript[1] else { panic!("tool card") };
        let paths: Vec<_> = card.diffs.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(paths, ["a.txt", "b.txt"]);
        assert_eq!(card.diffs[0].lines.last().unwrap().text, "z");
    }

    #[core::prelude::v1::test]
    fn stream_flush_interval_ramps_with_message_length() {
        let mut s = Session::new(1, KernelChoice::Demo, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "hi".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Agent(String::new()));
        assert_eq!(s.stream_flush_interval(), STREAM_FLUSH);
        if let Some(ChatItem::Agent(t)) = s.transcript.last_mut() {
            *t = "x".repeat(STREAM_FLUSH_LONG);
        }
        assert_eq!(s.stream_flush_interval(), STREAM_FLUSH_MAX);
        // 缓冲里还没并进的也算长度
        if let Some(ChatItem::Agent(t)) = s.transcript.last_mut() {
            t.clear();
        }
        s.stream_pending = "x".repeat(STREAM_FLUSH_LONG);
        assert_eq!(s.stream_flush_interval(), STREAM_FLUSH_MAX);
        // 中间档在两端之间
        s.stream_pending = "x".repeat((STREAM_FLUSH_RAMP + STREAM_FLUSH_LONG) / 2);
        let mid = s.stream_flush_interval();
        assert!(mid > STREAM_FLUSH && mid < STREAM_FLUSH_MAX);
    }

    #[core::prelude::v1::test]
    fn list_tracks_new_and_changed_rows() {
        let mut s = Session::new(1, KernelChoice::Demo, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "hi".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Agent("a".into()));
        s.sync_list(ViewMode::Normal);
        // 记录 2 行 + 末尾状态行
        assert_eq!((s.list.item_count(), s.measured.len()), (3, 2));
        let before = s.measured[1];
        // 流式追加：行数不变，指纹变了
        if let Some(ChatItem::Agent(t)) = s.transcript.last_mut() {
            t.push_str("bc");
        }
        s.transcript.push(ChatItem::Note("n".into()));
        s.sync_list(ViewMode::Normal);
        assert_eq!(s.list.item_count(), 4);
        assert_ne!(s.measured[1], before);
        assert_eq!(s.measured[1], s.row_key(1, ViewMode::Normal));
        // 换视图模式：所有行的指纹都变，整表重测
        let normal = s.measured.clone();
        s.sync_list(ViewMode::Summary);
        assert!(normal.iter().zip(&s.measured).all(|(a, b)| a != b));
        // 折叠 / 展开也算高度变化
        let closed = ChatItem::thinking("x", None);
        let mut open = ChatItem::thinking("x", None);
        if let ChatItem::Thinking { open, .. } = &mut open {
            *open = true;
        }
        assert_ne!(open.fingerprint(), closed.fingerprint());
    }

    #[core::prelude::v1::test]
    fn turn_end_and_turn_text() {
        let mut s = Session::new(1, KernelChoice::Demo, PathBuf::from("."));
        let user =
            || ChatItem::User { text: "q".into(), images: Vec::new(), files: Default::default() };
        *s.transcript = vec![
            user(),
            ChatItem::Agent("a".into()),
            ChatItem::Plan(Vec::new()),
            ChatItem::Agent(" b ".into()),
            ChatItem::Note("已停止".into()),
            user(),
            ChatItem::Agent("c".into()),
        ];
        // 后面还有过程行的不算；跳过备注后紧跟用户消息的算
        assert!(!s.is_turn_end(1));
        assert!(s.is_turn_end(3));
        assert!(!s.is_turn_end(0));
        // 最后一段：这一轮结束了才算
        assert!(s.is_turn_end(6));
        s.busy = true;
        assert!(!s.is_turn_end(6));
        // 复制整轮正文，不跨到上一轮
        assert_eq!(s.turn_text(3), "a\n\nb");
        assert_eq!(s.turn_text(6), "c");
    }

    #[core::prelude::v1::test]
    fn running_command_shows_live_output_until_it_finishes() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.begin_turn();
        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "c1".into(),
                title: "`cargo build`".into(),
                status: "pending".into(),
                kind: "execute".into(),
                parent: None,
            },
            None,
        );
        fn card(s: &Session) -> &ToolCard {
            match s.transcript.last() {
                Some(ChatItem::Tool(c)) => c,
                _ => panic!("没有工具行"),
            }
        }
        // 还没输出也能点开（看完整命令）
        assert!(card(&s).can_open() && card(&s).output.is_empty());
        let progress =
            |text: &str| KernelEvent::ToolCallProgress { id: "c1".into(), output: text.into() };
        s.apply_event(progress("Compiling a"), None);
        assert_eq!(card(&s).output.as_ref(), "Compiling a");
        s.apply_event(
            KernelEvent::ToolCallUpdated {
                id: "c1".into(),
                title: None,
                status: Some("completed".into()),
                raw_output: Some("完成".into()),
                output: Some("Finished".into()),
            },
            None,
        );
        // 跑完后晚到的进度不覆盖最终输出
        s.apply_event(progress("Compiling b"), None);
        assert_eq!(card(&s).output.as_ref(), "Finished");
    }

    #[core::prelude::v1::test]
    fn acp_structured_content_survives_raw_updates_and_replay() {
        let records = vec![
            Record::user("读取"),
            ev(KernelEvent::ToolCallStarted {
                id: "t1".into(),
                title: "多模态结果".into(),
                status: "in_progress".into(),
                kind: "other".into(),
                parent: None,
            }),
            ev(KernelEvent::ToolCallDiff {
                id: "t1".into(),
                diff: claudesktop_core::DiffView::compute("a.rs", Some("旧"), "新"),
            }),
            ev(KernelEvent::ToolCallContent { id: "t1".into(), output: "资源正文".into() }),
            ev(KernelEvent::ToolCallUpdated {
                id: "t1".into(),
                title: None,
                status: Some("completed".into()),
                raw_output: Some("原始输出".into()),
                output: Some("原始预览".into()),
            }),
        ];
        let s = Session::from_records(1, meta(), records, &Default::default());
        let card = s
            .transcript
            .iter()
            .find_map(|item| match item {
                ChatItem::Tool(card) => Some(card),
                _ => None,
            })
            .expect("工具卡");
        assert_eq!(card.content.as_ref(), "资源正文");
        assert_eq!(card.output.as_ref(), "原始预览");
        assert_eq!(card.diffs.len(), 1);
        assert!(card.can_open());
    }

    #[core::prelude::v1::test]
    fn acp_sessions_start_without_permission_modes() {
        // ACP agent 有哪些权限模式由它自己报：连上之前不预设自研那三个假模式
        let acp = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        assert_eq!(acp.modes.len(), 0, "ACP 会话不该预填自研的权限模式");
        // 自研内核仍然一上来就有三个
        let builtin = Session::new(2, KernelChoice::Builtin, PathBuf::from("."));
        assert!(!builtin.modes.is_empty());
    }

    #[core::prelude::v1::test]
    fn empty_modes_from_agent_clear_stale_permission_modes() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        let started = |modes: Vec<ModeView>, current_mode: Option<String>| KernelEvent::Started {
            token: 1,
            agent_name: "pi-acp".into(),
            session_id: "s1".into(),
            model: None,
            modes,
            current_mode,
            resumed: false,
        };
        s.apply_event(
            started(
                vec![ModeView {
                    id: "default".into(), name: "逐项确认".into(), description: None
                }],
                Some("default".into()),
            ),
            None,
        );
        assert_eq!(s.modes.len(), 1);
        // agent 改用 `thought_level` 报思考强度：`modes` 变空表，旧模式要跟着清掉
        s.apply_event(started(Vec::new(), None), None);
        assert_eq!(s.modes.len(), 0, "agent 报空 modes 时要清掉旧模式");
    }

    #[core::prelude::v1::test]
    fn acp_thought_option_prefers_thought_level_config() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.apply_event(
            KernelEvent::ConfigOptionsChanged {
                options: vec![
                    ConfigOptionView {
                        id: "model".into(),
                        name: "模型".into(),
                        description: None,
                        category: "model".into(),
                        current_value: "model-a".into(),
                        options: Vec::new(),
                    },
                    ConfigOptionView {
                        id: "thinking".into(),
                        name: "思考强度".into(),
                        description: None,
                        category: "thought_level".into(),
                        current_value: "high".into(),
                        options: vec![ConfigChoiceView {
                            id: "low".into(),
                            name: "低".into(),
                            description: None,
                            group: None,
                        }],
                    },
                ],
            },
            None,
        );
        let option = s.acp_thought_option().expect("thought option");
        assert_eq!(option.current_value, "high");
    }

    #[core::prelude::v1::test]
    fn acp_effort_survives_detach_and_is_replayed_on_started() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.apply_event(
            KernelEvent::ConfigOptionsChanged {
                options: vec![ConfigOptionView {
                    id: "thinking".into(),
                    name: "思考强度".into(),
                    description: None,
                    category: "thought_level".into(),
                    current_value: "medium".into(),
                    options: vec![ConfigChoiceView {
                        id: "low".into(),
                        name: "低".into(),
                        description: None,
                        group: None,
                    }],
                }],
            },
            None,
        );
        // 空闲回收 / 换内核：ACP 档位是进程里的状态，要记下来等新会话补交
        s.detach_kernel(None);
        assert_eq!(s.pending_acp_thinking.as_deref(), Some("medium"));

        s.apply_event(
            KernelEvent::Started {
                token: 1,
                agent_name: "mock".into(),
                session_id: "s2".into(),
                model: None,
                modes: Vec::new(),
                current_mode: None,
                resumed: false,
            },
            None,
        );
        // 补交过一次就清掉，别每一轮都重发
        assert!(s.pending_acp_thinking.is_none());
    }

    #[core::prelude::v1::test]
    fn acp_session_state_updates_stay_out_of_turn_usage() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.apply_event(
            KernelEvent::Started {
                token: 1,
                agent_name: "mock".into(),
                session_id: "s1".into(),
                model: Some("model-a".into()),
                modes: vec![
                    ModeView {
                        id: "default".into(), name: "逐项确认".into(), description: None
                    },
                    ModeView { id: "plan".into(), name: "计划".into(), description: None },
                ],
                current_mode: Some("default".into()),
                resumed: false,
            },
            None,
        );
        s.apply_event(
            KernelEvent::ConfigOptionsChanged {
                options: vec![ConfigOptionView {
                    id: "model".into(),
                    name: "模型".into(),
                    description: None,
                    category: "model".into(),
                    current_value: "model-b".into(),
                    options: vec![ConfigChoiceView {
                        id: "model-b".into(),
                        name: "模型 B".into(),
                        description: None,
                        group: Some("快速".into()),
                    }],
                }],
            },
            None,
        );
        s.apply_event(KernelEvent::CurrentModeChanged { mode_id: "plan".into() }, None);
        s.apply_event(
            KernelEvent::AvailableCommandsChanged {
                commands: vec![AvailableCommandView {
                    name: "skill:review".into(),
                    description: "审查代码".into(),
                    requires_input: true,
                }],
            },
            None,
        );
        s.apply_event(
            KernelEvent::ContextUsageUpdated {
                usage: ContextUsageView {
                    used: 1200,
                    size: 10000,
                    cost: Some(CostView { amount: 0.125, currency: "USD".into() }),
                },
            },
            None,
        );
        assert_eq!(s.model_label.as_ref(), "model-b");
        assert_eq!(s.mode_id(), Some("plan"));
        assert_eq!(s.config_options[0].options[0].group.as_deref(), Some("快速"));
        assert!(s.available_commands[0].requires_input);
        assert_eq!(s.context_tokens, 1200);
        assert_eq!(s.context_size, Some(10000));
        assert_eq!(s.context_cost.as_ref().map(|cost| cost.amount), Some(0.125));
        assert_eq!(s.turn_usage, TurnUsage::default());
    }

    #[core::prelude::v1::test]
    fn context_breakdown_follows_events_and_acp_clears_it() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        let breakdown = ContextBreakdown {
            system_prompt: 10,
            tools: 5,
            files: vec![claudesktop_core::ContextFileUsage { name: "a.rs".into(), tokens: 3 }],
            memory: 2,
            conversation: 20,
            conversation_estimated: true,
        };
        s.apply_event(KernelEvent::ContextBreakdownUpdated { breakdown: breakdown.clone() }, None);
        assert_eq!(s.context_breakdown.as_ref(), Some(&breakdown));
        // 基线拆分也把上下文大小顶上（第一轮之前圆环就有数）
        assert_eq!(s.context_tokens, breakdown.total());
        // 外部内核只报总量：清掉五类，悬停卡退回单色
        s.apply_event(
            KernelEvent::ContextUsageUpdated {
                usage: ContextUsageView { used: 40, size: 1000, cost: None },
            },
            None,
        );
        assert_eq!(s.context_breakdown, None);
        assert_eq!(s.context_tokens, 40);
    }

    #[core::prelude::v1::test]
    fn auth_required_keeps_panel_until_success() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        let methods = vec![claudesktop_core::AuthMethodView {
            id: "login".into(),
            name: "Mock 登录".into(),
            description: None,
            kind: claudesktop_core::AuthMethodKind::Agent,
        }];
        s.apply_event(
            KernelEvent::AuthRequired { token: 1, methods, message: "需要登录".into() },
            None,
        );
        assert!(s.waiting_user());
        s.apply_event(
            KernelEvent::AuthCompleted {
                method_id: "login".into(),
                success: false,
                message: "再试一次".into(),
            },
            None,
        );
        assert!(s.auth.as_ref().is_some_and(|auth| auth.message.as_ref() == "再试一次"));
        s.apply_event(
            KernelEvent::AuthCompleted {
                method_id: "login".into(),
                success: true,
                message: "登录成功".into(),
            },
            None,
        );
        assert!(s.auth.is_none());
        assert!(!s.waiting_user());
    }

    #[core::prelude::v1::test]
    fn acp_compaction_updates_patch_the_same_row() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        for (status, summary) in [("in_progress", None), ("completed", Some("完整摘要".into()))]
        {
            s.apply_event(
                KernelEvent::CompactionUpdated {
                    compaction: CompactionView {
                        id: "compact-1".into(),
                        status: status.into(),
                        summary,
                        error: None,
                    },
                },
                None,
            );
        }
        assert_eq!(s.transcript.len(), 1);
        assert!(matches!(
            &s.transcript[0],
            ChatItem::Compaction { id: Some(id), state: CompactState::Done(summary), .. }
                if id == "compact-1" && summary.as_ref() == "完整摘要"
        ));
        s.apply_event(
            KernelEvent::CompactionUpdated {
                compaction: CompactionView {
                    id: "compact-1".into(),
                    status: "failed".into(),
                    summary: None,
                    error: Some("压缩失败".into()),
                },
            },
            None,
        );
        assert_eq!(s.transcript.len(), 1);
        assert!(matches!(
            &s.transcript[0],
            ChatItem::Compaction { state: CompactState::Failed(message), .. }
                if message.as_ref() == "压缩失败"
        ));
    }

    #[core::prelude::v1::test]
    fn multi_select_and_boolean_form_values_keep_ids_and_types() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        let questions = vec![
            claudesktop_core::QuestionView {
                question: "组件".into(),
                header: None,
                options: vec![
                    claudesktop_core::QuestionOptionView {
                        label: "核心".into(),
                        description: None,
                        value: Some("core".into()),
                    },
                    claudesktop_core::QuestionOptionView {
                        label: "界面".into(),
                        description: None,
                        value: Some("ui".into()),
                    },
                ],
                id: Some("multi".into()),
                kind: claudesktop_core::QuestionKind::Choice,
                multi_select: true,
                required: true,
                default_value: None,
            },
            claudesktop_core::QuestionView {
                question: "启用".into(),
                header: None,
                options: vec![
                    claudesktop_core::QuestionOptionView {
                        label: "是".into(),
                        description: None,
                        value: Some("true".into()),
                    },
                    claudesktop_core::QuestionOptionView {
                        label: "否".into(),
                        description: None,
                        value: Some("false".into()),
                    },
                ],
                id: Some("flag".into()),
                kind: claudesktop_core::QuestionKind::Boolean,
                multi_select: false,
                required: true,
                default_value: None,
            },
        ];
        s.apply_event(KernelEvent::UserQuestion { id: 7, tool: None, questions }, None);
        s.pick_question(0, 0, 0);
        s.pick_question(0, 0, 1);
        s.pick_question(0, 1, 0);
        let answers = s.form_answers(0).expect("表单答案");
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0].id, "multi");
        assert_eq!(answers[1].id, "flag");
        assert!(matches!(
            &answers[0].value,
            claudesktop_core::FormValueKind::Strings(values) if values == &vec!["core".to_string(), "ui".to_string()]
        ));
        assert!(matches!(answers[1].value, claudesktop_core::FormValueKind::Boolean(true)));
    }

    #[core::prelude::v1::test]
    fn mixed_form_waits_for_every_field_and_preserves_types() {
        let option = |label: &str, value: &str| claudesktop_core::QuestionOptionView {
            label: label.into(),
            description: None,
            value: Some(value.into()),
        };
        let field = |id: &str, kind| claudesktop_core::QuestionView {
            id: Some(id.into()),
            question: id.into(),
            kind,
            required: true,
            ..Default::default()
        };
        let mut choice = field("choice", claudesktop_core::QuestionKind::Choice);
        choice.options = vec![option("稳妥", "safe"), option("快速", "fast")];
        let mut multi = field("multi", claudesktop_core::QuestionKind::Choice);
        multi.multi_select = true;
        multi.options = vec![option("核心", "core"), option("界面", "ui")];
        let mut flag = field("flag", claudesktop_core::QuestionKind::Boolean);
        flag.options = vec![option("是", "true"), option("否", "false")];
        let questions = vec![
            choice,
            multi,
            field("name", claudesktop_core::QuestionKind::Text),
            field("ratio", claudesktop_core::QuestionKind::Number),
            field("count", claudesktop_core::QuestionKind::Integer),
            flag,
        ];
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.apply_event(KernelEvent::UserQuestion { id: 8, tool: None, questions }, None);

        s.pick_question(0, 0, 0);
        assert_eq!(s.question_cursor(0), Some(1));
        assert!(s.form_answers(0).is_none());
        s.pick_question(0, 1, 0);
        s.pick_question(0, 1, 1);
        assert_eq!(s.question_cursor(0), Some(1));
        assert!(s.confirm_question(0));
        assert_eq!(s.question_cursor(0), Some(2));
        s.answer_text_question(0, 2, "demo".into());
        assert_eq!(s.question_cursor(0), Some(3));
        assert!(s.form_answers(0).is_none());
        s.answer_text_question(0, 3, "3.5".into());
        s.answer_text_question(0, 4, "3".into());
        assert_eq!(s.question_cursor(0), Some(5));
        assert!(s.form_answers(0).is_none());
        s.pick_question(0, 5, 0);

        let answers = s.form_answers(0).expect("完整表单答案");
        assert_eq!(answers.len(), 6);
        assert!(matches!(
            &answers[0].value,
            claudesktop_core::FormValueKind::Text(value) if value == "safe"
        ));
        assert!(matches!(
            &answers[1].value,
            claudesktop_core::FormValueKind::Strings(values)
                if values == &vec!["core".to_string(), "ui".to_string()]
        ));
        assert!(matches!(
            &answers[2].value,
            claudesktop_core::FormValueKind::Text(value) if value == "demo"
        ));
        assert!(matches!(answers[3].value, claudesktop_core::FormValueKind::Number(3.5)));
        assert!(matches!(answers[4].value, claudesktop_core::FormValueKind::Integer(3)));
        assert!(matches!(answers[5].value, claudesktop_core::FormValueKind::Boolean(true)));
    }

    #[core::prelude::v1::test]
    fn subagent_events_go_to_their_own_task() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "查".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        let started = |id: &str, parent: Option<&str>| KernelEvent::ToolCallStarted {
            id: id.into(),
            title: format!("Read {id}"),
            status: "pending".into(),
            kind: "read".into(),
            parent: parent.map(Into::into),
        };
        let chunk = |task: &str, text: &str, thought: bool| KernelEvent::SubagentChunk {
            task: task.into(),
            text: text.into(),
            thought,
        };
        s.apply_event(started("t1", None), None);
        s.apply_event(started("t2", None), None);
        s.apply_event(
            KernelEvent::SubagentStarted {
                todo_id: None,
                task: "t1".into(),
                agent: "scout".into(),
                prompt: "找 A".into(),
            },
            None,
        );
        // 两个子任务的事件交错着到
        s.apply_event(chunk("t1", "想", true), None);
        s.apply_event(started("t2/c1", Some("t2")), None);
        s.apply_event(chunk("t1", "想", true), None);
        s.apply_event(started("t1/c1", Some("t1")), None);
        s.apply_event(
            KernelEvent::ToolCallUpdated {
                id: "t1/c1".into(),
                title: None,
                status: Some("completed".into()),
                raw_output: Some("3 行".into()),
                output: None,
            },
            None,
        );
        s.apply_event(chunk("t1", "A 在", false), None);
        s.apply_event(chunk("t1", "这里", false), None);

        // 对话记录里只有两张子任务卡片，不算过程步骤
        assert_eq!(s.transcript.len(), 3);
        for item in &s.transcript[1..] {
            assert!(matches!(item, ChatItem::Tool(c) if c.task) && !item.is_step());
        }
        let t1 = &s.subagents["t1"];
        assert_eq!((t1.agent.as_ref(), t1.prompt.as_ref()), ("scout", "找 A"));
        assert_eq!(t1.items.len(), 3);
        assert!(
            matches!(&t1.items[0], ChatItem::Thinking { text, streaming: false, .. } if text == "想想")
        );
        assert_eq!(t1.steps(), 1);
        assert!(matches!(&t1.items[1], ChatItem::Tool(c) if c.phase == ToolPhase::Done));
        assert_eq!(t1.report(), Some("A 在这里"));
        // 旧日志没有 SubagentStarted：照样归到子任务里
        let t2 = &s.subagents["t2"];
        assert!(t2.prompt.is_empty() && t2.steps() == 1 && t2.report().is_none());
        // 停下时子任务里转圈的调用一起收掉
        s.interrupt_running_tools();
        assert!(
            matches!(&s.subagents["t2"].items[0], ChatItem::Tool(c) if c.phase == ToolPhase::Failed)
        );
    }

    #[core::prelude::v1::test]
    fn subagent_replay_settles_interrupted_children_and_rewind_removes_them() {
        let records = vec![
            Record::user("派两个子任务"),
            ev(KernelEvent::ToolCallStarted {
                id: "t1".into(),
                title: "Task 查样本".into(),
                status: "pending".into(),
                kind: "think".into(),
                parent: None,
            }),
            ev(KernelEvent::SubagentStarted {
                todo_id: None,
                task: "t1".into(),
                agent: "explore".into(),
                prompt: "查样本".into(),
            }),
            ev(KernelEvent::ToolCallStarted {
                id: "t1/read".into(),
                title: "Read fixture.txt".into(),
                status: "in_progress".into(),
                kind: "read".into(),
                parent: Some("t1".into()),
            }),
        ];
        let mut s = Session::from_records(1, meta(), records, &Default::default());
        assert!(s.subagent_card("t1").unwrap().phase == ToolPhase::Failed);
        assert!(
            matches!(&s.subagents["t1"].items[0], ChatItem::Tool(card) if card.phase == ToolPhase::Failed)
        );
        s.viewing_task = Some("t1".into());
        s.truncate_to(0);
        assert!(s.subagents.is_empty());
        assert!(s.viewing_task.is_none());
    }

    #[core::prelude::v1::test]
    fn acp_subagent_stays_running_after_parent_turn_and_updates_report_in_place() {
        use claudesktop_core::{SubagentActivity, SubagentOutcome};
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.begin_turn();
        let started = || KernelEvent::ToolCallStarted {
            id: "acp-subagent-task".into(),
            title: "Task 查样本".into(),
            status: "completed".into(),
            kind: "subagent".into(),
            parent: None,
        };
        let task = "acp-subagent-task".to_owned();
        s.apply_event(started(), None);
        s.apply_event(
            KernelEvent::SubagentStarted {
                todo_id: None,
                task: task.clone(),
                agent: String::new(),
                prompt: "查样本".into(),
            },
            None,
        );
        s.apply_event(
            KernelEvent::SubagentActivityChanged {
                task: task.clone(),
                activity: SubagentActivity::Running,
            },
            None,
        );
        s.apply_event(
            KernelEvent::UserQuestion {
                id: 23,
                questions: Vec::new(),
                tool: Some(format!("{task}/ask_user")),
            },
            None,
        );
        s.apply_event(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }, None);
        assert!(s.subagent_card(&task).unwrap().phase == ToolPhase::Running);
        assert!(s.pending_question().is_some());
        for (text, append) in [("部分", false), ("报告", true), ("最终报告", false)] {
            s.apply_event(
                KernelEvent::SubagentMessage {
                    task: task.clone(),
                    message: "report".into(),
                    from_parent: false,
                    text: text.into(),
                    append,
                },
                None,
            );
        }
        s.apply_event(started(), None);
        assert_eq!(
            s.transcript
                .iter()
                .filter(|item| matches!(item, ChatItem::Tool(card) if card.task))
                .count(),
            1
        );
        assert!(
            matches!(s.subagents[&task].items.as_slice(), [ChatItem::Agent(text)] if text == "最终报告")
        );
        s.apply_event(
            KernelEvent::SubagentFinished {
                task: task.clone(),
                outcome: SubagentOutcome::Cancelled,
                reason: "cancelled".into(),
                report: None,
                input_tokens: 0,
                output_tokens: 0,
                reasoning_tokens: 0,
            },
            None,
        );
        assert_eq!(s.subagents[&task].outcome, Some(SubagentOutcome::Cancelled));
        assert_eq!(s.subagent_card(&task).unwrap().result.as_ref(), "已停止");
        assert!(s.pending_question().is_none());
    }

    #[core::prelude::v1::test]
    fn retry_shows_until_the_next_real_event() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "hi".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        let retrying = KernelEvent::Retrying {
            status: 429,
            attempt: 1,
            delay_ms: 1000,
            reason: "HTTP 429: x".into(),
        };
        s.apply_event(retrying, None);
        assert_eq!(s.activity(), Activity::Retrying);
        assert_eq!(s.retry.as_ref().map(|r| (r.status, r.attempt)), Some((429, 1)));
        // 用量 / 诊断不算重发成功
        s.apply_event(KernelEvent::Status("x".into()), None);
        assert!(s.retry.is_some());
        s.apply_event(KernelEvent::AgentMessageChunk { text: "好".into() }, None);
        assert!(s.retry.is_none());
        assert_eq!(s.activity(), Activity::Replying);
    }

    #[core::prelude::v1::test]
    fn cancelled_turn_settles_tools_and_stopping() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "跑一下".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        s.transcript.push(ChatItem::Tool(ToolCard {
            id: None,
            kind: "execute".into(),
            name: "Bash".into(),
            arg: "echo hi".into(),
            result: SharedString::default(),
            output: SharedString::default(),
            content: SharedString::default(),
            phase: ToolPhase::Running,
            diffs: Vec::new(),
            expanded: false,
            task: false,
            grant: None,
            images: Vec::new(),
        }));
        // 用户停下：等内核回结束，期间工具行不该一直转圈
        s.busy = false;
        s.stopping = true;
        s.apply_event(KernelEvent::TurnEnded { stop_reason: "cancelled".into() }, None);
        assert!(!s.stopping);
        assert!(!s.transcript.iter().any(|i| matches!(i, ChatItem::Note(_))));
        let Some(ChatItem::Tool(card)) = s.transcript.get(1) else { panic!() };
        assert!(card.phase == ToolPhase::Failed && card.result.as_ref() == "已中断");
    }

    #[core::prelude::v1::test]
    fn background_reply_has_its_own_usage_and_turn_boundary() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "换个问题".into(),
            images: vec![],
            files: Default::default(),
        });
        s.begin_turn();
        s.transcript.push(ChatItem::Agent("先答问题".into()));
        s.turn_usage.input = 17;
        s.close_turn();
        s.begin_turn();
        s.apply_event(
            KernelEvent::BackgroundResumed {
                id: "bg-1".into(),
                context: "日志".into(),
                command: "cargo build".into(),
                exit_code: Some(0),
                duration_secs: 42,
            },
            None,
        );
        s.transcript.push(ChatItem::Agent("再报结果".into()));
        s.turn_usage.input = 11;
        s.close_turn();
        s.apply_event(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }, None);
        assert_eq!(s.user_message_count(), 1);
        assert!(s.is_turn_end(1) && s.is_turn_end(3));
        assert_eq!(s.turn_summary(1).unwrap().usage.input, 17);
        assert_eq!(s.turn_summary(3).unwrap().usage.input, 11);
    }

    #[core::prelude::v1::test]
    fn compaction_row_tracks_progress_and_drops_the_gauge() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "hi".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Agent("好".into()));
        s.context_tokens = 900;
        // 空闲时手动压缩：自成一轮
        s.begin_turn();
        s.apply_event(KernelEvent::Compacting, None);
        assert_eq!(s.activity(), Activity::Compacting);
        s.apply_event(KernelEvent::Compacted { summary: "摘要".into(), context_tokens: 120 }, None);
        assert_eq!(s.context_tokens, 120);
        assert!(matches!(
            s.transcript.last(),
            Some(ChatItem::Compaction { state: CompactState::Done(t), .. }) if t.as_ref() == "摘要"
        ));
        s.apply_event(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }, None);
        assert!(!s.busy);
        // 压缩行不挡住上一段回复下面的「复制」
        assert!(s.is_turn_end(1));
        // 停在压缩中途：那一行收成「已取消」，不会一直转圈
        s.begin_turn();
        s.apply_event(KernelEvent::Compacting, None);
        s.apply_event(KernelEvent::TurnEnded { stop_reason: "cancelled".into() }, None);
        let row = s.transcript.iter().rev().find(|i| matches!(i, ChatItem::Compaction { .. }));
        assert!(matches!(
            row,
            Some(ChatItem::Compaction { state: CompactState::Failed(t), .. }) if t.as_ref() == "已取消"
        ));
    }

    /// 按块同意的后缀只去掉自己加的那种，agent 选项名里本来的括号不动。
    #[core::prelude::v1::test]
    fn partial_base_strips_only_the_hunk_suffix() {
        let base = |s: &str| partial_base(&SharedString::from(s.to_string())).to_string();
        assert_eq!(base("允许一次（只写 2 块）"), "允许一次");
        assert_eq!(base("允许（本次会话）"), "允许（本次会话）");
        assert_eq!(base("允许（本次会话）（只写 12 块）"), "允许（本次会话）");
        assert_eq!(base("允许一次（只写 几 块）"), "允许一次（只写 几 块）");
    }

    /// 排着的压缩是给旧内核会话的：换内核、内核出错都撤掉并说一句，不留到新会话里和第一轮撞上。
    #[core::prelude::v1::test]
    fn queued_compaction_is_dropped_on_detach_and_fatal() {
        let notes = |s: &Session| {
            s.transcript
                .iter()
                .filter(|i| matches!(i, ChatItem::Note(t) if t.contains("压缩上下文")))
                .count()
        };
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.compact_queued = true;
        s.detach_kernel(None);
        assert!(!s.compact_queued);
        assert_eq!(notes(&s), 1);
        // 没排着就什么都不说
        s.detach_kernel(None);
        assert_eq!(notes(&s), 1);
        s.compact_queued = true;
        s.on_fatal("断了", None);
        assert!(!s.compact_queued);
        assert_eq!(notes(&s), 2);
    }

    #[core::prelude::v1::test]
    fn detach_kernel_interrupts_turn_and_marks_for_resume() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.apply_event(
            KernelEvent::Started {
                token: 1,
                agent_name: "a".into(),
                session_id: "k1".into(),
                model: Some("m".into()),
                modes: Vec::new(),
                current_mode: None,
                resumed: false,
            },
            None,
        );
        assert!(s.ready);
        // 空会话：脱离后等新内核重新创建
        s.detach_kernel(None);
        assert!(!s.ready && !s.restored && s.acp_id.is_none() && !s.requested);

        s.acp_id = Some("k2".into());
        s.ready = true;
        s.transcript.push(ChatItem::User {
            text: "hi".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "t".into(),
                title: "Read a".into(),
                status: "in_progress".into(),
                kind: "read".into(),
                parent: None,
            },
            None,
        );
        s.busy = true;
        s.detach_kernel(None);
        // 有对话：变成历史会话，进行中的工具收尾
        assert!(s.restored && !s.busy && !s.ready);
        assert!(
            s.transcript
                .iter()
                .any(|i| matches!(i, ChatItem::Tool(c) if c.phase == ToolPhase::Failed))
        );
        assert!(matches!(s.transcript.last(), Some(ChatItem::Note(_))));
    }

    #[core::prelude::v1::test]
    fn activity_follows_turn_and_usage_accumulates() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        // 上一轮遗留的执行中工具不算进本轮
        s.transcript.push(ChatItem::User {
            text: "上一轮".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "old".into(),
                title: "Read a".into(),
                status: "in_progress".into(),
                kind: "read".into(),
                parent: None,
            },
            None,
        );
        s.transcript.push(ChatItem::User {
            text: "这一轮".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        assert!(s.busy && s.turn_started.is_some());
        assert_eq!(s.activity(), Activity::Working);

        s.apply_event(KernelEvent::AgentThoughtChunk { text: "想".into() }, None);
        assert_eq!(s.activity(), Activity::Working);

        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "t".into(),
                title: "Bash cargo test".into(),
                status: "in_progress".into(),
                kind: "execute".into(),
                parent: None,
            },
            None,
        );
        assert_eq!(s.activity(), Activity::Working);
        // 有工具在跑时，哪怕中间插了一段正文也还是「工作中」
        s.apply_event(KernelEvent::AgentMessageChunk { text: "先跑测试".into() }, None);
        assert_eq!(s.activity(), Activity::Working);

        s.apply_event(
            KernelEvent::ToolCallUpdated {
                id: "t".into(),
                title: None,
                status: Some("completed".into()),
                raw_output: None,
                output: None,
            },
            None,
        );
        s.apply_event(KernelEvent::AgentMessageChunk { text: "好了".into() }, None);
        assert_eq!(s.activity(), Activity::Replying);

        s.apply_event(permission_event(7), None);
        assert_eq!(s.activity(), Activity::WaitingPermission);

        for _ in 0..2 {
            s.apply_event(
                KernelEvent::UsageUpdated {
                    input_tokens: 100,
                    output_tokens: 30,
                    reasoning_tokens: 10,
                    context_tokens: 130,
                    cache_read_tokens: 80,
                    task: None,
                },
                None,
            );
        }
        assert_eq!(
            s.turn_usage,
            TurnUsage { input: 200, output: 60, reasoning: 20, reported: true }
        );
        assert_eq!(s.cache_hit, Some(80));
        // 上下文用量取最近一次报告的，不累加
        assert_eq!(s.context_tokens, 130);
        // 压缩 / 子会话的用量（不带上下文大小）只并进累计，不顶掉主会话的命中率和上下文大小
        s.apply_event(
            KernelEvent::UsageUpdated {
                input_tokens: 50,
                output_tokens: 5,
                reasoning_tokens: 0,
                context_tokens: 0,
                cache_read_tokens: 0,
                task: None,
            },
            None,
        );
        assert_eq!(s.cache_hit, Some(80));
        assert_eq!(s.context_tokens, 130);
        assert_eq!(s.turn_usage.input, 250);
        // 一轮结束：用量和用时记到这一轮名下，回复那行能查到
        let summary = s.close_turn();
        assert_eq!(summary.usage.input, 250);
        assert!(summary.elapsed_ms.is_some() && s.turn_started.is_none());
        assert_eq!(s.turn_usage, TurnUsage::default());
        let reply = s.transcript.len() - 2;
        assert_eq!(s.turn_summary(reply), Some(&summary));
        // 上一轮没有统计
        assert_eq!(s.turn_summary(1), None);
    }

    /// 状态行上的实时 token：端点报过的 + 之后还在流式（靠字数估）的，端点一报就清掉估算。
    #[core::prelude::v1::test]
    fn live_output_tokens_adds_reported_and_streamed() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        assert_eq!(s.live_output_tokens(), 0);

        // 端点还什么都没报：英文 8 字节 ≈ 2 token、中文 4 字 = 4 token
        s.apply_event(KernelEvent::AgentMessageChunk { text: "abcdefgh".into() }, None);
        s.apply_event(KernelEvent::AgentThoughtChunk { text: "想一想啥".into() }, None);
        assert_eq!(s.live_output_tokens(), 6);

        // 端点报了一次用量：之前那批算过了，估算从现在重新开始
        s.apply_event(
            KernelEvent::UsageUpdated {
                input_tokens: 100,
                output_tokens: 12,
                reasoning_tokens: 0,
                context_tokens: 0,
                cache_read_tokens: 0,
                task: None,
            },
            None,
        );
        assert_eq!(s.live_output_tokens(), 12);
        s.apply_event(KernelEvent::AgentMessageChunk { text: "再".into() }, None);
        assert_eq!(s.live_output_tokens(), 13);
        // 一轮收尾后不再挂着流式估算
        s.close_turn();
        assert_eq!(s.live_output_tokens(), 0);
    }

    #[core::prelude::v1::test]
    fn live_thinking_is_timed_once() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.apply_event(thought("想"), None);
        s.apply_event(thought("再想"), None);
        assert!(matches!(&s.transcript[1], ChatItem::Thinking { started: Some(_), .. }));
        assert_eq!(s.take_thought_done(), None);
        s.apply_event(read("a"), None);
        assert!(matches!(
            &s.transcript[1],
            ChatItem::Thinking { elapsed_ms: Some(_), started: None, .. }
        ));
        // 用时只交出一次；之后再收尾（已经不在流式）不重复
        assert!(s.take_thought_done().is_some());
        s.finish_thinking();
        assert_eq!(s.take_thought_done(), None);
    }

    fn read(id: &str) -> KernelEvent {
        KernelEvent::ToolCallStarted {
            id: id.into(),
            title: format!("Read {id}.rs"),
            status: "completed".into(),
            kind: "read".into(),
            parent: None,
        }
    }

    fn bash_running(id: &str) -> KernelEvent {
        KernelEvent::ToolCallStarted {
            id: id.into(),
            title: format!("Bash {id}"),
            status: "in_progress".into(),
            kind: "execute".into(),
            parent: None,
        }
    }

    fn bash_done(id: &str) -> KernelEvent {
        KernelEvent::ToolCallUpdated {
            id: id.into(),
            title: None,
            status: Some("completed".into()),
            raw_output: Some("ok".into()),
            output: Some("ok".into()),
        }
    }

    fn thought(text: &str) -> KernelEvent {
        KernelEvent::AgentThoughtChunk { text: text.into() }
    }

    fn started(modes: &[(&str, &str)]) -> KernelEvent {
        KernelEvent::Started {
            token: 1,
            agent_name: "a".into(),
            session_id: "k1".into(),
            model: Some("m".into()),
            modes: modes
                .iter()
                .map(|(id, name)| claudesktop_core::ModeView {
                    id: (*id).into(),
                    name: (*name).into(),
                    description: None,
                })
                .collect(),
            current_mode: Some("default".into()),
            resumed: false,
        }
    }

    #[core::prelude::v1::test]
    fn new_session_default_mode_reaches_the_kernel() {
        let modes = [("default", "逐项确认"), ("auto", "自动")];
        // 设置里开着「自动」：新会话一建就把 chip 显示成「自动」，Started 后交给内核
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.default_to(MODE_AUTO_ID);
        assert_eq!(s.modes[s.permission_mode].name.as_ref(), "自动");
        s.apply_event(started(&modes), None);
        assert_eq!(s.modes[s.permission_mode].id, MODE_AUTO_ID);
        // 只在这一次生效：之后重开的（如回退）不会又改回「自动」
        assert!(s.pending_mode.is_none());
        s.choose_mode_index(0);
        s.apply_event(started(&modes), None);
        assert_eq!(s.modes[s.permission_mode].id, "default");

        // 内核不认这个模式（ACP agent）：退回它报的那个，不留下「自动」
        let mut s = Session::new(2, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.default_to(MODE_AUTO_ID);
        s.apply_event(started(&[("default", "逐项确认"), ("plan", "计划")]), None);
        assert_eq!(s.modes[s.permission_mode].id, "default");
        assert!(s.modes.iter().all(|m| m.id != MODE_AUTO_ID));

        // 内核报的当前模式不在第一位：退回的是它，不是列表第一项
        let mut s = Session::new(3, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.default_to(MODE_AUTO_ID);
        s.apply_event(started(&[("plan", "计划"), ("default", "逐项确认")]), None);
        assert_eq!(s.modes[s.permission_mode].id, "default");
    }

    fn auto_mode_settings() -> crate::settings::Settings {
        let mut settings = crate::settings::Settings::default();
        settings.builtin.current_mut().base_url = "http://127.0.0.1:9/v1".into();
        settings.builtin.current_mut().model = "test-model".into();
        settings.auto_mode.enabled = true;
        settings.usage_gateway = false;
        settings
    }

    #[core::prelude::v1::test]
    fn history_sessions_keep_their_own_mode() {
        let mut meta = meta();
        meta.agent = "builtin:test".into();
        let s = Session::from_records(1, meta, vec![Record::user("问")], &auto_mode_settings());
        assert!(s.restored && !s.ready);
        assert!(s.modes.iter().any(|m| m.id == MODE_AUTO_ID));
        assert_eq!(s.mode_id(), Some("default"));
        assert!(s.pending_mode.is_none());
    }

    #[core::prelude::v1::test]
    fn history_modes_roundtrip_and_reach_a_resumed_kernel() {
        use claudesktop_builtin::{BuiltinConfig, BuiltinKernel};
        use claudesktop_core::{SessionSpec, SessionStore};
        use std::sync::Mutex;

        let dir =
            std::env::temp_dir().join(format!("claudesktop-session-mode-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("workspace")).unwrap();
        let store = SessionStore::open(dir.join("sessions")).unwrap();
        let settings = auto_mode_settings();
        let mut config =
            BuiltinConfig::new(settings.builtin.current().provider_config(), dir.join("workspace"));
        config.auto_mode = settings.auto_mode.to_config(settings.builtin.current());
        config.memory_path = None;
        config.rules_path = None;
        config.user_instructions = None;
        config.mcp_config = None;
        config.session_titles = false;
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let kernel: Arc<dyn Kernel> = Arc::new(
            BuiltinKernel::spawn(
                config,
                Arc::new(move |event| {
                    captured.lock().unwrap().push(event.event);
                }),
            )
            .unwrap(),
        );
        for (i, mode) in
            ["auto", "default", "plan", "acceptEdits", "bypassPermissions"].into_iter().enumerate()
        {
            let (meta, mut log) =
                store.create("恢复权限模式", dir.join("workspace"), "builtin:test").unwrap();
            log.append(Record::user("继续")).unwrap();
            drop(log);
            let records = store.load(&meta.id).unwrap();
            let mut session = Session::from_records(i as u64, meta, records.clone(), &settings);
            let selected = session.modes.iter().position(|m| m.id == mode).unwrap();
            session.choose_mode_index(selected);
            store.save_meta(session.meta.as_ref().unwrap()).unwrap();
            let id = session.meta.as_ref().unwrap().id.clone();
            let saved = store.list().into_iter().find(|m| m.id == id).unwrap();
            let mut restored = Session::from_records(i as u64, saved, records.clone(), &settings);
            assert_eq!(restored.mode_id(), Some(mode));
            assert_eq!(restored.pending_mode.as_deref(), Some(mode));
            kernel
                .resume_session(
                    restored.token,
                    "previous",
                    SessionSpec::code(Some(dir.join("workspace"))),
                    &records,
                )
                .unwrap();
            let event = events
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|event| matches!(event, KernelEvent::Started { token, .. } if *token == restored.token))
                .cloned()
                .unwrap();
            restored.apply_event(event, Some(&kernel));
            assert_eq!(restored.mode_id(), Some(mode));
            assert!(restored.pending_mode.is_none());
            assert_eq!(restored.meta.as_ref().unwrap().mode.as_deref(), Some(mode));
            assert!(!restored.transcript.iter().any(|row| matches!(row, ChatItem::Note(_))));
            kernel.close_session(restored.acp_id.as_deref().unwrap());
        }
        kernel.shutdown();
        drop(kernel);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[core::prelude::v1::test]
    fn restored_modes_fall_back_when_unavailable() {
        let mut settings = auto_mode_settings();
        settings.auto_mode.enabled = false;
        let mut saved = meta();
        saved.agent = "builtin:test".into();
        saved.mode = Some("auto".into());
        let mut s = Session::from_records(1, saved.clone(), Vec::new(), &settings);
        assert!(s.modes.iter().all(|m| m.id != MODE_AUTO_ID));
        assert_eq!(s.mode_id(), Some("default"));
        s.apply_event(started(&[("default", "逐项确认"), ("plan", "计划")]), None);
        assert_eq!(s.mode_id(), Some("default"));
        assert!(s.pending_mode.is_none());
        assert_eq!(s.meta.as_ref().unwrap().mode.as_deref(), Some("default"));

        saved.agent = "agent".into();
        saved.mode = Some("agent-mode".into());
        let mut agent = Session::from_records(2, saved.clone(), Vec::new(), &auto_mode_settings());
        assert!(agent.modes.iter().all(|m| m.id != MODE_AUTO_ID));
        agent.apply_event(started(&[("default", "逐项确认"), ("agent-mode", "自定义")]), None);
        assert_eq!(agent.mode_id(), Some("agent-mode"));

        saved.kind = SessionKind::Chat;
        let chat = Session::from_records(3, saved, Vec::new(), &auto_mode_settings());
        assert!(chat.modes.is_empty());
        assert!(chat.mode_id().is_none() && chat.pending_mode.is_none());
    }

    #[core::prelude::v1::test]
    fn restored_sessions_keep_their_task_flag() {
        // 侧栏按元信息把对话分到项目区 / 任务区，重放时不能丢
        let mut with_task = meta();
        with_task.task = true;
        let s = Session::from_records(1, with_task, vec![Record::user("问")], &Default::default());
        assert!(s.task);
        let s = Session::from_records(2, meta(), vec![Record::user("问")], &Default::default());
        assert!(!s.task);
    }

    #[core::prelude::v1::test]
    fn restored_chats_hand_their_web_switch_to_the_kernel() {
        // 内核开会话时按设置的默认值；不把界面上的开关交回去，两边就可能对不上
        let mut chat = meta();
        chat.kind = SessionKind::Chat;
        chat.web = Some(false);
        let s =
            Session::from_records(1, chat.clone(), vec![Record::user("问")], &Default::default());
        assert!(!s.web);
        assert_eq!(s.pending_web, Some(false));
        // 老元信息没记：当开着，同样交给内核
        chat.web = None;
        let s = Session::from_records(2, chat, vec![Record::user("问")], &Default::default());
        assert!(s.web);
        assert_eq!(s.pending_web, Some(true));
        // Code 会话没有这个开关
        let s = Session::from_records(3, meta(), vec![Record::user("问")], &Default::default());
        assert_eq!(s.pending_web, None);
    }

    #[core::prelude::v1::test]
    fn restored_sessions_remember_undone_changes() {
        use claudesktop_core::review::HunkRange;
        let range = HunkRange { old_start: 1, old_len: 1, new_start: 1, new_len: 2 };
        let changed = |path: &str, reverted: Option<Vec<HunkRange>>| Record::FileChanged {
            path: path.into(),
            before: Some("a".into()),
            after: Some("b".into()),
            reverted,
        };
        // 最新一轮在审查页里撤回过：先记成「撤回过、没数清」，切过来时再数
        let s = Session::from_records(
            1,
            meta(),
            vec![
                Record::user("问"),
                changed("a.rs", None),
                changed("a.rs", Some(vec![range])),
                changed("b.rs", None),
            ],
            &Default::default(),
        );
        assert_eq!(s.latest_undo(), Some(TurnUndo { turn: 0, all: false, exact: false }));
        // 撤回后又全部恢复（撤回集合清空）：不算撤回过
        let s = Session::from_records(
            1,
            meta(),
            vec![
                Record::user("问"),
                changed("a.rs", Some(vec![range])),
                changed("a.rs", Some(vec![])),
            ],
            &Default::default(),
        );
        assert_eq!(s.latest_undo(), None);
        // 撤回的是上一轮：新的一轮不带
        let s = Session::from_records(
            1,
            meta(),
            vec![Record::user("问"), changed("a.rs", Some(vec![range])), Record::user("再问")],
            &Default::default(),
        );
        assert_eq!(s.latest_undo(), None);
    }

    #[core::prelude::v1::test]
    fn steps_group_and_fold() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        // 只有一步：照常一行，没有组头
        s.apply_event(read("a"), None);
        let l = s.compute_layout(ViewMode::Normal);
        assert!(l[1].body && l[1].head.is_none() && !l[1].nested);

        // 空思考不算一步；再来六步，进行中只露出最近六步（LIVE_TAIL）
        for event in
            [thought("\n\n"), read("b"), thought("想"), read("c"), read("d"), read("e"), read("f")]
        {
            s.apply_event(event, None);
        }
        let l = s.compute_layout(ViewMode::Normal);
        let head = l[1].head.expect("组头在第一步上");
        assert!(head.live && !head.open && head.end == 9);
        let shown: Vec<usize> = (1..9).filter(|&i| l[i].body).collect();
        assert_eq!(shown, [3, 4, 5, 6, 7, 8]);
        assert!(l[3].nested && l[3].tight && l[7].tight && !l[8].tight);
        // 组头那行自己没露出来，但下面紧跟着组内的步骤
        assert!(!l[1].body && l[1].tight);

        // 出了正文：组收起，只剩组头（流式 chunk 先进合批缓冲，并进正文才算出了正文）
        s.apply_event(KernelEvent::AgentMessageChunk { text: "好了".into() }, None);
        s.flush_stream();
        let l = s.compute_layout(ViewMode::Normal);
        assert!(!l[1].head.unwrap().live);
        assert!((1..9).all(|i| !l[i].body) && !l[1].tight);
        assert!(l[9].body);
        // 收起了也还记着是组里的一步（收起动画要按进度画完）；空思考和正文不算
        let members: Vec<usize> = (0..10).filter(|&i| l[i].member).collect();
        assert_eq!(members, [1, 3, 4, 5, 6, 7, 8]);

        // 点开：除了空思考全都露出来
        s.toggle_group(1);
        let l = s.compute_layout(ViewMode::Normal);
        assert_eq!((1..9).filter(|&i| l[i].body).collect::<Vec<_>>(), [1, 3, 4, 5, 6, 7, 8]);
        s.toggle_group(1);
        assert!(s.open_groups.is_empty());

        // 详细视图总是展开；摘要视图只留一行折叠的组头
        let l = s.compute_layout(ViewMode::Verbose);
        assert!(l[1].head.unwrap().open && l[8].body);
        let l = s.compute_layout(ViewMode::Summary);
        assert!(l[1].head.is_some() && !l[1].head.unwrap().open);
        assert!((1..9).all(|i| !l[i].body));
    }

    #[core::prelude::v1::test]
    fn diff_tools_and_permissions_split_groups() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.apply_event(read("a"), None);
        s.apply_event(read("b"), None);
        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "e".into(),
                title: "Edit a.rs".into(),
                status: "pending".into(),
                kind: "edit".into(),
                parent: None,
            },
            None,
        );
        // 编辑还没 diff 时算一步，和前面连成一组
        assert_eq!(s.compute_layout(ViewMode::Verbose)[1].head.unwrap().end, 4);
        s.apply_event(
            KernelEvent::ToolCallDiff {
                id: "e".into(),
                diff: DiffView::compute("a.rs", Some("x\n"), "y\n"),
            },
            None,
        );
        s.apply_event(
            KernelEvent::PermissionAuto {
                title: "Bash ls".into(),
                chosen: "总是允许".into(),
                tool: None,
            },
            None,
        );
        s.apply_event(read("c"), None);
        // 自动批准的行只在「详细」视图里画（`visible_in`），分组也按可见性算
        let l = s.compute_layout(ViewMode::Verbose);
        // 带 diff 的编辑单独成行，把前后断成两组
        assert_eq!(l[1].head.unwrap().end, 3);
        assert!(l[3].body && l[3].head.is_none());
        assert_eq!(l[4].head.unwrap().end, 6);
        assert!(matches!(s.transcript[4], ChatItem::AutoApproved { .. }));
        // 正式视图里那一行不画，也不会凭空制造一个空组
        let l = s.compute_layout(ViewMode::Normal);
        assert!(!l[4].body && l[4].head.is_none());
        assert!(l[5].body);
    }

    /// 带工具 ID 的权限请求：应答后结果标在工具行上，这一行不再画，也不把前后的步骤拆成两组；
    /// 自动批准同样标在工具行上。
    #[core::prelude::v1::test]
    fn answered_permissions_merge_into_their_tool_rows() {
        let ask = |id: u64, tool: &str| {
            ev(KernelEvent::PermissionRequest {
                id,
                title: format!("Bash {tool}"),
                options: ["allow_once", "allow_always", "reject_once"]
                    .iter()
                    .map(|k| PermissionOptionView {
                        id: k.to_string(),
                        name: format!("选 {k}"),
                        kind: k.to_string(),
                    })
                    .collect(),
                tool: Some(tool.into()),
                hunks: None,
            })
        };
        let records = vec![
            Record::user("跑一下"),
            ev(read("a")),
            ask(1, "a"),
            Record::PermissionResolved { id: 1, label: "选 allow_always".into() },
            ev(read("b")),
            ask(2, "b"),
            Record::PermissionResolved { id: 2, label: "选 reject_once".into() },
            ev(read("c")),
            ev(KernelEvent::PermissionAuto {
                title: "Bash c".into(),
                chosen: "允许".into(),
                tool: Some("c".into()),
            }),
            // 上次退出时还没应答：按取消收尾，同样并进去
            ev(read("d")),
            ask(3, "d"),
        ];
        let s = Session::from_records(7, meta(), records, &Default::default());
        let grants: Vec<Option<GrantKind>> = s
            .transcript
            .iter()
            .filter_map(|i| match i {
                ChatItem::Tool(c) => Some(c.grant.as_ref().map(|g| g.kind)),
                _ => None,
            })
            .collect();
        assert_eq!(
            grants,
            [
                Some(GrantKind::Always),
                Some(GrantKind::Denied),
                Some(GrantKind::Auto),
                Some(GrantKind::Cancelled)
            ]
        );
        assert!(!s.transcript.iter().any(|i| matches!(i, ChatItem::AutoApproved { .. })));
        assert!(s.transcript.iter().all(|i| match i {
            ChatItem::Permission { merged, .. } => *merged,
            _ => true,
        }));
        // 四个工具行连成一组（中间并掉的权限行不拆组）
        let l = s.compute_layout(ViewMode::Normal);
        let head = l.iter().find_map(|r| r.head).unwrap();
        assert_eq!(head.end, s.transcript.len() - 1);
        assert!(
            !l.iter()
                .enumerate()
                .any(|(i, r)| r.body && matches!(s.transcript[i], ChatItem::Permission { .. }))
        );
    }

    #[core::prelude::v1::test]
    fn live_small_group_starts_open_and_folds_by_click() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        s.apply_event(read("a"), None);
        s.apply_event(read("b"), None);
        s.sync_list(ViewMode::Normal);
        let head = s.layout[1].head.expect("两步就有组头");
        assert!(head.live && head.live_small && head.open);
        assert!(s.layout[1].body && s.layout[2].body);
        // 点一下收起：活跃小组走 `folded_live_groups`
        s.toggle_group(1);
        s.sync_list(ViewMode::Normal);
        assert!(!s.layout[1].body && !s.layout[2].body);
        assert!(s.open_groups.is_empty() && s.folded_live_groups.contains(&1));
        s.toggle_group(1);
        s.sync_list(ViewMode::Normal);
        assert!(s.layout[1].body && s.layout[2].body);

        // 步骤超过 LIVE_TAIL（6 步）之后回到「露出尾巴、点开看全部」
        for event in [read("c"), read("d"), read("e"), read("f"), read("g")] {
            s.apply_event(event, None);
        }
        s.sync_list(ViewMode::Normal);
        let head = s.layout[1].head.expect("组头还在");
        assert!(!head.live_small && !head.open);
        // 只藏最早一步（a），露出 b..g 这 6 步
        assert!(!s.layout[1].body && s.layout[2].body && s.layout[7].body);
    }

    /// 这一轮没有正文回复时，回合末尾（改动卡 / 用时）挂在最后一步上。
    #[core::prelude::v1::test]
    fn turn_without_reply_anchors_on_the_last_step() {
        let s = Session::from_records(
            7,
            meta(),
            vec![
                Record::user("跑一下"),
                ev(read("a")),
                ev(read("b")),
                ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            ],
            &Default::default(),
        );
        assert!(!s.is_turn_fallback_tail(1, ViewMode::Normal));
        assert!(s.is_turn_fallback_tail(2, ViewMode::Normal));
        assert_eq!(s.latest_turn_anchor(ViewMode::Normal), Some(2));

        // 有正文回复的回合仍按正文那一行算
        let s = Session::from_records(
            7,
            meta(),
            vec![
                Record::user("跑一下"),
                ev(read("a")),
                ev(KernelEvent::AgentMessageChunk { text: "好了".into() }),
                ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            ],
            &Default::default(),
        );
        assert!(!s.is_turn_fallback_tail(1, ViewMode::Normal));
        assert_eq!(s.latest_turn_anchor(ViewMode::Normal), Some(2));
    }

    #[core::prelude::v1::test]
    fn plan_pins_while_turn_runs() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        let plan = |statuses: &[&str]| KernelEvent::PlanReplaced {
            entries: statuses
                .iter()
                .map(|st| claudesktop_core::PlanEntryView {
                    id: None,
                    content: "步骤".into(),
                    priority: "medium".into(),
                    status: (*st).into(),
                })
                .collect(),
        };
        s.apply_event(plan(&["in_progress", "pending"]), None);
        s.apply_event(read("a"), None);
        s.apply_event(plan(&["completed", "in_progress"]), None);
        // 同一轮里原地替换，状态保留「进行中」
        assert_eq!(s.transcript.len(), 3);
        let ChatItem::Plan(rows) = &s.transcript[1] else { panic!("plan") };
        assert_eq!(rows[1].status, PlanStatus::InProgress);
        assert_eq!(s.pinned_plan(), Some(1));
        assert!(s.compute_layout(ViewMode::Normal)[1].compact);
        // 一轮结束：不再钉着，对话里那份完整显示
        s.busy = false;
        assert_eq!(s.pinned_plan(), None);
        assert!(!s.compute_layout(ViewMode::Normal)[1].compact);
    }

    #[core::prelude::v1::test]
    fn replay_shows_questions_and_their_answers() {
        let asked = |id: u64| {
            ev(KernelEvent::UserQuestion {
                id,
                tool: None,
                questions: vec![claudesktop_core::QuestionView {
                    question: "走哪条？".into(),
                    header: None,
                    options: vec![
                        claudesktop_core::QuestionOptionView {
                            label: "重写".into(),
                            description: None,
                            value: None,
                        },
                        claudesktop_core::QuestionOptionView {
                            label: "保留".into(),
                            description: Some("还有引用".into()),
                            value: None,
                        },
                    ],
                    ..Default::default()
                }],
            })
        };
        // 答过的：卡片留着，显示选中的项，不能再点
        let s = Session::from_records(
            7,
            meta(),
            vec![
                Record::user("改一下"),
                asked(3),
                Record::QuestionAnswered {
                    id: 3,
                    answer: claudesktop_core::QuestionAnswer::Choices { choices: vec![1] },
                },
                ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            ],
            &Default::default(),
        );
        let item = s.transcript.iter().find_map(|i| match i {
            ChatItem::Question { picks, answer, .. } => Some((picks.clone(), answer.clone())),
            _ => None,
        });
        let (picks, answer) = item.expect("提问卡片应该在");
        assert_eq!(picks, vec![Some(1)]);
        assert_eq!(answer, Some(claudesktop_core::QuestionAnswer::Choices { choices: vec![1] }));
        assert_eq!(s.pending_question(), None);

        // 上次退出时还没答的：按取消收尾，并给一张「未完成」卡片
        let s = Session::from_records(
            7,
            meta(),
            vec![Record::user("改一下"), asked(4)],
            &Default::default(),
        );
        assert_eq!(s.pending_question(), None);
        assert!(s.transcript.iter().any(|i| matches!(
            i,
            ChatItem::Question { answer: Some(claudesktop_core::QuestionAnswer::Cancelled), .. }
        )));
    }

    #[core::prelude::v1::test]
    fn question_panel_walks_questions_one_at_a_time() {
        let mut s = Session::new(1, KernelChoice::Acp("custom-1".into()), PathBuf::from("."));
        let q = |text: &str| claudesktop_core::QuestionView {
            question: text.into(),
            header: None,
            options: vec![
                claudesktop_core::QuestionOptionView {
                    label: "甲".into(),
                    description: None,
                    value: None,
                },
                claudesktop_core::QuestionOptionView {
                    label: "乙".into(),
                    description: None,
                    value: None,
                },
            ],
            ..Default::default()
        };
        s.apply_event(
            KernelEvent::UserQuestion {
                id: 9, tool: None, questions: vec![q("先问"), q("再问")]
            },
            None,
        );
        let idx = s.pending_question().expect("挂着提问");
        assert_eq!(s.question_cursor(idx), Some(0));
        // 选完第一题就停在第二题
        s.pick_question(idx, 0, 1);
        assert_eq!(s.question_cursor(idx), Some(1));
        assert!(s.question_answers(idx).is_none());
        // 点题签切回第一题：已选的内容不清
        s.set_question_cursor(idx, 0);
        assert_eq!(s.question_cursor(idx), Some(0));
        s.pick_question_key(idx, 0);
        s.pick_question_key(idx, 0);
        assert_eq!(
            s.question_answers(idx),
            Some(vec![
                claudesktop_core::QuestionResponse { selected: vec![0], custom: None },
                claudesktop_core::QuestionResponse { selected: vec![0], custom: None },
            ])
        );
        assert_eq!(s.question_cursor(idx), Some(1), "都答过了停在最后一题");
    }

    #[core::prelude::v1::test]
    fn multi_select_and_custom_answers_share_the_card() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        let q = |text: &str, multi: bool| claudesktop_core::QuestionView {
            question: text.into(),
            options: vec![
                claudesktop_core::QuestionOptionView {
                    label: "甲".into(),
                    description: None,
                    value: None,
                },
                claudesktop_core::QuestionOptionView {
                    label: "乙".into(),
                    description: None,
                    value: None,
                },
            ],
            multi_select: multi,
            ..Default::default()
        };
        s.apply_event(
            KernelEvent::UserQuestion {
                id: 11,
                tool: None,
                questions: vec![q("单选", false), q("多选", true)],
            },
            None,
        );
        let idx = s.pending_question().expect("挂着提问");
        // 单选点完前进到下一题
        s.pick_question(idx, 0, 0);
        assert_eq!(s.question_cursor(idx), Some(1));
        // 单选选中「自己说」会和预设项互斥
        s.set_question_cursor(idx, 0);
        s.toggle_custom_question(idx, 0);
        s.set_custom_question_text(idx, 0, "都不合适".into());
        assert_eq!(s.custom_answer(idx).as_deref(), Some("都不合适"));
        // 多选既勾预设项又能自己补一句，而且停在本题
        assert_eq!(s.question_cursor(idx), Some(0), "切题之后停在原题");
        s.set_question_cursor(idx, 1);
        s.pick_question(idx, 1, 0);
        assert_eq!(s.question_cursor(idx), Some(1), "多选不自动跳题");
        s.toggle_custom_question(idx, 1);
        s.set_custom_question_text(idx, 1, "再补一句".into());
        let answers = s.question_answers(idx).expect("两题都答好了");
        assert_eq!(answers[0].selected, Vec::<usize>::new());
        assert_eq!(answers[0].custom.as_deref(), Some("都不合适"));
        assert_eq!(answers[1].selected, vec![0]);
        assert_eq!(answers[1].custom.as_deref(), Some("再补一句"));
    }

    #[core::prelude::v1::test]
    fn multi_select_waits_for_explicit_submit() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        let q = |text: &str, multi: bool, id: Option<&str>| claudesktop_core::QuestionView {
            id: id.map(Into::into),
            question: text.into(),
            options: vec![
                claudesktop_core::QuestionOptionView {
                    label: "甲".into(),
                    description: None,
                    value: None,
                },
                claudesktop_core::QuestionOptionView {
                    label: "乙".into(),
                    description: None,
                    value: None,
                },
            ],
            multi_select: multi,
            ..Default::default()
        };
        s.apply_event(
            KernelEvent::UserQuestion {
                id: 12,
                tool: None,
                questions: vec![q("单选", false, None), q("多选", true, None)],
            },
            None,
        );
        let idx = s.pending_question().expect("挂着提问");
        let auto = |s: &Session, q: usize| s.transcript[idx].question_auto_submits(q);
        // 单选点完就交卷；多选得用户再点一次「提交」
        assert!(auto(&s, 0));
        assert!(!auto(&s, 1));
        // 多选勾了第一项，卡片也还不算交给内核
        s.pick_question(idx, 1, 0);
        assert!(!auto(&s, 1));
        assert_eq!(s.transcript[idx].question_answers(), None, "还有题没答完");
        // ACP 表单（question.id 有值）整张卡都要显式确认，单选也不自动交卷
        let mut form = Session::new(2, KernelChoice::Builtin, PathBuf::from("."));
        form.apply_event(
            KernelEvent::UserQuestion {
                id: 15,
                tool: None,
                questions: vec![q("字段", false, Some("field"))],
            },
            None,
        );
        let form_idx = form.pending_question().expect("挂着提问");
        assert!(!form.transcript[form_idx].question_auto_submits(0));
    }

    #[core::prelude::v1::test]
    fn custom_text_keeps_its_own_selection_when_cleared() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        let q = |text: &str, multi: bool| claudesktop_core::QuestionView {
            question: text.into(),
            options: vec![
                claudesktop_core::QuestionOptionView {
                    label: "甲".into(),
                    description: None,
                    value: None,
                },
                claudesktop_core::QuestionOptionView {
                    label: "乙".into(),
                    description: None,
                    value: None,
                },
            ],
            multi_select: multi,
            ..Default::default()
        };
        s.apply_event(
            KernelEvent::UserQuestion {
                id: 13,
                tool: None,
                questions: vec![q("单选", false), q("多选", true)],
            },
            None,
        );
        let idx = s.pending_question().expect("挂着提问");
        let flag = |s: &Session, q: usize| match &s.transcript[idx] {
            ChatItem::Question { custom_selected, .. } => custom_selected[q],
            _ => false,
        };
        // 单选：打上字就顶掉预设项，删空之后勾选还留着（不算答好，但不闪）
        s.pick_question(idx, 0, 0);
        s.set_custom_question_text(idx, 0, "我来说".into());
        assert!(flag(&s, 0));
        assert_eq!(
            match &s.transcript[idx] {
                ChatItem::Question { picks, .. } => picks[0],
                _ => Some(0),
            },
            None,
            "单选写自定义文本要顶掉预设项"
        );
        s.set_custom_question_text(idx, 0, String::new());
        assert!(flag(&s, 0), "删空不该把勾选一起取消");
        assert!(!s.transcript[idx].question_filled(0), "空文本不算答好");
        // 多选：自己说和勾上的项共存，选几个都留在答案里
        s.pick_question(idx, 1, 0);
        s.pick_question(idx, 1, 1);
        s.set_custom_question_text(idx, 1, "顺便".into());
        assert!(flag(&s, 1));
        let answers = s.transcript[idx].question_response(1).expect("多选这题答好了");
        assert_eq!(answers.selected, vec![0, 1]);
        assert_eq!(answers.custom.as_deref(), Some("顺便"));
        // 单选那题删空之后不算答好，整张卡片也就还不能提交
        assert!(s.question_answers(idx).is_none());
    }

    #[core::prelude::v1::test]
    fn replayed_answers_restore_picks_and_custom_text() {
        use claudesktop_core::{QuestionAnswer, QuestionResponse};

        let question = |text: &str, multi: bool| claudesktop_core::QuestionView {
            question: text.into(),
            options: vec![
                claudesktop_core::QuestionOptionView {
                    label: "甲".into(),
                    description: None,
                    value: None,
                },
                claudesktop_core::QuestionOptionView {
                    label: "乙".into(),
                    description: None,
                    value: None,
                },
            ],
            multi_select: multi,
            ..Default::default()
        };
        let mut records = vec![Record::user("改哪块")];
        records.push(ev(KernelEvent::UserQuestion {
            id: 14,
            tool: None,
            questions: vec![question("单选", false), question("多选", true)],
        }));
        records.push(Record::QuestionAnswered {
            id: 14,
            answer: QuestionAnswer::Answers {
                answers: vec![
                    QuestionResponse { selected: Vec::new(), custom: Some("我来说".into()) },
                    QuestionResponse { selected: vec![1], custom: None },
                ],
            },
        });
        let s = Session::from_records(1, meta(), records, &Default::default());
        let Some(ChatItem::Question {
            picks, multi_picks, custom_answers, custom_selected, ..
        }) = s.transcript.iter().find(|item| matches!(item, ChatItem::Question { .. }))
        else {
            panic!("重放之后卡片还在");
        };
        assert_eq!(picks[0], None);
        assert_eq!(multi_picks[1], vec![1]);
        assert_eq!(custom_answers[0].as_str(), "我来说");
        assert!(custom_selected[0]);
        assert!(!custom_selected[1]);
    }

    #[core::prelude::v1::test]
    fn replay_drops_rewound_turns() {
        let records = vec![
            ev(KernelEvent::AgentMessageChunk { text: "答".into() }),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::user("第二问"),
            Record::FileChanged {
                path: "a.rs".into(),
                before: None,
                after: Some("h".into()),
                reverted: None,
            },
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::Rewind { turn: 1, conversation: true, files: 1, prompt: "第二问".into() },
        ];
        let s = Session::from_records(1, meta(), records, &Default::default());
        let users = s.transcript.iter().filter(|i| matches!(i, ChatItem::User { .. })).count();
        assert_eq!(users, 1);
        assert!(matches!(
            s.transcript.last(),
            Some(ChatItem::Note(t)) if t.as_ref() == "已回退到「第二问」之前，还原了 1 个文件"
        ));
    }

    #[core::prelude::v1::test]
    fn replay_keeps_only_messages_before_the_rewound_steer() {
        let records = vec![
            Record::user("第一问"),
            ev(KernelEvent::SteerInjected { text: "保留的插话".into() }),
            ev(KernelEvent::AgentMessageChunk { text: "保留的答案".into() }),
            ev(KernelEvent::SteerInjected { text: "撤回的插话".into() }),
            ev(KernelEvent::AgentMessageChunk { text: "撤回的答案".into() }),
            Record::RewindMessage {
                turn: 2,
                conversation: true,
                files: 0,
                prompt: "撤回的插话".into(),
            },
        ];
        let s = Session::from_records(1, meta(), records, &Default::default());
        let users: Vec<_> = s
            .transcript
            .iter()
            .filter_map(|item| match item {
                ChatItem::User { text, .. } => Some(text.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["第一问", "保留的插话"]);
        let replies: Vec<_> = s
            .transcript
            .iter()
            .filter_map(|item| match item {
                ChatItem::Agent(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(replies, ["保留的答案"]);
        assert!(matches!(s.transcript.last(), Some(ChatItem::Note(text))
            if text.as_ref() == "已回退到「撤回的插话」之前"));
    }

    #[core::prelude::v1::test]
    fn replay_remembers_reverted_hunks_until_the_next_message() {
        let reviewed = Record::FileChanged {
            path: "a.rs".into(),
            before: Some("h1".into()),
            after: Some("h2".into()),
            reverted: Some(Vec::new()),
        };
        let mut records = vec![Record::user("改"), reviewed];
        assert!(
            Session::from_records(1, meta(), records.clone(), &Default::default()).review_pending
        );
        // 已经发过下一条（说明附在那条上了）
        records.push(Record::user("继续"));
        assert!(!Session::from_records(1, meta(), records, &Default::default()).review_pending);
    }

    #[core::prelude::v1::test]
    fn replay_attaches_turn_summary() {
        let records = vec![
            Record::user("q"),
            ev(KernelEvent::AgentMessageChunk { text: "a".into() }),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::Turn {
                at_ms: 1,
                model: None,
                input_tokens: 10,
                output_tokens: 2,
                elapsed_ms: Some(65_000),
                context_tokens: None,
                forked: false,
            },
        ];
        let s = Session::from_records(1, meta(), records, &Default::default());
        let summary = s.turn_summary(1).expect("回复那行有统计");
        assert_eq!(summary.elapsed_ms, Some(65_000));
        assert_eq!((summary.usage.input, summary.usage.output), (10, 2));
    }

    #[core::prelude::v1::test]
    fn replay_restores_model_label() {
        // 重开的会话在内核连上（Started）之前也显示真模型名，
        // 上下文用量才能按它查到窗口大小显示百分比
        let records = vec![
            Record::user("q"),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::Turn {
                at_ms: 1,
                model: Some("cn:deepseek-v4.1-flash".into()),
                input_tokens: 10,
                output_tokens: 2,
                elapsed_ms: None,
                context_tokens: Some(1508),
                forked: false,
            },
            Record::user("再问"),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::Turn {
                at_ms: 2,
                model: Some("other-model".into()),
                input_tokens: 5,
                output_tokens: 1,
                elapsed_ms: None,
                context_tokens: Some(2000),
                forked: false,
            },
        ];
        let s = Session::from_records(1, meta(), records, &Default::default());
        // 最后一次上报的模型胜出；早于它的照样能恢复
        assert_eq!(s.model_label.as_ref(), "other-model");
        assert_eq!(s.context_tokens, 2000);

        let first = vec![
            Record::user("q"),
            ev(KernelEvent::TurnEnded { stop_reason: "end_turn".into() }),
            Record::Turn {
                at_ms: 1,
                model: Some("cn:deepseek-v4.1-flash".into()),
                input_tokens: 10,
                output_tokens: 2,
                elapsed_ms: None,
                context_tokens: Some(1508),
                forked: false,
            },
        ];
        let s = Session::from_records(1, meta(), first, &Default::default());
        assert_eq!(s.model_label.as_ref(), "cn:deepseek-v4.1-flash");

        // 旧日志没记模型：维持「默认模型」
        let none = vec![
            Record::user("q"),
            Record::Turn {
                at_ms: 1,
                model: None,
                input_tokens: 1,
                output_tokens: 1,
                elapsed_ms: None,
                context_tokens: None,
                forked: false,
            },
        ];
        let s = Session::from_records(1, meta(), none, &Default::default());
        assert_eq!(s.model_label.as_ref(), UNKNOWN_MODEL);
    }

    fn permission_event(id: u64) -> KernelEvent {
        match permission(id) {
            Record::Event { event } => event,
            _ => unreachable!(),
        }
    }

    #[core::prelude::v1::test]
    fn attention_picks_events_worth_a_notification() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Agent(
            "## 结论\n\n**改好了**，测试 `cargo test` 全过。\n第二行".into(),
        ));
        let ended = |r: &str| KernelEvent::TurnEnded { stop_reason: r.into() };
        assert_eq!(s.attention(&ended("end_turn")).as_deref(), Some("回复完了：结论"));
        assert_eq!(s.attention(&ended("cancelled")), None);
        assert_eq!(s.attention(&permission_event(1)).as_deref(), Some("等你授权：Write a.txt"));
        assert_eq!(
            s.attention(&KernelEvent::PromptFailed { message: "HTTP 500\n详情".into() }).as_deref(),
            Some("出错了：HTTP 500")
        );
        assert_eq!(s.attention(&KernelEvent::AgentMessageChunk { text: "x".into() }), None);
        // 手动压缩那一轮不提醒；本轮没有回复时只说「回复完了」
        s.compact_turn = true;
        assert_eq!(s.attention(&ended("end_turn")), None);
        s.compact_turn = false;
        s.transcript.push(ChatItem::User {
            text: "q2".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        assert_eq!(s.attention(&ended("end_turn")).as_deref(), Some("回复完了"));
        // 长回复截断
        let long = "很长".repeat(100);
        assert!(preview_line(&long).unwrap().ends_with('…'));
        assert_eq!(preview_line(&long).unwrap().chars().count(), 81);
    }

    fn live_test_session() -> Session {
        Session::new(
            1,
            crate::settings::KernelChoice::Acp("custom-1".into()),
            std::path::PathBuf::from("."),
        )
    }

    fn live_tool(kind: &str, name: &str, phase: ToolPhase) -> ChatItem {
        ChatItem::Tool(ToolCard {
            id: None,
            kind: kind.into(),
            name: name.into(),
            arg: "arg".into(),
            result: String::new().into(),
            output: SharedString::default(),
            content: SharedString::default(),
            phase,
            diffs: Vec::new(),
            expanded: false,
            task: false,
            grant: None,
            images: Vec::new(),
        })
    }

    fn live_think(text: &str, streaming: bool) -> ChatItem {
        ChatItem::Thinking {
            text: text.into(),
            streaming,
            open: false,
            started: None,
            elapsed_ms: None,
        }
    }

    /// 预览槽跟着本轮当前状态走：思考 → 单个工具 → 并行 → 非 Working 时收起。
    #[core::prelude::v1::test]
    fn live_preview_follows_the_running_step() {
        let mut s = live_test_session();
        s.busy = true;
        // 刚发出去、还没出思考或工具
        assert_eq!(s.live_preview(ViewMode::Normal), LivePreview::None);

        // 正在流式思考
        s.transcript.push(live_think("先想一想", true));
        assert_eq!(s.live_preview(ViewMode::Normal), LivePreview::Thinking(0));
        // 详细视图里思考整段展开着，不重复预览
        assert_eq!(s.live_preview(ViewMode::Verbose), LivePreview::None);
        s.transcript[0] = live_think("想完了", false);

        // 单个简单工具：不弹（防止高频调用闪烁）
        s.transcript.push(live_tool("read", "Read", ToolPhase::Running));
        assert_eq!(s.live_preview(ViewMode::Normal), LivePreview::None);

        // 单个非简单工具：弹
        let mut s = live_test_session();
        s.busy = true;
        s.transcript.push(live_tool("execute", "Bash", ToolPhase::Running));
        assert_eq!(s.live_preview(ViewMode::Normal), LivePreview::Tool(0));
        // Summary 模式同样给
        assert_eq!(s.live_preview(ViewMode::Summary), LivePreview::Tool(0));

        // 两个以上并行：列成多行
        s.transcript.push(live_tool("fetch", "Fetch", ToolPhase::Running));
        assert_eq!(s.live_preview(ViewMode::Normal), LivePreview::ParallelTools(vec![0, 1]));

        // 等授权 / 等回答 / 回复正文时都不是 Working：这里只覆盖回合结束这一种
        s.busy = false;
        assert_eq!(s.live_preview(ViewMode::Normal), LivePreview::None);
    }

    /// 思考预览：先逐行填满 4 行，溢出后冻结 3 秒，再按慢速 / 高速两种方式整块替换。
    #[core::prelude::v1::test]
    fn live_think_pager_freezes_then_pages() {
        let mut s = live_test_session();
        s.busy = true;
        // 6 行：前 4 行上屏并标记还有更多
        let short = (0..6).map(|i| format!("第{i}行")).collect::<Vec<_>>().join("\n");
        s.transcript.push(live_think(&short, true));
        let t0 = Instant::now();
        s.sync_live_think(ViewMode::Normal, t0);
        let (lines, more) = s.live_think_block().unwrap();
        assert_eq!(lines.len(), layout::LIVE_THINK_LINES);
        assert!(more);
        assert_eq!(lines[0].as_ref(), "第0行");

        // 未满 3 秒：内容冻结不动
        s.sync_live_think(ViewMode::Normal, t0 + Duration::from_secs(1));
        assert_eq!(s.live_think_block().unwrap().0[0].as_ref(), "第0行");

        // 满 3 秒：剩余只有 2 行（≤ 4），顺延到下一块、不丢行
        s.sync_live_think(ViewMode::Normal, t0 + layout::LIVE_THINK_HOLD);
        let (lines, more) = s.live_think_block().unwrap();
        assert_eq!(lines[0].as_ref(), "第4行");
        assert!(!more);

        // 高速思考：长文中途溢出，3 秒后直接跳到最新块
        let long = (0..80).map(|i| format!("长思考第{i}行")).collect::<Vec<_>>().join("\n");
        let mut s = live_test_session();
        s.busy = true;
        s.transcript.push(live_think(&long, true));
        let t0 = Instant::now();
        s.sync_live_think(ViewMode::Normal, t0);
        let first = s.live_think_block().unwrap().0[0].clone();
        assert!(s.live_think_block().unwrap().1);
        s.sync_live_think(ViewMode::Normal, t0 + layout::LIVE_THINK_HOLD);
        let (lines, more) = s.live_think_block().unwrap();
        assert!(!more);
        assert_ne!(lines[0], first);
        assert!(lines[0].as_ref().contains("长思考第"));

        // 预览消失（例如切到正文回复）时清掉翻页器
        s.busy = false;
        s.sync_live_think(ViewMode::Normal, t0);
        assert!(s.live_think_block().is_none());
    }

    /// 折行：ASCII 记 1 列、中文记 2 列，收满 4 行就停，超长无换行段落也安全切。
    #[core::prelude::v1::test]
    fn wrap_lines_counts_columns_and_stops_at_limit() {
        let (lines, more) = layout::wrap_lines_with_offsets("abcdefghij", 4, Some(2));
        assert_eq!(lines.iter().map(|l| l.text.as_ref()).collect::<Vec<_>>(), ["abcd", "efgh"]);
        assert!(more);
        // 中文每字 2 列
        let (lines, _) = layout::wrap_lines_with_offsets("你好世界你好", 4, None);
        assert_eq!(
            lines.iter().map(|l| l.text.as_ref()).collect::<Vec<_>>(),
            ["你好", "世界", "你好"]
        );
        // 空行跳过
        let (lines, _) = layout::wrap_lines_with_offsets("\n\n实际内容\n\n", 20, None);
        assert_eq!(lines.len(), 1);
    }

    /// Summary 模式里工具行收在过程组中，但底部预览槽放行它的进度重绘；预览之外仍按原规则。
    #[core::prelude::v1::test]
    fn live_preview_lets_tool_progress_through() {
        let mut s = live_test_session();
        s.busy = true;
        s.transcript.push(live_tool("execute", "Bash", ToolPhase::Running));
        if let ChatItem::Tool(card) = &mut s.transcript[0] {
            card.id = Some("a".into());
        }
        // 底部预览槽正显示这条工具：Summary / Normal 都要刷新
        assert!(s.is_tool_output_visible("a", ViewMode::Summary));
        assert!(s.is_tool_output_visible("a", ViewMode::Normal));
        // 回合结束、预览收起后回到原规则（没展开 = 不画）
        s.busy = false;
        assert!(!s.is_tool_output_visible("a", ViewMode::Summary));
        assert!(!s.is_tool_output_visible("a", ViewMode::Normal));
    }

    /// 状态行指纹：思考冻结期间不变，翻块 / 换预览状态才变（否则虚拟列表不重测末行高度）。
    #[core::prelude::v1::test]
    fn status_row_key_tracks_the_preview() {
        let mut s = live_test_session();
        s.busy = true;
        let text = (0..6).map(|i| format!("第{i}行")).collect::<Vec<_>>().join("\n");
        s.transcript.push(live_think(&text, true));
        let t0 = Instant::now();
        s.sync_live_think(ViewMode::Normal, t0);
        let frozen = s.status_row_key(ViewMode::Normal);
        // 冻结期内指纹不变
        s.sync_live_think(ViewMode::Normal, t0 + Duration::from_secs(1));
        assert_eq!(s.status_row_key(ViewMode::Normal), frozen);
        // 满 3 秒翻到下一块：指纹变化，末行才会重测
        s.sync_live_think(ViewMode::Normal, t0 + layout::LIVE_THINK_HOLD);
        assert_ne!(s.status_row_key(ViewMode::Normal), frozen);
        // 换到别的状态（回合结束）也变
        let paged = s.status_row_key(ViewMode::Normal);
        s.busy = false;
        assert_ne!(s.status_row_key(ViewMode::Normal), paged);
    }

    /// 思考预览整块亮出：不画半截，等够 1.2 秒兜底；结束后转入 1.5 秒驻留再收起。
    #[core::prelude::v1::test]
    fn live_think_reveals_whole_blocks_then_lingers() {
        let mut s = live_test_session();
        s.busy = true;
        s.transcript.push(live_think("想\n一下", true));
        let t0 = Instant::now();
        s.sync_live_think(ViewMode::Normal, t0);
        assert!(s.live_think_block().is_none(), "没攒够不画半截字");
        s.sync_live_think(ViewMode::Normal, t0 + layout::LIVE_THINK_REVEAL_AFTER);
        assert!(s.live_think_block().is_some(), "等够 1.2 秒整块亮出");
        // 亮出后不再逐字追加：文字变长但没到 3 秒，窗口不动
        let frozen = s.live_think_block().unwrap().0[0].clone();
        if let Some(ChatItem::Thinking { text, .. }) = s.transcript.last_mut() {
            text.push_str("\n又想了想");
        }
        s.sync_live_think(ViewMode::Normal, t0 + layout::LIVE_THINK_REVEAL_AFTER);
        assert_eq!(s.live_think_block().unwrap().0[0], frozen);

        // 收尾：最后一块转成驻留，状态行继续显示
        s.finish_thinking();
        assert!(s.live_think_block().is_none());
        match s.live_preview_content(ViewMode::Normal) {
            LivePreviewContent::Thinking { lines, .. } => assert!(!lines.is_empty()),
            other => panic!("应显示思考驻留: {other:?}"),
        }
        assert!(s.status_visible());
        // 到点收起
        s.busy = false;
        s.expire_live_linger(ViewMode::Normal, Instant::now() + layout::LIVE_PREVIEW_LINGER);
        assert!(!s.has_live_linger());
        assert_eq!(s.live_preview_content(ViewMode::Normal), LivePreviewContent::None);
    }

    /// GPT 模型思考时流式标题直接进状态行扫光：拆包收到 `*` 立即落入摘要、不弹底部灰字预览盒，
    /// 普通视图不重复画「思考中…」行，结束后仍收进过程组供展开。
    #[core::prelude::v1::test]
    fn gpt_thinking_summary_drives_status_without_live_preview_box() {
        let mut s = live_test_session();
        s.model_label = "codex/gpt-6.1-sol".into();
        s.begin_turn();
        s.apply_event(KernelEvent::AgentThoughtChunk { text: "**Checking ".into() }, None);
        assert_eq!(s.live_thinking_summary(), None, "半截标题还没闭合");

        s.apply_event(KernelEvent::AgentThoughtChunk { text: "build**".into() }, None);
        assert_eq!(s.live_thinking_summary(), Some("Checking build"));
        assert_eq!(s.live_preview(ViewMode::Normal), layout::LivePreview::None);
        assert!(s.thinking_linger_snapshot().is_none());

        let normal = s.compute_layout(ViewMode::Normal);
        assert!(!normal[0].body, "普通视图流式期间不重复画上面那行思考中");
        let verbose = s.compute_layout(ViewMode::Verbose);
        assert!(verbose[0].body, "详细视图保留展开的思考块");

        s.finish_thinking();
        s.busy = false;
        assert!(s.live_thinking_summary().is_none());
        assert_eq!(s.live_preview_content(ViewMode::Normal), LivePreviewContent::None);
        let settled = s.compute_layout(ViewMode::Normal);
        assert!(settled[0].body, "思考结束后回到过程组里供展开");
    }

    /// 可预览的工具跑完在底部驻留 1.5 秒；运行中不在上面重复画，跑完立刻落进过程栏。
    #[core::prelude::v1::test]
    fn finished_tool_lingers_and_moves_up() {
        let mut s = live_test_session();
        s.busy = true;
        s.transcript.push(live_tool("execute", "Bash", ToolPhase::Running));
        if let ChatItem::Tool(card) = &mut s.transcript[0] {
            card.id = Some("a".into());
        }
        let l = s.compute_layout(ViewMode::Normal);
        assert!(!l[0].body && l[0].head.is_none(), "运行中的工具只在底部画");

        s.apply_event(
            KernelEvent::ToolCallUpdated {
                id: "a".into(),
                title: None,
                status: Some("completed".into()),
                raw_output: None,
                output: Some("done".into()),
            },
            None,
        );
        assert!(s.has_live_linger());
        assert_eq!(s.live_preview_content(ViewMode::Normal), LivePreviewContent::Tool(0));
        // 完成后立刻落进上面的过程栏
        assert!(s.compute_layout(ViewMode::Normal)[0].body);

        s.expire_live_linger(ViewMode::Normal, Instant::now() + layout::LIVE_PREVIEW_LINGER);
        assert_eq!(s.live_preview_content(ViewMode::Normal), LivePreviewContent::None);
    }

    /// 串行两条命令各自单独驻留；简单工具结束不会把旧命令翻出来。并行批等最后一条结束再整批驻留。
    #[core::prelude::v1::test]
    fn linger_tracks_only_the_tool_that_just_finished() {
        let mut s = live_test_session();
        s.busy = true;
        s.apply_event(bash_running("ls"), None);
        s.apply_event(bash_done("ls"), None);
        assert_eq!(s.live_preview_content(ViewMode::Normal), LivePreviewContent::Tool(0));

        // 第二条串行命令：驻留换成它自己，不是 [ls, test]
        s.apply_event(bash_running("test"), None);
        s.apply_event(bash_done("test"), None);
        assert_eq!(s.live_preview_content(ViewMode::Normal), LivePreviewContent::Tool(1));

        // 简单工具（Read）结束：不驻留、也不复活前面的 Bash
        s.expire_live_linger(ViewMode::Normal, Instant::now() + layout::LIVE_PREVIEW_LINGER);
        s.apply_event(read("r"), None);
        assert!(!s.has_live_linger());
        assert_eq!(s.live_preview_content(ViewMode::Normal), LivePreviewContent::None);

        // 并行两条：一条先结束不驻留，两条都结束才整批驻留
        let mut p = live_test_session();
        p.busy = true;
        p.apply_event(bash_running("a"), None);
        p.apply_event(bash_running("b"), None);
        p.apply_event(bash_done("a"), None);
        assert!(!p.has_live_linger());
        p.apply_event(bash_done("b"), None);
        assert_eq!(
            p.live_preview_content(ViewMode::Normal),
            LivePreviewContent::ParallelTools(vec![0, 1])
        );
    }

    /// 摘要模式也留一行折叠的过程记录栏头，点开能看到工具 / 搜索。
    #[core::prelude::v1::test]
    fn summary_keeps_a_collapsed_process_bar() {
        let mut s = live_test_session();
        s.transcript.push(live_tool("execute", "Bash", ToolPhase::Done));
        s.transcript.push(live_tool("search", "Search", ToolPhase::Done));
        let l = s.compute_layout(ViewMode::Summary);
        assert!(l[0].head.is_some());
        assert!(!l[0].body && !l[1].body);
        // 点开：工具行露出来
        s.toggle_group(0);
        let l = s.compute_layout(ViewMode::Summary);
        assert!(l[0].head.unwrap().open);
        assert!(l[0].body && l[1].body);
    }

    #[core::prelude::v1::test]
    fn pending_steer_makes_the_tail_visible_and_changes_its_measurement() {
        let mut s = live_test_session();
        let view = ViewMode::Normal;
        assert!(!s.status_visible());
        let empty = s.status_row_key(view);

        s.note_pending_steer("改用方案 B");
        assert!(s.status_visible());
        assert!(s.has_unseen());
        assert_ne!(s.status_row_key(view), empty);
        assert!(s.transcript.is_empty());

        s.pending_steers.front_mut().unwrap().text = "换行\n也要重测".into();
        let multiline = s.status_row_key(view);
        s.pending_steers.front_mut().unwrap().text = "改用方案 B".into();
        assert_ne!(s.status_row_key(view), multiline);
    }

    #[core::prelude::v1::test]
    fn pending_steer_keeps_the_current_reply_in_one_item_until_injected() {
        let mut s = live_test_session();
        s.transcript.push(ChatItem::User {
            text: "原始问题".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        s.apply_event(KernelEvent::AgentMessageChunk { text: "前半段".into() }, None);
        s.flush_stream();
        s.note_pending_steer("插话");
        s.apply_event(KernelEvent::AgentMessageChunk { text: "后半段".into() }, None);
        s.flush_stream();

        assert_eq!(s.transcript.len(), 2);
        assert_eq!(s.user_message_count(), 1);
        assert!(matches!(s.transcript.last(), Some(ChatItem::Agent(t)) if t == "前半段后半段"));
        assert_eq!(s.pending_steers.front().unwrap().text.as_ref(), "插话");
        let waiting = s.status_row_key(ViewMode::Normal);

        s.apply_event(KernelEvent::SteerInjected { text: "插话".into() }, None);
        assert!(s.pending_steers.is_empty());
        assert_eq!(s.user_message_count(), 2);
        assert!(matches!(s.transcript.last(), Some(ChatItem::User { text, .. }) if text == "插话"));
        assert_ne!(s.status_row_key(ViewMode::Normal), waiting);
    }

    #[core::prelude::v1::test]
    fn injected_steers_finish_thinking_and_consume_duplicate_text_one_at_a_time() {
        let mut s = live_test_session();
        s.begin_turn();
        s.apply_event(KernelEvent::AgentThoughtChunk { text: "思考中".into() }, None);
        s.flush_stream();
        assert!(s.is_streaming_thinking());
        for text in ["第一条", "第一条", "第二条"] {
            s.note_pending_steer(text);
        }
        // 历史重放或托管子会话可以收到没有本地占位的注入事件。
        for (text, remaining) in [("已有插话", 3), ("第一条", 2), ("第一条", 1), ("第二条", 0)]
        {
            s.apply_event(KernelEvent::SteerInjected { text: text.into() }, None);
            assert_eq!(s.pending_steers.len(), remaining);
            assert!(
                matches!(s.transcript.last(), Some(ChatItem::User { text: shown, .. }) if shown.as_ref() == text)
            );
        }
        assert!(matches!(s.transcript.first(), Some(ChatItem::Thinking { streaming: false, .. })));
    }

    #[core::prelude::v1::test]
    fn pending_steers_are_cleared_when_the_turn_or_kernel_ends() {
        let finish: [fn(&mut Session); 5] = [
            |s| {
                s.apply_event(
                    KernelEvent::TurnEnded { stop_reason: "max_turn_requests".into() },
                    None,
                );
            },
            |s| {
                s.apply_event(KernelEvent::PromptFailed { message: "请求失败".into() }, None);
            },
            |s| s.detach_kernel(None),
            |s| s.on_fatal("内核出错", None),
            Session::begin_turn,
        ];
        for finish in finish {
            let mut s = live_test_session();
            s.begin_turn();
            s.note_pending_steer("还没注入");
            finish(&mut s);
            assert!(s.pending_steers.is_empty());
            assert_eq!(s.user_message_count(), 0);
        }
    }

    #[core::prelude::v1::test]
    fn flush_stream_skips_standalone_whitespace_agent_chunks() {
        let mut s = live_test_session();
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        s.apply_event(read("a"), None);
        // 工具之后单独收到纯换行：不新建空白正文，也不置 stream_dirty
        s.apply_event(KernelEvent::AgentMessageChunk { text: "\n\n  ".into() }, None);
        s.flush_stream();
        assert_eq!(s.transcript.len(), 2);
        assert!(!s.take_stream_dirty());

        // 已有正文时保留段落间换行
        s.apply_event(KernelEvent::AgentMessageChunk { text: "第一段".into() }, None);
        s.flush_stream();
        assert!(s.take_stream_dirty());
        s.apply_event(KernelEvent::AgentMessageChunk { text: "\n\n".into() }, None);
        s.flush_stream();
        s.apply_event(KernelEvent::AgentMessageChunk { text: "第二段".into() }, None);
        s.flush_stream();
        assert!(matches!(s.transcript.last(), Some(ChatItem::Agent(t)) if t == "第一段\n\n第二段"));
    }

    #[core::prelude::v1::test]
    fn blank_agent_items_do_not_split_groups_or_steal_turn_end() {
        let mut s = live_test_session();
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        s.apply_event(read("a"), None);
        s.transcript.push(ChatItem::Agent("\n\n".into()));
        s.apply_event(read("b"), None);

        // 空白正文在末尾时不误判为 Replying
        s.transcript.push(ChatItem::Agent("   \n".into()));
        assert_eq!(s.activity(), Activity::Working);

        // Normal 与 Summary 下空白正文透明桥接，前后工具合成一组且保持 live
        for view in [ViewMode::Normal, ViewMode::Summary] {
            let l = s.compute_layout(view);
            assert!(l[1].head.is_some());
            assert!(l[1].head.unwrap().live);
            assert_eq!(l[1].head.unwrap().end, 5);
            assert!(!l[2].body && l[2].head.is_none());
            assert!(!l[4].body && l[4].head.is_none());
        }

        // 真实正文之后再跟一条空白正文：is_turn_end 仍在真实正文上
        s.transcript.push(ChatItem::Agent("正文".into()));
        s.transcript.push(ChatItem::Agent("\n\n".into()));
        s.busy = false;
        assert!(s.is_turn_end(5));
        assert!(!s.is_turn_end(6));
    }

    #[core::prelude::v1::test]
    fn summary_mode_groups_edits_without_flashing_and_shows_only_unpreviewed_pending_permission() {
        let mut s = live_test_session();
        s.transcript.push(ChatItem::User {
            text: "q".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        s.apply_event(read("a.rs"), None);
        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "e1".into(),
                title: "Edit b.rs".into(),
                status: "in_progress".into(),
                kind: "edit".into(),
                parent: None,
            },
            None,
        );
        s.apply_event(
            KernelEvent::ToolCallDiff {
                id: "e1".into(),
                diff: DiffView::compute("b.rs", Some("x\n"), "y\n"),
            },
            None,
        );
        s.apply_event(
            KernelEvent::PlanReplaced {
                entries: vec![claudesktop_core::PlanEntryView {
                    id: None,
                    content: "步骤一".into(),
                    priority: "medium".into(),
                    status: "in_progress".into(),
                }],
            },
            None,
        );

        // 自动放行（无待定权限）时，运行中带 diff 的 Edit 不闪出，直接收在过程组里
        let l = s.compute_layout(ViewMode::Summary);
        assert!(!l[2].body);
        let head = l[1].head.expect("过程组头");
        assert_eq!(head.end, 4);

        // 没有 hunks 预览的待定权限请求（ACP）：此时露出运行中的 Edit diff 卡片
        s.apply_event(
            KernelEvent::PermissionRequest {
                id: 1,
                title: "Edit b.rs".into(),
                options: vec![PermissionOptionView {
                    id: "allow".into(),
                    name: "允许".into(),
                    kind: "allow_once".into(),
                }],
                tool: Some("e1".into()),
                hunks: None,
            },
            None,
        );
        let l = s.compute_layout(ViewMode::Summary);
        assert!(l[2].body);

        // 带 hunks 按块预览的待定权限请求（自研内核）：Edit 不重复露出第二份 diff
        if let Some(ChatItem::Permission { hunks, .. }) = s.transcript.get_mut(4) {
            *hunks = Some(claudesktop_core::PermissionHunks { files: Vec::new() });
        }
        let l = s.compute_layout(ViewMode::Summary);
        assert!(!l[2].body);

        // 应答、Edit 完成并接上 Bash 后，整段合并进一个过程组；摘要统计到「编辑 1 次」，点开可看到 Edit
        if let Some(ChatItem::Permission { resolved, .. }) = s.transcript.get_mut(4) {
            *resolved = Some("允许".into());
        }
        s.merge_permission(4);
        s.apply_event(
            KernelEvent::ToolCallUpdated {
                id: "e1".into(),
                title: None,
                status: Some("completed".into()),
                raw_output: None,
                output: None,
            },
            None,
        );
        s.apply_event(bash_running("cargo test"), None);
        s.apply_event(bash_done("cargo test"), None);
        let l = s.compute_layout(ViewMode::Summary);
        let head = l[1].head.expect("合并后的过程组头");
        assert_eq!(head.end, 6);
        assert!(!l[2].body && !l[3].body && !l[4].body && !l[5].body);
        let (summary, _) =
            group_summary(s.transcript[1..head.end].iter().filter(|i| i.has_content()));
        assert!(summary.contains("编辑 1 次"), "实际摘要: {summary}");

        s.toggle_group(1);
        let l = s.compute_layout(ViewMode::Summary);
        assert!(l[1].body && l[1].nested);
        assert!(l[2].body && l[2].nested);
        assert!(l[5].body && l[5].nested);
    }

    #[core::prelude::v1::test]
    fn subagent_usage_accumulates_and_replays_without_double_count() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.transcript.push(ChatItem::User {
            text: "派发子任务".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        s.context_tokens = 2_500;
        s.cache_hit = Some(75);
        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "t1".into(),
                title: "调研代码".into(),
                status: "in_progress".into(),
                kind: "subagent".into(),
                parent: None,
            },
            None,
        );
        s.apply_event(
            KernelEvent::SubagentStarted {
                todo_id: None,
                task: "t1".into(),
                agent: "explore".into(),
                prompt: "找入口".into(),
            },
            None,
        );
        s.apply_event(
            KernelEvent::SubagentChunk {
                task: "t1".into(),
                text: "abcdefgh".into(),
                thought: false,
            },
            None,
        );
        assert_eq!(s.subagents["t1"].live_total_tokens(true), (2, false));
        assert_eq!(s.subagents["t1"].live_context_tokens(true), (2, false));

        s.apply_event(
            KernelEvent::UsageUpdated {
                input_tokens: 100,
                output_tokens: 40,
                reasoning_tokens: 10,
                context_tokens: 18_600,
                cache_read_tokens: 0,
                task: Some("t1".into()),
            },
            None,
        );
        assert_eq!(s.context_tokens, 2_500);
        assert_eq!(s.cache_hit, Some(75));
        assert_eq!(s.subagents["t1"].live_total_tokens(true), (140, true));
        assert_eq!(s.subagents["t1"].live_context_tokens(true), (18_600, true));

        // 下一步流式输出期间，子任务上下文在已有基准上实时递增
        s.apply_event(
            KernelEvent::SubagentChunk {
                task: "t1".into(),
                text: "12345678".into(),
                thought: false,
            },
            None,
        );
        assert_eq!(s.subagents["t1"].live_context_tokens(true), (18_602, true));

        // 压缩摘要等 context_tokens == 0 的请求不覆盖已有上下文；压缩后报出新上下文时覆盖更新
        s.apply_event(
            KernelEvent::UsageUpdated {
                input_tokens: 200,
                output_tokens: 50,
                reasoning_tokens: 0,
                context_tokens: 0,
                cache_read_tokens: 0,
                task: Some("t1".into()),
            },
            None,
        );
        assert_eq!(s.subagents["t1"].live_context_tokens(true), (18_600, true));
        s.apply_event(
            KernelEvent::UsageUpdated {
                input_tokens: 4_000,
                output_tokens: 200,
                reasoning_tokens: 0,
                context_tokens: 4_200,
                cache_read_tokens: 0,
                task: Some("t1".into()),
            },
            None,
        );
        assert_eq!(s.subagents["t1"].live_context_tokens(true), (4_200, true));
        assert_eq!(s.context_tokens, 2_500);

        // 结束事件带总用量：覆盖而不是二次累加
        s.apply_event(
            KernelEvent::SubagentFinished {
                task: "t1".into(),
                outcome: claudesktop_core::SubagentOutcome::Completed,
                reason: "end_turn".into(),
                report: Some("找到了".into()),
                input_tokens: 150,
                output_tokens: 55,
                reasoning_tokens: 15,
            },
            None,
        );
        assert_eq!(s.subagents["t1"].live_total_tokens(false), (205, true));
        assert_eq!(s.subagents["t1"].usage.reasoning, 15);

        // 从持久化记录重放时同样恢复出最终用量
        let records = vec![
            Record::user("派发子任务"),
            Record::Event {
                event: KernelEvent::ToolCallStarted {
                    id: "t1".into(),
                    title: "调研代码".into(),
                    status: "in_progress".into(),
                    kind: "subagent".into(),
                    parent: None,
                },
            },
            Record::Event {
                event: KernelEvent::SubagentStarted {
                    todo_id: None,
                    task: "t1".into(),
                    agent: "explore".into(),
                    prompt: "找入口".into(),
                },
            },
            Record::Event {
                event: KernelEvent::SubagentFinished {
                    task: "t1".into(),
                    outcome: claudesktop_core::SubagentOutcome::Completed,
                    reason: "end_turn".into(),
                    report: Some("找到了".into()),
                    input_tokens: 150,
                    output_tokens: 55,
                    reasoning_tokens: 15,
                },
            },
        ];
        let meta = SessionMeta {
            id: "s1".into(),
            title: "t".into(),
            cwd: PathBuf::from("."),
            agent: "builtin".into(),
            kernel_session_id: None,
            kernel_sessions: Vec::new(),
            created_ms: 0,
            updated_ms: 0,
            archived: false,
            task: false,
            worktree: None,
            kind: claudesktop_core::SessionKind::Code,
            web: None,
            mode: None,
            queued: Vec::new(),
            origin: None,
        };
        let replayed =
            Session::from_records(2, meta, records, &crate::settings::Settings::default());
        assert_eq!(replayed.subagents["t1"].live_total_tokens(false), (205, true));
    }

    /// 控制接口读「最近一轮回复」：只拼最后一条用户消息之后的正文段；
    /// 还没合批上屏的流式正文也要接上，思考缓冲不算。
    #[core::prelude::v1::test]
    fn latest_turn_reply_joins_agents_after_the_last_user() {
        let mut s =
            Session::of_kind(1, KernelChoice::Demo, PathBuf::from("/proj"), SessionKind::Code);
        assert_eq!(s.latest_turn_reply(), None);
        s.transcript.push(ChatItem::User {
            text: "第一问".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Agent("旧回复".into()));
        s.transcript.push(ChatItem::User {
            text: "第二问".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Agent("先查一下".into()));
        s.transcript.push(ChatItem::Agent("   ".into()));
        s.transcript.push(ChatItem::Note("中间的过程".into()));
        s.transcript.push(ChatItem::Agent("结论是好的".into()));
        assert_eq!(s.latest_turn_reply().as_deref(), Some("先查一下\n\n结论是好的"));

        // 流式正文还没刷进 transcript：接在末尾
        s.stream_pending = "正在写的半句".into();
        s.stream_pending_thought = false;
        assert_eq!(s.latest_turn_reply().as_deref(), Some("先查一下\n\n结论是好的正在写的半句"));
        // 缓冲里是思考，不算回复
        s.stream_pending = "想着呢".into();
        s.stream_pending_thought = true;
        assert_eq!(s.latest_turn_reply().as_deref(), Some("先查一下\n\n结论是好的"));
    }

    /// 最近一轮的错误优先取本轮 `Failed`，没有才回退到读历史的错误。
    #[core::prelude::v1::test]
    fn latest_turn_error_prefers_this_turn() {
        let mut s =
            Session::of_kind(1, KernelChoice::Demo, PathBuf::from("/proj"), SessionKind::Code);
        s.history_error = Some("读历史失败".into());
        assert_eq!(s.latest_turn_error().as_deref(), Some("读历史失败"));
        s.transcript.push(ChatItem::User {
            text: "问".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Failed {
            message: "本轮失败".into(),
            kind: crate::model::FailureKind::Other,
        });
        assert_eq!(s.latest_turn_error().as_deref(), Some("本轮失败"));
        // 下一轮已经开始：上一轮的失败不再算这一轮
        s.transcript.push(ChatItem::User {
            text: "再问".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        assert_eq!(s.latest_turn_error().as_deref(), Some("读历史失败"));
    }
}
