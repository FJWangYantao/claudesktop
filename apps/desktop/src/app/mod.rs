//! 应用根视图 `ChatApp`：会话管理、内核事件分发与整体布局。
//! 各区域的渲染拆在子模块里（都是 `impl ChatApp`）。

mod bgtasks_view;
pub(crate) mod body_cache;
pub(crate) mod browser_bridge;
mod catalog_view;
mod chat;
mod chat_nav;
mod chrome;
mod companion;
mod complete_view;
mod composer;
mod content;
mod control;
mod gauge;
mod git_branch;
#[cfg(feature = "headless-screenshot")]
mod hibernate_bench;
mod history;
pub(crate) mod home_backdrop;
pub(crate) mod hub;
mod image_cache;
pub(crate) mod keys;
mod mascot;
pub mod math;
mod mcp_view;
mod memory_view;
mod menu;
mod model_picker;
mod motion;
mod notify;
mod overview;
mod palette;
pub(crate) mod pane;
mod plugin_versions;
mod plugins_view;
pub(crate) mod prism_rim;
mod project_view;
mod raw_request;
pub(crate) mod remote_image;
mod requests_view;
mod review;
mod rewind;
mod right_panel;
pub(crate) mod ripple;
mod search;
mod settings_kit;
mod settings_view;
mod shortcuts;
mod sidebar;
mod sidebar_cards;
mod status;
mod subagent_view;
mod suggest;
#[cfg(windows)]
mod tray;
mod usage_view;
mod widgets;
mod worktree;
mod worktree_setup;

use crate::demo::*;
use crate::model::*;
use crate::parallel_trace;
use crate::session::*;
use crate::settings::*;
use crate::theme::rgb;
use crate::theme::*;
use crate::usage::{self, TurnStat};
use claudesktop_builtin::BuiltinKernel;
use claudesktop_core::{
    AcpKernel, AcpKernelConfig, EventSink, Kernel, KernelEvent, PromptImage, Record, RoutedEvent,
    SessionKind, SessionMeta, SessionOrigin, SessionSpec, SessionStore, UserPrompt,
};
use content::ContentView;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedSender;
#[cfg(feature = "headless-screenshot")]
use gpui_kit::component::input::Position;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use right_panel::{PanelResize, RightPanelState};
use settings_view::SettingsForm;
use sidebar::{SharedSpots, SidebarSpinners, SidebarView};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const AGENT_IDLE_RECLAIM: Duration = Duration::from_secs(10 * 60);
/// 冷会话回收：温会话（`last_touch` 最新的几个）保住不动，其余按预算收。
/// 温会话个数和显示缓存预算是初始提案（见「轻量化」计划 C 节），按实测调。
const WARM_SESSIONS: usize = 2;
const SESSION_CACHE_BUDGET: usize = 32 * 1024 * 1024;
const KERNEL_EVENT_BUDGET: Duration = Duration::from_millis(4);

type KernelDelivery = (String, u64, RoutedEvent, parallel_trace::Stamp);

/// 压测钩子：`CLAUDESKTOP_STRESS_SESSIONS` 的逐会话激活状态机。
/// 每秒 tick 推进一步：未加载的激活一下、加载中的等下一秒、已加载的推进到下一个。
/// 跑完 `rounds` 轮后等 70 秒（两个回收周期）再退出，看冷态稳态。
struct SessionStress {
    ids: Vec<usize>,
    round: usize,
    next: usize,
    rounds: usize,
    done_at: Option<Instant>,
}

impl SessionStress {
    /// 返回 true = 可以收尾退出了。
    fn step(&mut self, app: &mut ChatApp, cx: &mut Context<ChatApp>) -> bool {
        if let Some(done_at) = self.done_at {
            return done_at.elapsed() >= Duration::from_secs(70);
        }
        if self.next >= self.ids.len() {
            self.round += 1;
            if self.round >= self.rounds {
                self.done_at = Some(Instant::now());
                return false;
            }
            self.next = 0;
        }
        let idx = self.ids[self.next];
        let s = &app.sessions[idx];
        if s.history_loading {
            return false;
        }
        if !s.history_loaded {
            app.activate_session(idx, cx);
            return false;
        }
        self.next += 1;
        false
    }
}

/// 展开着的工具输出滚动区（窗口坐标 + 句柄），供滚轮判定用（见 `chat.rs` 的 `scroll_tool_output`）
type ToolScrollRegions = std::rc::Rc<std::cell::RefCell<Vec<(Bounds<Pixels>, ScrollHandle)>>>;

/// `ChildSessionCreated` 里界面建只读会话要用的字段
struct ManagedChildCreated {
    child_session_id: String,
    call_id: String,
    title: String,
    agent: String,
    prompt: String,
    cwd: PathBuf,
    model: String,
    worktree: Option<claudesktop_core::WorktreeMeta>,
}

pub struct ChatApp {
    /// 跨窗口共享的那一层（活跃会话、会话摘要、设置、浮层开合；见 hub.rs）
    pub(crate) hub: Entity<hub::WorkspaceHub>,
    /// 工作区的自由分屏底座（见 pane/mod.rs）
    pub(crate) dock: Entity<gpui_base::dock::DockArea>,
    /// dock 的皮肤；Tab 拖拽要把「哪个面板在拖」反手告诉 dock，所以这里留一份
    dock_skin: std::rc::Rc<pane::skin::ClaudesktopDockSkin>,
    /// 布局写盘的防抖任务（拖分割条时每帧都会 LayoutChanged）
    layout_save: Option<Task<()>>,
    /// 已经弹出的独立窗（面板跨窗迁移的账本，见 pane/popout.rs）
    popouts: Vec<pane::popout::PopoutEntry>,
    /// 改动 Pane 的行内批注草稿（按会话令牌归属，见 right_panel.rs）
    pub(crate) comments: right_panel::CommentDraft,
    /// 待随下一条消息注入的批注说明（会话令牌, `<user-review>` 块）：
    /// 气泡里只显示一句摘要，说明在发送时拼进真正发出去的文本
    diff_comment_note: Option<(u64, String)>,
    /// 多对话 Pane：每块不聚焦时的输入草稿（按会话令牌；同一时刻只有一块挂着真输入框）
    chat_drafts: std::collections::HashMap<u64, pane::workspace::ChatDraft>,
    /// 现在挂着真输入框的是哪一块（按会话令牌）
    focused_chat: Option<u64>,
    /// 已经打开的对话 Pane（同一个会话最多一块：`Session::list` 只有一份）
    chat_panes: Vec<WeakEntity<pane::chat_pane::ChatPane>>,
    /// 侧问 Pane 的内容区正在画（只画对话流，跳过首页 / 设置 / 审查 / 子任务详情）。
    /// 由 `ContentView::render` 按它自己那份 `side_chat` 置位，画完还原
    side_chat_render: bool,
    /// 开着的侧问：影子会话令牌 → Pane
    side_chats: std::collections::HashMap<u64, WeakEntity<pane::side_chat_pane::SideChatPane>>,
    /// 影子会话令牌 → 它是从哪个主会话问出来的（拼上下文快照用）
    side_chat_sources: std::collections::HashMap<u64, u64>,
    input: Entity<TextareaState>,
    /// 输入框待发送的图片附件（粘贴 / 选择文件加入，随下一条消息一起发出）
    pub(crate) pending: Vec<PendingImage>,
    /// 聊天会话待发送的文本附件（内容内联进消息，代码会话不用这个；见 `crates/core/src/attach.rs`）
    pub(crate) pending_files: Vec<claudesktop_core::attach::TextAttachment>,
    /// 正从系统往会话区拖文件（盖一层「松开添加」的提示，见 `composer.rs` 的 `render_drop_hint`）
    file_drag: bool,
    /// 内核会话（可多个）；至少有一个，`active` 始终有效
    sessions: Vec<Session>,
    active: usize,
    next_token: u64,
    /// 会话持久化；None = 不落盘（演示回放模式或数据目录不可用）
    store: Option<SessionStore>,
    /// 默认工作目录（新会话用）
    cwd: PathBuf,
    /// 当前项目名（取工作目录名），侧栏分组名用
    project_name: SharedString,
    /// 顶盖分支菜单的缓存（只在菜单打开时后台刷新）
    git_branches: Vec<String>,
    git_branches_cwd: Option<PathBuf>,
    git_branches_loading: bool,
    git_switching: bool,
    overview_tab: usize, // 0 概览 / 1 模型 / 2 请求
    /// 首页「请求」页签：读到的用量网关日志、筛选、点开的轮
    requests_view: requests_view::RequestsView,
    overview_range: usize, // 0 全部 / 1 30 天 / 2 7 天
    /// 用量页的状态（筛选在 `requests_view` 上）
    usage_page: usage_view::UsagePage,
    sidebar_open: bool,
    /// 侧栏会话按最近活动排序（否则按打开顺序）
    sessions_by_activity: bool,
    /// 侧栏里正在重命名的会话（令牌）
    renaming: Option<u64>,
    rename_input: Entity<InputState>,
    /// 重命名框真正拿到过焦点（之后失焦才算提交；刚打开时的失焦事件不算）
    rename_focused: bool,
    /// 提问面板「自己说」那一行的行内输入框（整个应用只建一次，切换题号时换文本）
    question_input: Entity<InputState>,
    /// 行内输入框当前装的是哪一题的草稿（会话令牌 + 提问 id + 题号；换题时按它重置，
    /// 避免带上上一题的残字，也避免两个会话同号提问互相串稿）
    question_input_for: std::cell::Cell<Option<(u64, u64, usize)>>,
    /// 输入框的 `/指令`、`@文件` 补全（见 `complete_view.rs`）
    completion: complete_view::CompletionState,
    /// 输入历史（发出去的消息，输入框里上下键回溯，见 `history.rs`）
    history: history::InputHistory,
    /// 侧栏里等待确认删除的会话（令牌）
    confirm_delete: Option<u64>,
    /// 侧栏里等待确认移除的项目目录（组头原地换成确认条）
    confirm_remove_project: Option<PathBuf>,
    /// 内核槽，按 [`KernelChoice::key`] 找：用到时才启动，可以同时在线，会话各自绑定一个
    kernels: Vec<(String, KernelSlot)>,
    /// 事件从哪条内核来（内核 key：`builtin` / `demo` / `acp:<档案 ID>`）
    ev_tx: UnboundedSender<KernelDelivery>,
    /// 环境变量给的 ACP 基础配置（工作目录、调试开关）
    acp_base: AcpKernelConfig,
    /// 生效中的设置（启动时已合并环境变量）
    settings: Settings,
    /// 最近一次从窗口读到的系统深浅色（控制接口切 `appearance: "system"` 时不用窗口句柄也能生效）
    system_dark: bool,
    /// 设置修订号：设置一变就 +1，hub 的投影据此判断要不要重建（见 hub.rs）
    settings_rev: u64,
    /// 已经发布给 hub 的修订号
    hub_settings_published: u64,
    settings_path: Option<PathBuf>,
    settings_open: bool,
    /// 设置页的焦点锚（设置页没有输入框可以兜底，快捷键靠它留在 `ChatApp` 键上下文里）
    settings_focus: FocusHandle,
    /// 下拉菜单打开时的焦点（同一时间只开一个菜单，共用；见 menu.rs）
    pub(crate) menu_focus: FocusHandle,
    settings_form: SettingsForm,
    /// 正在后台获取模型列表
    fetching_models: bool,
    /// 本次启动已为上下文窗口大小悄悄取过一次模型列表（见 `probe_context_window`）
    context_probed: bool,
    /// 刚点了「复制」的地方（会话令牌, 记录下标, 代码块在 Markdown 里的起点；整条消息为 None），
    /// 1.5 秒内按钮显示「已复制」
    copied: Option<(u64, usize, Option<usize>)>,
    /// 点「复制」的时刻（对勾的入场动画）
    copied_at: Option<Instant>,
    /// 已经为哪个驻留截止时刻排过一次准点收起（避免同一条驻留重复排定时器）
    linger_timer: Option<Instant>,
    /// 鼠标停在对话里第几条消息上（当前会话；消息下方的操作按钮淡入淡出）
    hovered_msg: Option<usize>,
    /// 滚动进行中的截止时刻：这期间悬停变化不再单独通知内容区（每帧本来就在重画）
    scrolling_until: Option<Instant>,
    hover_settle_task: Option<Task<()>>,
    transcript_scrolling: bool,
    /// 「回到底部」的平滑滚动进行中（见 `chat.rs` 的 `step_jump_to_bottom`）
    jump: Option<motion::JumpAnim>,
    /// 离开左侧跳转短条后的防抖收起任务
    rail_close_task: Option<Task<()>>,
    /// 所有会话的每轮统计（首页用量概览）
    usage: Vec<TurnStat>,
    usage_index_generation: u64,
    usage_indexing: bool,
    /// 压测钩子：每次 render 的时刻（None = 不记录）
    pub(crate) frame_log: Option<Vec<std::time::Instant>>,
    /// 压测钩子：每帧从 render 开始到整棵树画完用了多少毫秒（只在记 `frame_log` 时记）
    frame_work: std::rc::Rc<std::cell::RefCell<Vec<f64>>>,
    /// 对话里展开着的工具输出滚动区（窗口坐标 + 句柄）：指针在上面时滚轮先滚它，
    /// 别被对话列表的滚轮捕获层整段截走（见 `content.rs`）
    tool_scroll_regions: ToolScrollRegions,
    /// 压测钩子：`CLAUDESKTOP_STRESS_SESSIONS` 的逐会话激活状态机（每秒 tick 推进一步）
    session_stress: Option<SessionStress>,
    /// 窗口在前台：激活且没最小化（不在前台时才发系统通知，见 `notify.rs`）
    window_active: bool,
    /// 发出去还没撤的系统通知标签（回到窗口时撤掉）
    notified: Vec<SharedString>,
    /// 本窗口（推应用内提示用，见 `toast`）
    window_handle: AnyWindowHandle,
    /// 设置页的字号滑杆（拖动时即时生效）
    pub(crate) font_slider: Entity<SliderState>,
    /// 系统「动画效果」的最近一次读数（gpui-base 写进减少动态效果开关的值，见 `apply_motion_pref`）
    system_reduce_motion: bool,
    /// 侧栏的缓存 view 与它上次画时的指纹（见 `sidebar.rs` 的 `sync_sidebar`）
    sidebar_view: Entity<SidebarView>,
    sidebar_key: u64,
    /// 侧栏里运行中会话的转圈位置（侧栏记、叠在上面的 `SidebarSpinners` 画，见 `sidebar.rs`）
    sidebar_spinners: SharedSpots,
    sidebar_spinners_view: Entity<SidebarSpinners>,
    /// 内容区祖先注入的图片解码缓存（分类账与回收预算见 `image_cache.rs`）
    image_cache: Entity<image_cache::DecodedImageCache>,
    /// 输入框上方的内容区（缓存 view，`ChatApp` 每次通知都让它重画，见 `content.rs`）
    content_view: Entity<ContentView>,
    /// 输入框外沿用棱镜描边跟着指针（见 prism_rim.rs 文件头：只通知它自己）
    rim_view: Entity<prism_rim::ComposerRimView>,
    /// 根视图写、描边 view 读的指针位置
    rim_pointer: std::rc::Rc<std::cell::RefCell<prism_rim::RimPointer>>,
    /// 首页背景（地平线极光 + ASCII 波动字阵）的状态，根视图与背景 view 共享
    home_backdrop: std::rc::Rc<std::cell::RefCell<home_backdrop::HomeBackdrop>>,
    home_backdrop_view: Entity<home_backdrop::HomeBackdropView>,
    /// 上一次因指针移动通知首页背景的时刻（16ms 节流，见 `track_home_pointer`）
    home_pointer_at: Option<Instant>,
    /// 首页滚动区内容的定宽（见 `MeasuredWidth`）
    home_w: widgets::MeasuredWidth,
    /// 输入框卡片上沿在窗口里的位置（补全面板按它限高，见 `MeasuredTop`）
    composer_top: widgets::MeasuredTop,
    /// 首页整页的滚动位置（「请求」页签据此只排视口附近的几轮）
    home_scroll: ScrollHandle,
    /// 子任务详情页的虚拟列表、滚动跟随与追加指令输入框（滚动机制对齐主页面）
    task_view: subagent_view::TaskViewState,
    /// 设置页右侧内容（和用量页）的滚动位置（用量页的请求明细同样只排视口附近的几轮）
    settings_scroll: ScrollHandle,
    /// 设置页外层和模型清单的滚轮平滑目标
    settings_wheel: Option<WheelScroll>,
    model_wheel: Option<WheelScroll>,
    /// 侧栏用户拖拽宽度相对默认值的增量（rem）
    sidebar_width_delta: f32,
    /// 右侧文件 / Diff 辅助面板
    right_panel: RightPanelState,
    /// 正在拖拽调整左 / 右侧面板宽度
    panel_resizing: Option<PanelResize>,
    /// 侧栏会话列表的滚动位置（底部渐隐跟手，见 `ScrollEdge`）
    sidebar_scroll: ScrollHandle,
    /// macOS 红绿灯上次按哪个根字号摆的（字号变了才重摆，见 `chrome::traffic_light_origin`）
    #[cfg(target_os = "macos")]
    traffic_lights_rem: Option<Pixels>,
    /// 鼠标停在侧栏哪个会话上（令牌；行右侧的操作按钮淡入淡出）
    sidebar_hover: Option<u64>,
    /// 侧栏只列哪些会话（全部 / 进行中 / 待查看）
    sidebar_filter: sidebar::SidebarFilter,
    /// 侧栏里点了「显示其余 N 个」的组。重启回到预览高度。
    sidebar_expanded: std::collections::HashSet<String>,
    sidebar_archive_open: bool,
    /// 每次手动调整组顺序递增，滚动和内容高度变化不触发换位动画。
    sidebar_order_revision: usize,
    sidebar_expanded_children: std::collections::BTreeSet<u64>,
    overview_order_revision: usize,
    overview_expanded: std::collections::HashSet<&'static str>,
    /// 插件目录里的全部插件（启动时和设置页「重新扫描」时读；启用哪些见 `enabled_plugins`）
    plugins: Vec<claudesktop_core::Plugin>,
    /// 插件页的安装框和进行中的 git 操作
    plugins_form: plugins_view::PluginsForm,
    /// 插件卡片上版本菜单的状态（读到的 tag 列表、正在换到哪一版）
    plugin_versions: plugin_versions::VersionForm,
    mcp_form: mcp_view::McpForm,
    /// 设置页「记忆」：看哪一栏、搜索、读到的两份记忆条目
    memory_form: memory_view::MemoryForm,
    /// 内核提炼出来的「待确认」记忆（收下才落盘；只在内存里，重启就没了）
    memory_candidates: memory_view::MemoryCandidates,
    /// 设置页「项目」：项目根、表单值、读文件时的问题
    project_form: project_view::ProjectForm,
    /// 输入框当前的占位文字（首页是建议的提示词，见 `overview.rs` 的 `sync_placeholder`）
    placeholder: SharedString,
    /// 「回退到这里」浮层开着时算好的预览（打开时算一次，见 rewind.rs）
    rewind: Option<rewind::RewindPreview>,
    /// 浮层里「冲突的文件也覆盖」勾上了
    rewind_overwrite: bool,
    /// 审查页（最新一轮的逐块撤回，见 review.rs）：打开时算好；None = 没开
    review: Option<review::ReviewPage>,
    review_scroll: ScrollHandle,
    /// 命令面板里按正文搜到的消息（查询变了才重搜，见 search.rs）
    palette_hits: Vec<search::MessageHit>,
    /// 磁盘上搜到的命中（更早的会话，没载入内存；见 `search::scan_history`）
    palette_history: Vec<search::HistoryHitState>,
    /// 上一次（已排上节拍的）搜索关键词，小写、去过首尾空白
    palette_query: String,
    /// 面板每关 / 开一次 +1：排在节拍里的搜索回来时靠它判断结果是否已经过期
    palette_generation: u64,
    /// 待执行的那次搜索（防抖用的定时任务，见 `ChatApp::search_palette`）
    palette_timer: Option<Task<()>>,
    /// 刚从搜索结果跳过去的消息：(会话令牌, 行号, 跳过去的时刻)，那一行闪一下底色
    flash: Option<(u64, usize, Instant)>,
    /// 输入框的 Tab 补全（模型猜的下文，灰字画在光标后面；见 suggest.rs）
    suggestion: suggest::SuggestionState,
    /// 一轮结束后猜的「下一句」（淡色画在空输入框里，按 Tab 填入；见 suggest.rs）
    next_suggestion: suggest::NextSuggestion,
    /// 每个空间上次看的是哪个会话（[0] 代码 / [1] 聊天；按 `Session::token` 记，
    /// 删会话不会错位）。切空间时回到它，见 `ChatApp::switch_space`
    last_active: [Option<u64>; 2],
    /// 最近写过的会话 ID（顺序同 `last_active`）。空白页没有 ID，沿用上一个已保存会话。
    last_opened: [Option<String>; 2],
    /// 已启动内核的后台任务快照（停靠条 / 顶栏胶囊 / 侧栏微标共用的界面状态）
    pub(crate) bg: bgtasks_view::BgTasksUi,
    /// 停靠条里那个只重画自己的转圈
    /// magpie 网关 sidecar（设置页「magpie 网关」启动的 `magpie serve`）。
    /// Windows 上退出有 `kill_children_on_exit` 的 job object 兜底，这里再显式收一次，
    /// 其他平台的进程守卫是空操作，全靠这里
    magpie_child: Option<std::process::Child>,
    /// 本地控制接口（默认关，见 `app/control.rs`）：开着才有句柄
    control_server: Option<crate::control::ControlServerHandle>,
    /// `wait=true` 还没回话的控制请求
    control_waiters: Vec<control::ControlWaiter>,
    control_waiter_seq: u64,
    /// 控制接口启动失败的原因（设置页那一行显示）
    control_error: Option<String>,
    /// 内置浏览器桥接（连接内核工作线程与右侧 `BrowserPane`）
    pub(crate) browser_bridge: Arc<browser_bridge::DesktopBrowserBridge>,
    /// 当前打开的内置浏览器 Pane（如果存在）
    pub(crate) browser_pane: Option<WeakEntity<pane::browser_pane::BrowserPane>>,
}

/// 一种内核的运行状态。
#[derive(Default)]
pub(crate) struct KernelSlot {
    builtin: std::sync::Weak<BuiltinKernel>,
    /// None = 演示回放、还没启动或启动失败
    kernel: Option<Arc<dyn Kernel>>,
    /// 启动过（失败也算；改了设置才会重试）
    started: bool,
    /// 代号：每次（重新）启动 +1，事件带着代号回来，不是当前代号的丢弃
    generation: u64,
    /// 与内核的连接已建立（可以创建会话）
    ready: bool,
    error: bool,
    status: SharedString,
    /// 内核报的致命错误原文（起不来、agent 退出）；重新启动或连上后清掉
    fatal: Option<String>,
    /// 内核标识（写进会话元信息，续接时比对）
    agent_cmd: String,
    /// MCP 服务器的状态（只有自研内核有；设置页「MCP」显示）
    mcp: Vec<claudesktop_core::McpServerView>,
    /// 后台命令（只有自研内核有；会话顶栏显示运行中的）
    tasks: Vec<claudesktop_core::BackgroundTaskView>,
    /// 最近一次用户操作或内核事件；只用于外部 agent 的空闲回收
    last_used: Option<Instant>,
}

impl Drop for ChatApp {
    fn drop(&mut self) {
        // 先停控制接口：等待中的请求当场收尾，不在窗口消失后继续挂着
        self.fail_control_waiters(503, "应用正在退出");
        drop(self.control_server.take());
        for slot in &self.kernels {
            if let Some(kernel) = &slot.1.kernel {
                kernel.shutdown();
            }
        }
        if let Some(mut child) = self.magpie_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn startup_candidate(meta: &SessionMeta, kind: SessionKind) -> bool {
    meta.kind == kind
        && !meta.archived
        && !meta.origin.as_ref().is_some_and(|origin| origin.managed)
}

/// `metas` 按最近活动倒序；升级旧版或找不到保存的 ID 时，选当前空间最近的会话。
fn startup_session(metas: &[SessionMeta], kind: SessionKind, saved: Option<&str>) -> Option<usize> {
    let mut candidates = metas.iter().enumerate().filter(|(_, meta)| startup_candidate(meta, kind));
    let first = candidates.next()?;
    if let Some(saved) = saved
        && saved != first.1.id
        && let Some((idx, _)) = candidates.find(|(_, meta)| meta.id == saved)
    {
        return Some(idx);
    }
    Some(first.0)
}

/// 从聊天复制到 Code 会话时只抄这些记录：对话本身。
/// 文件改动 / 检查点 / 回退不抄（新会话的目录里没有那些文件，抄过去回退会乱）。
fn copyable(record: &Record) -> bool {
    matches!(
        record,
        Record::User { .. }
            | Record::Event { .. }
            | Record::PermissionResolved { .. }
            | Record::QuestionAnswered { .. }
            | Record::Turn { .. }
            | Record::Thought { .. }
    )
}

/// 把一张图片附件拷进会话 `id` 的资产目录，返回新路径；原文件已经不在了返回 None。
fn copy_image(store: &SessionStore, id: &str, path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");
    let copied = store.save_image(id, ext, &bytes).ok()?;
    Some(copied.to_string_lossy().into_owned())
}

fn fork_title(title: &str) -> String {
    let base = title.trim_end_matches("（分支）");
    format!("{base}（分支）")
}

/// 分叉会话时保留对话、工具、思考、权限 / 提问应答、轮次统计与已加载工具清单；
/// 文件改动 / 检查点 / 回退与目标进度不抄，避免新会话继承父会话的回退点或误入目标恢复。
fn fork_copyable(record: &Record) -> bool {
    match record {
        Record::User { .. }
        | Record::PermissionResolved { .. }
        | Record::QuestionAnswered { .. }
        | Record::Turn { .. }
        | Record::Thought { .. }
        | Record::ToolLoadout { .. } => true,
        Record::Event { event } => !matches!(
            event,
            KernelEvent::GoalChanged { .. } | KernelEvent::GoalEvidenceUpdated { .. }
        ),
        Record::FileChanged { .. } | Record::Rewind { .. } | Record::RewindMessage { .. } => false,
    }
}

fn transform_fork_record(
    record: Record,
    mut copy_attachment: impl FnMut(&str) -> Option<String>,
) -> Record {
    match record {
        Record::User { text, images, sent } => Record::User {
            text,
            images: images.iter().filter_map(|p| copy_attachment(p)).collect(),
            sent,
        },
        Record::Turn {
            at_ms,
            model,
            input_tokens,
            output_tokens,
            elapsed_ms,
            context_tokens,
            ..
        } => Record::Turn {
            at_ms,
            model,
            input_tokens,
            output_tokens,
            elapsed_ms,
            context_tokens,
            forked: true,
        },
        other => other,
    }
}

impl ChatApp {
    /// 会话令牌 → 下标（找不到就是那个会话已经关了）。
    pub(crate) fn index_of_token(&self, token: u64) -> Option<usize> {
        self.sessions.iter().position(|session| session.token == token)
    }

    /// 在「把 `active` 临时切到 `token` 所指的会话」的前提下跑一段渲染。
    ///
    /// 这是多 `ChatPane` 的地基：几百处 `self.session()` 都读 `self.active`，
    /// 与其全部改成显式按 token 取数，不如在**画某一块 pane 的那一段**里把 `active` 指过去，
    /// 画完还原。前提是同一块 pane 一帧里只处理一个会话（见 `ChatPane`）。
    ///
    /// 注意：只有**同步栈内**的取数能看见这个切换。`ContentView` 是独立实体、渲染时机在
    /// 后面，所以它自己也存了 token，在它的 `render` 里再包一次（见 `content.rs`）。
    pub(crate) fn with_active<R>(&mut self, token: u64, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(target) = self.index_of_token(token) else {
            // 会话已经没了（关了 / 归档）：让调用方按当前 active 画，别 panic
            return f(self);
        };
        let previous = self.active;
        self.active = target;
        let out = f(self);
        // 渲染期间可能又切了会话（比如点了侧栏），以那次为准，不硬盖回去
        if self.active == target {
            self.active = previous;
        }
        out
    }

    /// 按槽的 key 找（只读）。
    pub(crate) fn slot(&self, key: &str) -> Option<&KernelSlot> {
        self.kernels.iter().find(|(k, _)| k == key).map(|(_, s)| s)
    }

    /// 按槽的 key 找（可改）。
    pub(crate) fn slot_mut(&mut self, key: &str) -> Option<&mut KernelSlot> {
        self.kernels.iter_mut().find(|(k, _)| k == key).map(|(_, s)| s)
    }

    /// 找不到就补一个空槽（懒启动的入口）。
    fn slot_entry(&mut self, key: &str) -> &mut KernelSlot {
        if !self.kernels.iter().any(|(k, _)| k == key) {
            self.kernels.push((key.to_string(), KernelSlot::default()));
        }
        self.slot_mut(key).expect("刚补过")
    }

    pub(crate) fn kernel_of(&self, kind: &KernelChoice) -> Option<Arc<dyn Kernel>> {
        self.kernel_by_key(&kind.key())
    }

    pub(crate) fn kernel_by_key(&self, key: &str) -> Option<Arc<dyn Kernel>> {
        self.slot(key).and_then(|s| s.kernel.clone())
    }

    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // 多行、至少两行高、随内容长高（最多 10 行后出滚动条）；回车发送，Shift+回车换行
        let input =
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 10).submit_on_enter(true));

        cx.subscribe_in(
            &input,
            window,
            |this: &mut ChatApp,
             _entity: &Entity<TextareaState>,
             event: &InputEvent,
             window: &mut Window,
             cx: &mut Context<ChatApp>| {
                match event {
                    // Shift+回车已由输入框插入换行，同样会发这个事件，要排除
                    InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                    InputEvent::PressEnter { .. } => {}
                    // 打字时刷新 `/`、`@` 补全。只重画输入区，不碰对话（见 content.rs）
                    InputEvent::Change => {
                        #[cfg(feature = "parallel-trace")]
                        let draw_probe =
                            parallel_trace::input_changed(|| this.input.read(cx).value());
                        // 用户改了内容：退出历史回溯，别让下一条历史把新写的字冲掉
                        this.history.touch();
                        if !this.input.read(cx).value().is_empty() {
                            let active = this.active;
                            this.sessions[active].steering = None;
                        }
                        this.update_completion(cx);
                        // 停顿一下就猜一句下文（见 suggest.rs）
                        this.schedule_suggestion(cx);
                        this.refresh_composer(cx);
                        #[cfg(feature = "parallel-trace")]
                        if draw_probe {
                            cx.spawn_in(window, async move |_, cx| {
                                let _ = cx.update(|window, cx| {
                                    let _trace = parallel_trace::span("headless_draw", "input");
                                    window.draw(cx).clear(cx);
                                    parallel_trace::input_drawn();
                                });
                            })
                            .detach();
                        }
                    }
                    // 发送按钮随输入框空 / 非空换样式；输入框卡片随聚焦换边框
                    InputEvent::Focus | InputEvent::Blur => this.refresh_composer(cx),
                }
            },
        )
        .detach();
        // 快捷键挂在根视图的键上下文上，要求焦点在界面里：启动时给输入框，
        // 聚焦的元素被移出界面时（关设置页、重命名提交、菜单关闭）再找回来
        input.update(cx, |state, cx| state.focus(window, cx));
        cx.on_focus_lost(window, |this: &mut ChatApp, window, cx| this.restore_focus(window, cx))
            .detach();
        // 外观跟随系统时，系统切深浅色要跟着变
        cx.observe_window_appearance(window, |this: &mut ChatApp, window, cx| {
            this.apply_appearance(window, cx)
        })
        .detach();

        // 内核与配置：设置文件 + 环境变量覆盖（见 settings.rs）；
        // 每次（重新）启动内核都换一个代号，旧内核的迟到事件按代号丢弃
        let acp_base = AcpKernelConfig::from_env();
        let settings_path = Settings::default_path();
        let (settings, settings_error) = Settings::load(settings_path.as_deref());
        let settings = settings.with_env();
        claudesktop_builtin::request_bodies::set_enabled(settings.gateway_bodies);
        // 回复里的网络图片：默认不自动加载（隐私，见 remote_image.rs），这里把设置同步过去
        remote_image::set_auto_load(settings.auto_load_images);
        // 默认工作目录：环境变量 ACP_CWD 优先，其次上次选的（目录还在的话），最后是启动目录
        let cwd = settings
            .workspace
            .clone()
            .filter(|dir| std::env::var_os("ACP_CWD").is_none() && dir.is_dir())
            .unwrap_or_else(|| acp_base.cwd.clone());
        let project_name = project_label(&cwd);

        let (ev_tx, mut ev_rx) = futures::channel::mpsc::unbounded::<KernelDelivery>();
        let event_budget = parallel_trace::event_budget(KERNEL_EVENT_BUDGET);
        cx.spawn(async move |this, cx| {
            let mut batch_started = None;
            while let Some((key, generation, event, _enqueued)) = futures::future::poll_fn(|task| {
                let delivery = ev_rx.poll_next_unpin(task);
                if delivery.is_pending() {
                    batch_started = None;
                }
                delivery
            })
            .await
            {
                if !event_budget.is_zero() {
                    batch_started.get_or_insert_with(Instant::now);
                }
                #[cfg(feature = "parallel-trace")]
                let trace = {
                    let detail = event.event.tag();
                    _enqueued.record("event_queue", detail);
                    parallel_trace::span("event_dispatch", detail)
                };
                if this
                    .update(cx, |app, cx| {
                        // 迟到事件：槽不在了（档案停用）或代号对不上都丢掉
                        if let Some(slot) = app.slot(&key)
                            && generation == slot.generation
                        {
                            app.on_kernel_event(key, event, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
                #[cfg(feature = "parallel-trace")]
                drop(trace);
                // ready 的 mpsc 不会挂起；给 GPUI 的其他任务和系统消息留出调度机会。
                if batch_started.is_some_and(|start| start.elapsed() >= event_budget) {
                    let _trace = parallel_trace::span("event_yield", "");
                    let mut yielded = false;
                    futures::future::poll_fn(|task| {
                        if std::mem::replace(&mut yielded, true) {
                            std::task::Poll::Ready(())
                        } else {
                            task.waker().wake_by_ref();
                            std::task::Poll::Pending
                        }
                    })
                    .await;
                    batch_started = None;
                }
            }
        })
        .detach();

        let (browser_tx, mut browser_rx) =
            futures::channel::mpsc::unbounded::<browser_bridge::BridgeUiEvent>();
        let browser_bridge = Arc::new(browser_bridge::DesktopBrowserBridge::new(browser_tx));
        cx.spawn_in(window, async move |this, cx| {
            while let Some(ev) = browser_rx.next().await {
                if this
                    .update_in(cx, |app, window, cx| {
                        app.on_browser_bridge_event(ev, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // 运行状态行计时：当前会话忙时每秒重绘一次（等授权时没有转圈动画驱动重绘）
        cx.spawn(async move |this, cx| {
            let mut ticks = 0u64;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |app, cx| {
                    ticks += 1;
                    // 兜底：历史加载失败、排队消息没发出去之类没有内核事件可依赖的收尾
                    app.notify_control_waiters();
                    app.maintain_requests(cx);
                    if ticks.is_multiple_of(30) {
                        // 兜底：错过「离开即收」触发点的空会话（比如被后台任务唤醒的）也收掉
                        app.reclaim_blank_sessions(None, cx);
                        app.reclaim_idle_processes(cx);
                        if std::env::var_os("CLAUDESKTOP_HIBERNATE_BENCH").is_none() {
                            app.hibernate_idle_sessions(cx);
                        }
                        app.reclaim_idle_sessions(cx);
                        app.image_cache.update(cx, |cache, cx| cache.reclaim(cx));
                        app.reclaim_warm_blocks();
                        if std::env::var("CLAUDESKTOP_MEM_REPORT").is_ok() {
                            app.mem_report();
                        }
                    }
                    if let Some(mut stress) = app.session_stress.take() {
                        if stress.step(app, cx) {
                            app.mem_report();
                            eprintln!("[stress] 会话压测完成");
                            cx.quit();
                        } else {
                            app.session_stress = Some(stress);
                        }
                    }
                    if app.session().busy || app.session().has_live_linger() {
                        cx.notify();
                    }
                    // 后台任务：跳秒 / 驻留到期只重画输入区（正文区是缓存 view，不动）
                    if app.tick_background() {
                        app.refresh_composer(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // 侧栏重命名框：回车或失焦即提交
        let rename_input = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(
            &rename_input,
            window,
            |this: &mut ChatApp, _: &Entity<InputState>, event: &InputEvent, _, cx| match event {
                InputEvent::Focus => this.rename_focused = true,
                InputEvent::PressEnter { .. } => this.commit_rename(cx),
                InputEvent::Blur if this.rename_focused => this.commit_rename(cx),
                _ => {}
            },
        )
        .detach();

        // 提问面板「自己说」的行内输入框：回车推进 / 提交当前提问
        let question_input = cx.new(|cx| InputState::new(window, cx).placeholder("自己说点什么…"));
        cx.subscribe_in(
            &question_input,
            window,
            |this: &mut ChatApp, _: &Entity<InputState>, event: &InputEvent, window, cx| match event
            {
                InputEvent::Change => this.question_input_changed(cx),
                InputEvent::PressEnter { .. } => this.question_input_enter(window, cx),
                _ => {}
            },
        )
        .detach();

        let settings_form = SettingsForm::new(window, cx);
        let plugins_form = plugins_view::PluginsForm::new(window, cx);
        let mcp_form = mcp_view::McpForm::new(window, cx);
        let memory_form = memory_view::MemoryForm::new(window, cx);
        let project_form = project_view::ProjectForm::new(window, cx);
        // 字号滑杆：85% ~ 140%，步进 5%
        let font_slider = cx.new(|_| {
            SliderState::new()
                .min(FONT_SCALE_MIN * 100.)
                .max(FONT_SCALE_MAX * 100.)
                .step(FONT_SCALE_STEP)
                .default_value(settings.font_scale * 100.)
        });
        // 字号滑杆：事件由 SliderState 自己 emit（组件没有 on_change 链式回调）
        cx.subscribe(&font_slider, |this: &mut ChatApp, state, event: &SliderEvent, cx| {
            let value = match event {
                SliderEvent::Change(v) | SliderEvent::Release(v) => *v,
            };
            let scale = value.end() / 100.;
            // 拖动时值经常没变，不必每帧写文件
            if (scale - this.settings.font_scale).abs() > 1e-4 {
                this.set_font_scale(scale, cx);
            }
            let _ = state;
        })
        .detach();

        let weak = cx.entity().downgrade();
        // 棱镜描边：指针状态由根视图写、描边 view 读（见 prism_rim.rs 文件头）
        let rim_pointer =
            std::rc::Rc::new(std::cell::RefCell::new(prism_rim::RimPointer::default()));
        let rim_view = cx.new(|_| prism_rim::ComposerRimView::new(rim_pointer.clone()));
        let home_backdrop =
            std::rc::Rc::new(std::cell::RefCell::new(home_backdrop::HomeBackdrop::default()));
        let home_backdrop_view =
            cx.new(|_| home_backdrop::HomeBackdropView::new(home_backdrop.clone()));
        // 工作区底座先建：它不依赖 `ChatApp`，但面板的注册与恢复要靠 `ChatApp` 的弱引用（见 init_workspace）
        let dock_skin = pane::skin::ClaudesktopDockSkin::new();
        let renderer: std::rc::Rc<dyn gpui_base::dock::DockAreaRenderer> = dock_skin.clone();
        let dock = cx.new(|cx| {
            gpui_base::dock::DockArea::new("workspace", Some(1), window, cx).with_renderer(renderer)
        });
        let mut app = Self {
            hub: hub::WorkspaceHub::new_entity(cx, settings.clone()),
            dock,
            dock_skin,
            layout_save: None,
            popouts: Vec::new(),
            comments: right_panel::CommentDraft::default(),
            diff_comment_note: None,
            chat_drafts: std::collections::HashMap::new(),
            focused_chat: None,
            chat_panes: Vec::new(),
            side_chat_render: false,
            side_chats: std::collections::HashMap::new(),
            side_chat_sources: std::collections::HashMap::new(),
            input,
            pending: Vec::new(),
            pending_files: Vec::new(),
            file_drag: false,
            sessions: Vec::new(),
            active: 0,
            next_token: 1,
            store: None,
            cwd,
            project_name,
            git_branches: Vec::new(),
            git_branches_cwd: None,
            git_branches_loading: false,
            git_switching: false,
            overview_tab: 0,
            requests_view: Default::default(),
            overview_range: 0,
            usage_page: Default::default(),
            sidebar_open: true,
            sessions_by_activity: true,
            renaming: None,
            rename_input,
            rename_focused: false,
            question_input,
            question_input_for: Default::default(),
            completion: Default::default(),
            session_stress: None,
            history: Default::default(),
            confirm_delete: None,
            confirm_remove_project: None,
            kernels: Default::default(),
            ev_tx,
            acp_base,
            settings,
            system_dark: false,
            settings_path,
            settings_rev: 1,
            hub_settings_published: 0,
            settings_open: false,
            settings_focus: cx.focus_handle(),
            menu_focus: cx.focus_handle(),
            settings_form,
            fetching_models: false,
            context_probed: false,
            copied: None,
            linger_timer: None,
            copied_at: None,
            hovered_msg: None,
            scrolling_until: None,
            hover_settle_task: None,
            transcript_scrolling: false,
            jump: None,
            rail_close_task: None,
            usage: Vec::new(),
            usage_index_generation: 0,
            usage_indexing: false,
            frame_log: None,
            frame_work: Default::default(),
            tool_scroll_regions: Default::default(),
            window_active: true,
            notified: Vec::new(),
            window_handle: window.window_handle(),
            font_slider,
            // gpui_kit::init 已按系统「动画效果」写好开关；之后按设置页的「动画」覆盖
            system_reduce_motion: cx.reduce_motion(),
            sidebar_view: cx.new(|_| SidebarView::new(weak.clone())),
            sidebar_key: 0,
            sidebar_spinners: Default::default(),
            sidebar_spinners_view: cx.new(|_| SidebarSpinners::new(weak.clone())),
            bg: bgtasks_view::BgTasksUi::initial(),
            image_cache: image_cache::DecodedImageCache::new(cx),
            content_view: cx.new(|_| {
                // 会话还没读出来（下面才恢复历史）：先绑 0，`init_workspace` 里再对齐
                ContentView::new(weak.clone(), 0)
            }),
            rim_view,
            rim_pointer,
            home_backdrop,
            home_backdrop_view,
            home_pointer_at: None,
            home_w: Default::default(),
            composer_top: Default::default(),
            home_scroll: ScrollHandle::new(),
            task_view: subagent_view::TaskViewState::default(),
            settings_scroll: ScrollHandle::new(),
            settings_wheel: None,
            model_wheel: None,
            sidebar_width_delta: 0.,
            right_panel: RightPanelState::new(window, cx),
            panel_resizing: None,
            sidebar_scroll: ScrollHandle::new(),
            #[cfg(target_os = "macos")]
            traffic_lights_rem: None,
            sidebar_hover: None,
            sidebar_filter: Default::default(),
            sidebar_expanded: Default::default(),
            sidebar_archive_open: false,
            sidebar_order_revision: 0,
            sidebar_expanded_children: Default::default(),
            overview_order_revision: 0,
            overview_expanded: Default::default(),
            plugins_form,
            plugin_versions: Default::default(),
            mcp_form,
            memory_form,
            memory_candidates: Default::default(),
            project_form,
            plugins: claudesktop_core::plugin::default_plugins_dir()
                .map(|d| claudesktop_core::plugin::discover(&d))
                .unwrap_or_default(),
            placeholder: SharedString::default(),
            rewind: None,
            rewind_overwrite: false,
            review: None,
            review_scroll: ScrollHandle::new(),
            palette_hits: Vec::new(),
            palette_history: Vec::new(),
            palette_query: String::new(),
            palette_generation: 0,
            palette_timer: None,
            flash: None,
            suggestion: suggest::SuggestionState::default(),
            next_suggestion: suggest::NextSuggestion::default(),
            last_active: [None, None],
            last_opened: [None, None],
            magpie_child: None,
            control_server: None,
            control_waiters: Vec::new(),
            control_waiter_seq: 0,
            control_error: None,
            browser_bridge,
            browser_pane: None,
        };
        // 内容区缓存的失效规则：`ChatApp` 有任何变化都让它重画（只动输入区的走 `refresh_composer`）
        cx.observe_self(|this: &mut ChatApp, cx| {
            // 更新结束后才认活跃会话，分屏渲染临时换绑的会话不会写成启动位置。
            this.save_active_selection();
            this.content_view.update(cx, |_, cx| cx.notify());
            // 多开的对话 Pane 各有一份 `.cached()` 内容区：没人通知它们就会冻在旧帧上
            for pane in &this.chat_panes {
                if let Some(pane) = pane.upgrade() {
                    let content = pane.read(cx).content();
                    content.update(cx, |_, cx| cx.notify());
                }
            }
            // 侧问同理，而且还要通知 Pane 自己（发送按钮的 busy 态要跟着变；
            // hub 事件里过滤掉了 ephemeral 会话，所以这里不能指望它）
            for pane in this.side_chats.values() {
                if let Some(pane) = pane.upgrade() {
                    let content = pane.read(cx).content();
                    content.update(cx, |_, cx| cx.notify());
                    pane.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
        let space = app.settings.space;
        // 启动时的问题不自动消失：用户可能还没看窗口
        if let Some(err) = settings_error {
            app.toast(Notification::error(err).autohide(false), cx);
        }
        // 从磁盘恢复历史会话（演示回放模式下新会话不落盘，但历史照常显示）
        match SessionStore::open_default() {
            Ok(store) => {
                // 上次退出没来得及收的 0 字节空会话：启动时清掉（只看文件长度，不读日志）
                let pruned = store.prune_empty_orphans();
                if pruned > 0 && std::env::var("CLAUDESKTOP_BENCH_STARTUP").is_ok() {
                    eprintln!("[perf] pruned {pruned} empty sessions");
                }
                let listed_at = Instant::now();
                let metas = store.list();
                crate::perf_elapsed("store_list", listed_at);
                if std::env::var("CLAUDESKTOP_BENCH_STARTUP").is_ok() {
                    eprintln!("[perf] store_list: {} sessions", metas.len());
                }
                // 所有历史只建侧栏占位；正文和 worktree 等打开该会话时再处理。
                for meta in &metas {
                    app.sessions.push(Session::placeholder(
                        app.next_token,
                        meta.clone(),
                        &app.settings,
                    ));
                    app.next_token += 1;
                }
                for kind in [SessionKind::Code, SessionKind::Chat] {
                    let slot = Self::space_slot(Space::of(kind));
                    let saved = store.last_opened_id(kind);
                    app.last_active[slot] = startup_session(&metas, kind, saved.as_deref())
                        .map(|idx| app.sessions[idx].token);
                    app.last_opened[slot] = saved;
                }
                // 托管子会话的运行期父链接不在元信息里：按 `origin.parent_id` 回填，
                // 侧栏嵌套、面包屑、删父会话级联都靠它
                let by_meta: std::collections::HashMap<String, u64> = app
                    .sessions
                    .iter()
                    .filter_map(|s| s.meta.as_ref().map(|m| (m.id.clone(), s.token)))
                    .collect();
                for s in app.sessions.iter_mut() {
                    if let Some(parent_id) = s.origin.as_ref().map(|o| o.parent_id.clone()) {
                        s.parent_token = by_meta.get(&parent_id).copied();
                    }
                }
                app.store = Some(store);
                app.start_usage_index(metas, cx);
            }
            Err(err) => {
                app.toast(Notification::error(format!("会话历史不可用：{err}")).autohide(false), cx)
            }
        }
        app.apply_appearance(window, cx);
        if let Some(idx) =
            app.last_active[Self::space_slot(space)].and_then(|token| app.index_of_token(token))
        {
            app.active = idx;
            app.activate_session(idx, cx);
        } else {
            let (kind, dir) = app.space_defaults(space);
            app.active = app.open_session_of(kind, dir, space.kind());
            app.remember_space(space);
            app.refresh_git_branch(app.active, cx);
        }
        app.apply_motion_pref(cx);
        app.init_notifications(window, cx);
        // 工作区：先按上次的布局恢复（读不到就默认布局），再挂拖拽/写盘
        app.init_workspace(window, cx);
        // magpie 网关引导：探活 → 自动建档案 / 拉模型；在用而没跑就顺手起 serve
        if std::env::var_os("CLAUDESKTOP_HIBERNATE_BENCH").is_none() {
            app.magpie_bootstrap(cx);
        }
        // 本地控制接口：设置里开着才监听（默认零开销）
        app.sync_control_server(cx);
        app
    }

    /// 按当前设置启动某种内核（不处理会话，见 [`Self::restart_kernel`]）。
    fn spawn_kernel(&mut self, kind: &KernelChoice) {
        let started_at = Instant::now();
        let key = kind.key();
        let slot = self.slot_entry(&key);
        slot.started = true;
        slot.last_used = Some(Instant::now());
        slot.generation += 1;
        let generation = slot.generation;
        let ev_key = key.clone();
        let tx = self.ev_tx.clone();
        let sink: EventSink = Arc::new(move |event| {
            let _ = tx.unbounded_send((
                ev_key.clone(),
                generation,
                event,
                parallel_trace::Stamp::now(),
            ));
        });
        // 启用的插件：自研内核启动时就带上（MCP 只连一次），ACP 内核起来后交给它
        let plugins = self.enabled_plugins();
        let mut builtin = std::sync::Weak::new();
        let (kernel, status, agent_cmd): (Option<Arc<dyn Kernel>>, SharedString, String) =
            match kind {
                KernelChoice::Demo => (None, "未连接内核".into(), String::new()),
                KernelChoice::Builtin => {
                    match self.settings.builtin_config(self.cwd.clone()).and_then(|mut config| {
                        config.plugins = plugins;
                        config.browser = Some(self.browser_bridge.clone());
                        #[cfg(feature = "headless-screenshot")]
                        if std::env::var_os("CLAUDESKTOP_HIBERNATE_BENCH").is_some() {
                            config.session_titles = false;
                            config.memory_suggest = false;
                            config.user_instructions = None;
                            config.chat_instructions = None;
                            config.mcp_config = None;
                            config.memory_path = None;
                            config.rules_path = None;
                            config.plugins.clear();
                            config.auto_mode = None;
                        }
                        let identity = config.identity();
                        BuiltinKernel::spawn(config, sink).map(|k| (k, identity))
                    }) {
                        Ok((k, identity)) => {
                            let k = Arc::new(k);
                            builtin = Arc::downgrade(&k);
                            (Some(k as Arc<dyn Kernel>), "内核启动中…".into(), identity)
                        }
                        Err(err) => (None, format!("启动失败：{err}").into(), String::new()),
                    }
                }
                KernelChoice::Acp(id) => match self.settings.acp.get(id).cloned() {
                    // 档案停用 / 删掉了：别退回 `acp_base` 的命令（那是 ACP_AGENT 或仓库里的 mock agent）
                    None => (
                        None,
                        "这个 agent 已停用：到设置「本机 agent」里启用，或换个内核".into(),
                        String::new(),
                    ),
                    Some(profile) => {
                        let config =
                            self.settings.acp_config_for(self.acp_base.clone(), Some(&profile));
                        let agent_id = crate::settings::acp_agent_id(id, &config.command);
                        match AcpKernel::spawn(config, sink) {
                            Ok(k) => {
                                k.set_plugins(plugins);
                                (
                                    Some(Arc::new(k) as Arc<dyn Kernel>),
                                    "内核启动中…".into(),
                                    agent_id,
                                )
                            }
                            Err(err) => (None, format!("启动失败：{err}").into(), agent_id),
                        }
                    }
                },
            };
        let slot = self.slot_entry(&key);
        slot.ready = kind.is_demo();
        slot.error = kernel.is_none() && !kind.is_demo();
        slot.builtin = builtin;
        slot.kernel = kernel;
        slot.status = status;
        slot.agent_cmd = agent_cmd;
        slot.fatal = None;
        slot.mcp.clear();
        crate::perf_elapsed(&format!("kernel_spawn:{key}"), started_at);
    }

    /// 还没启动过就启动。
    fn ensure_kernel(&mut self, kind: &KernelChoice) {
        let key = kind.key();
        if !self.slot(&key).is_some_and(|s| s.started) {
            self.spawn_kernel(kind);
        }
    }

    /// 某种内核的设置改了：关掉旧的，绑在它上面的会话全部脱离；
    /// 有对话的会话下次发消息时按「历史会话」续接，空会话等新连接就绪后重新创建。
    /// 没启动过的内核什么也不做（用到时自然按新设置启动）。
    pub(crate) fn restart_kernel(&mut self, kind: &KernelChoice, cx: &mut Context<Self>) {
        if *kind == KernelChoice::Builtin {
            let auto_available = self.settings.auto_mode_default();
            for s in self.sessions.iter_mut().filter(|s| s.kernel == KernelChoice::Builtin) {
                s.sync_builtin_modes(auto_available);
            }
        }
        let key = kind.key();
        if !self.slot(&key).is_some_and(|s| s.started) {
            return;
        }
        let old = self.slot_mut(&key).and_then(|s| s.kernel.take());
        for s in self.sessions.iter_mut().filter(|s| &s.kernel == kind) {
            s.detach_kernel(old.as_ref());
        }
        if let Some(old) = old {
            old.shutdown();
        }
        self.spawn_kernel(kind);
        self.request_pending_sessions();
        cx.notify();
    }

    /// 插件卡片上版本菜单的状态（读到的 tag 列表、正在换到哪一版）
    pub(super) fn version_form(&self) -> &plugin_versions::VersionForm {
        &self.plugin_versions
    }

    fn session_agent_identity(&self, idx: usize) -> String {
        let session = &self.sessions[idx];
        if session.builtin_profile.is_some() && session.model_label != UNKNOWN_MODEL {
            let profile = self.model_profile(session);
            return claudesktop_builtin::ProviderConfig::model_identity(
                profile.protocol,
                profile.base_url.trim(),
                &session.model_label,
            );
        }
        self.slot(&session.kernel_key).map(|s| s.agent_cmd.clone()).unwrap_or_default()
    }

    fn model_profile(&self, session: &Session) -> &ProviderProfile {
        session
            .builtin_profile
            .and_then(|i| self.settings.builtin.profiles.get(i))
            .unwrap_or_else(|| self.settings.builtin.current())
    }

    fn session_executor<'a>(
        &'a self,
        session: &'a Session,
    ) -> Option<(&'a ProviderProfile, &'a str)> {
        if session.kernel != KernelChoice::Builtin || session.is_agent_managed() {
            return None;
        }
        if let Some(choice) = &session.pending_executor {
            return choice.resolve(&self.settings.builtin);
        }
        if session.builtin_profile.is_none() {
            return self.settings.orchestrator_executor();
        }
        session.builtin_executor.as_ref()?.resolve(&self.settings.builtin)
    }

    fn composer_model<'a>(&'a self, session: &'a Session) -> (&'a ProviderProfile, &'a str) {
        self.session_executor(session)
            .unwrap_or_else(|| (self.model_profile(session), session.model_label.as_ref()))
    }

    /// 第 `idx` 个会话绑定的内核
    pub(crate) fn session_kernel(&self, idx: usize) -> Option<Arc<dyn Kernel>> {
        self.kernel_of(&self.sessions[idx].kernel)
    }

    /// 直接关掉一个内核槽（档案被停用 / 删除时）：绑在它上面的会话全部脱离。
    pub(crate) fn shutdown_slot(&mut self, key: &str) {
        let old = self.slot_mut(key).and_then(|s| s.kernel.take());
        if let Some(slot) = self.slot_mut(key) {
            slot.ready = false;
            slot.started = false;
            slot.status = "未连接内核".into();
        }
        for s in self.sessions.iter_mut().filter(|s| s.kernel_key == key) {
            s.detach_kernel(old.as_ref());
        }
        if let Some(old) = old {
            old.shutdown();
        }
    }

    /// 回收十分钟无活动的 MCP，以及明确支持恢复上下文的外部 agent。
    fn reclaim_idle_processes(&mut self, cx: &mut Context<Self>) {
        for (_, slot) in &self.kernels {
            if let Some(kernel) = &slot.kernel {
                kernel.reclaim_idle_mcp();
            }
        }
        let now = Instant::now();
        let keys: Vec<String> = self
            .kernels
            .iter()
            .filter(|(key, slot)| {
                slot.ready
                    && slot.tasks.is_empty()
                    && slot.last_used.is_some_and(|at| now.duration_since(at) >= AGENT_IDLE_RECLAIM)
                    && slot.kernel.as_ref().is_some_and(|k| k.can_idle_shutdown())
                    && self
                        .sessions
                        .iter()
                        .filter(|s| s.kernel_key == *key)
                        .all(Session::idle_detachable)
            })
            .map(|(key, _)| key.clone())
            .collect();
        let reclaimed = !keys.is_empty();
        for key in keys {
            if std::env::var("CLAUDESKTOP_BENCH_STARTUP").is_ok() {
                eprintln!("[perf] idle_reclaim:{key}");
            }
            self.shutdown_slot(&key);
        }
        if reclaimed {
            cx.notify();
        }
    }

    /// 自研内核的历史休眠：当前会话和最近两个温会话保留，其余闲置十分钟后台落盘。
    fn hibernate_idle_sessions(&mut self, cx: &mut Context<Self>) {
        if claudesktop_builtin::default_hibernation_dir().is_none() {
            return;
        }
        let idle = std::env::var("CLAUDESKTOP_HIBERNATE_IDLE_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(AGENT_IDLE_RECLAIM);
        let now = Instant::now();
        // 还有没结束的托管子会话时父会话不能休眠：子会话的线程和增量都在内核里活着
        let busy_parents: std::collections::HashSet<u64> = self
            .sessions
            .iter()
            .filter(|s| s.is_agent_managed() && !s.meta.as_ref().is_some_and(|m| m.archived))
            .filter_map(|s| s.parent_token)
            .collect();
        let mut order: Vec<usize> = (0..self.sessions.len())
            .filter(|&i| {
                i != self.active
                    && self.sessions[i].kernel == KernelChoice::Builtin
                    && self.sessions[i].idle_hibernatable()
                    && !busy_parents.contains(&self.sessions[i].token)
            })
            .collect();
        order.sort_by_key(|&i| std::cmp::Reverse(self.sessions[i].last_touched()));
        for idx in order.into_iter().skip(WARM_SESSIONS) {
            if now.duration_since(self.sessions[idx].last_touched()) < idle {
                continue;
            }
            let Some(kernel) = self.session_kernel(idx) else { continue };
            let Some(id) = self.sessions[idx].acp_id.clone() else { continue };
            let token = self.sessions[idx].token;
            let touched = self.sessions[idx].last_touched();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { kernel.hibernate_session(&id) })
                    .await;
                if let Err(err) = &result {
                    eprintln!("[perf] session_hibernate error={err}");
                }
                let _ = this.update(cx, |app, cx| {
                    let Some(idx) = app.session_index(token) else { return };
                    if idx == app.active {
                        app.wake_kernel_session(idx, cx);
                    } else if result.is_ok() && app.sessions[idx].last_touched() == touched {
                        app.hibernate_display(idx, cx);
                    }
                });
            })
            .detach();
        }
    }

    fn hibernate_display(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.sessions[idx].ephemeral
            || std::env::var_os("CLAUDESKTOP_DISABLE_RECLAIM").is_some()
            || std::env::var_os("CLAUDESKTOP_DISABLE_DISPLAY_RECLAIM").is_some()
            || !self.sessions[idx].display_evictable()
            || self.slot(&self.sessions[idx].kernel_key).is_some_and(|slot| {
                slot.tasks.iter().any(|task| {
                    task.running
                        && Some(task.session.as_str()) == self.sessions[idx].acp_id.as_deref()
                })
            })
        {
            return;
        }
        if self.sessions[idx].has_external_blocks()
            && self.sessions[idx].restore_all_blocks().is_err()
        {
            cx.notify();
            return;
        }
        let Ok(root) = claudesktop_core::default_data_dir() else { return };
        let token = self.sessions[idx].token;
        let snapshot =
            crate::session::cache::DisplaySnapshot::new(&root.join("display-cache"), token);
        let retained = self.sessions[idx].retained_bytes();
        let data = self.sessions[idx].take_display(snapshot.clone());
        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let result = cx.background_executor().spawn(async move {
                let result = snapshot.write(data);
                (snapshot, result)
            }).await;
            let _ = this.update(cx, |app, cx| {
                let Some(idx) = app.session_index(token) else { return };
                let (snapshot, result) = result;
                if !app.sessions[idx].display_snapshot.as_ref().is_some_and(|current| Arc::ptr_eq(current, &snapshot)) {
                    return;
                }
                match result {
                    Ok(bytes) => {
                        app.sessions[idx].history_loading = false;
                        eprintln!("[perf] display_hibernate bytes={bytes} retained={retained} total_ms={:.3}", started.elapsed().as_secs_f64() * 1000.);
                        if idx == app.active || !app.sessions[idx].deferred_events.is_empty() || !app.sessions[idx].queued.is_empty() || app.sessions[idx].compact_queued {
                            app.ensure_history_loaded(idx, cx);
                        } else {
                            app.dispatch_background(idx, cx);
                        }
                    }
                    Err((error, data)) => {
                        app.sessions[idx].restore_display(data);
                        eprintln!("[perf] display_hibernate error={error}");
                        app.finish_history_load(idx, cx);
                    }
                }
                app.sync_sidebar(cx);
                cx.notify();
            });
        }).detach();
    }

    /// 激活时后台预恢复；发送路径还有一次同步兜底（在内核工作线程，不占界面线程）。
    fn wake_kernel_session(&self, idx: usize, cx: &mut Context<Self>) {
        if self.sessions[idx].is_agent_managed() {
            return;
        }
        if self.sessions[idx].kernel != KernelChoice::Builtin {
            return;
        }
        let Some(kernel) = self.session_kernel(idx) else { return };
        let Some(id) = self.sessions[idx].acp_id.clone() else { return };
        cx.background_executor()
            .spawn(async move {
                if let Err(err) = kernel.wake_session(&id) {
                    eprintln!("[perf] session_wake error={err}");
                }
            })
            .detach();
    }

    /// 冷会话回收（「轻量化下一步」计划 C 节）：温会话保 [`WARM_SESSIONS`] 个、
    /// 显示数据合计不超过 [`SESSION_CACHE_BUDGET`]，超出把最久没用的可淘汰会话
    /// 换回占位（释放正文 / 布局表 / 子任务记录；重开走 `ensure_history_loaded`
    /// 的重读路径，和启动占位一样）。当前会话和忙会话由 `Session::evictable` 豁免。
    fn reclaim_idle_sessions(&mut self, cx: &mut Context<Self>) {
        // 测量钩子：同一可执行文件关回收跑基线，对照开回收的内存差异
        if std::env::var_os("CLAUDESKTOP_DISABLE_RECLAIM").is_some() {
            return;
        }
        // 可淘汰的按最近使用从旧到新排：温会话名额之外的换占位；预算超了再多收
        let mut order: Vec<usize> = (0..self.sessions.len())
            .filter(|&i| i != self.active && self.sessions[i].evictable())
            .collect();
        let total: usize = self.sessions.iter().map(Session::retained_bytes).sum();
        if order.len() <= WARM_SESSIONS && total <= SESSION_CACHE_BUDGET {
            return;
        }
        order.sort_by_key(|&i| self.sessions[i].last_touched());
        let mut freed = 0usize;
        let mut evicted = 0usize;
        while order.len() > WARM_SESSIONS || total - freed > SESSION_CACHE_BUDGET {
            let Some(idx) = order.first().copied() else { break };
            freed += self.sessions[idx].retained_bytes();
            self.sessions[idx].evict_to_placeholder(&self.settings);
            order.remove(0);
            evicted += 1;
        }
        if evicted > 0 {
            if std::env::var("CLAUDESKTOP_MEM_REPORT").is_ok() {
                eprintln!(
                    "[mem] session_evict count={evicted} freed≈{:.1}MB before≈{:.1}MB",
                    freed as f64 / 1048576.,
                    total as f64 / 1048576.
                );
            }
            self.sync_sidebar(cx);
            cx.notify();
        }
    }

    fn reclaim_warm_blocks(&mut self) {
        if std::env::var_os("CLAUDESKTOP_DISABLE_WARM_RECLAIM").is_some() {
            return;
        }
        let mut reclaimed = 0;
        for idx in 0..self.sessions.len() {
            if idx == self.active || !self.sessions[idx].display_evictable() {
                continue;
            }
            match self.sessions[idx].externalize_completed() {
                Ok(count) => reclaimed += count,
                Err(error) => eprintln!("[mem] warm_blocks error={error}"),
            }
        }
        if reclaimed > 0 && std::env::var("CLAUDESKTOP_MEM_REPORT").is_ok() {
            eprintln!("[mem] warm_blocks externalized={reclaimed}");
        }
    }

    /// 各类缓存现状一行（`CLAUDESKTOP_MEM_REPORT=1` 时每 30 秒随回收周期打）。
    fn mem_report(&self) {
        let loaded = self.sessions.iter().filter(|s| s.history_loaded).count();
        let display = self.sessions.iter().fold(DisplayBytes::default(), |mut total, session| {
            total.add(session.retained_breakdown());
            total
        });
        let retained = display.total();
        let stats = crate::assets::registry_stats();
        let math = claudesktop_core::math::cache_stats();
        let images = image_cache::image_cache_stats();
        let warm = self.sessions.iter().fold(
            crate::session::blocks::BlockStats::default(),
            |mut total, session| {
                let stats = session.block_stats();
                total.entries += stats.entries;
                total.bytes += stats.bytes;
                total
            },
        );
        let history = self.kernels.iter().filter_map(|(_, slot)| slot.kernel.as_ref()).fold(
            claudesktop_core::KernelHistoryStats::default(),
            |mut total, kernel| {
                let stats = kernel.history_stats();
                total.resident_sessions += stats.resident_sessions;
                total.dormant_sessions += stats.dormant_sessions;
                total.transitioning_sessions += stats.transitioning_sessions;
                total.resident_bytes += stats.resident_bytes;
                total
            },
        );
        eprintln!(
            "[mem] sessions={} loaded={} retained≈{:.1}MB/{}MB kernel_history≈{:.1}MB resident={} dormant={} transitioning={} assets={} entries≈{:.1}MB/{}MB spilled={}",
            self.sessions.len(),
            loaded,
            retained as f64 / 1048576.,
            SESSION_CACHE_BUDGET / 1048576,
            history.resident_bytes as f64 / 1048576.,
            history.resident_sessions,
            history.dormant_sessions,
            history.transitioning_sessions,
            stats.entries,
            stats.bytes as f64 / 1048576.,
            stats.budget / 1048576,
            stats.spilled
        );
        eprintln!(
            "[mem] display agent={} thinking={} info={} diffs={} attachments={} tool_images={} other={} math_cache={} math_budget={} math_entries={} math_hits={} math_misses={} math_evictions={} raw_math={} raw_math_entries={} raw_images={} raw_image_entries={} asset_spilled={} asset_spilled_bytes={} asset_loads={} asset_memory_hits={} asset_disk_hits={} asset_misses={}",
            display.agent,
            display.thinking,
            display.info,
            display.diffs,
            display.attachments,
            display.tool_images,
            display.other,
            math.bytes,
            math.budget,
            math.entries,
            math.hits,
            math.misses,
            math.evictions,
            stats.math_bytes,
            stats.math_entries,
            stats.image_bytes,
            stats.image_entries,
            stats.spilled,
            stats.spilled_bytes,
            stats.loads,
            stats.memory_hits,
            stats.disk_hits,
            stats.misses,
        );
        eprintln!(
            "[mem] decoded entries={} loading={} bytes={} unpinned={} budget={} frames={} hits={} misses={} evictions={} first_draws={} first_draw_ms_total={:.3} first_draw_ms_max={:.3}",
            images.entries,
            images.loading,
            images.decoded_bytes,
            images.unpinned_bytes,
            image_cache::DECODED_BUDGET,
            images.frames,
            images.hits,
            images.misses,
            images.evictions,
            images.first_draws,
            images.first_draw_ms_total,
            images.first_draw_ms_max,
        );
        eprintln!("[mem] warm_blocks entries={} bytes={}", warm.entries, warm.bytes);
    }

    /// 停掉一条后台命令（顶栏 / 停靠条 / 弹层里的停止）。
    /// 只重画输入区：任务行和停靠条都在这里，正文区是缓存 view
    pub(crate) fn stop_background(&mut self, id: &str, cx: &mut Context<Self>) {
        let kind = self.sessions[self.active].kernel.clone();
        if let Some(kernel) = self.kernel_of(&kind)
            && kernel.kind() == "builtin"
        {
            kernel.stop_background_task(id);
        }
        self.refresh_composer(cx);
    }

    /// 撤销一条后台任务的续办：只撤回调，进程照跑。
    pub(crate) fn cancel_background_followup(&mut self, id: &str, cx: &mut Context<Self>) {
        let kind = self.sessions[self.active].kernel.clone();
        if let Some(kernel) = self.kernel_of(&kind)
            && kernel.kind() == "builtin"
        {
            kernel.cancel_background_followup(id);
        }
        self.refresh_composer(cx);
    }

    /// 系统已装字体族（设置页的字体下拉用）。枚举一次要上百毫秒，缓存在 `theme` 里。
    pub(crate) fn system_fonts(&self) -> &'static [String] {
        crate::theme::cached_fonts()
    }

    pub(crate) fn session(&self) -> &Session {
        &self.sessions[self.active]
    }

    /// 当前空间（侧栏顶部「聊天 | 代码」）。
    pub(crate) fn space(&self) -> Space {
        self.settings.space
    }

    /// 聊天会话的占位目录：数据目录下的 `chat/`（建好、空着）。
    /// 漏网的相对路径落进这里而不是用户的启动目录（见「设计说明-聊天与Code分离.md」第三章）。
    pub(crate) fn chat_dir(&self) -> PathBuf {
        claudesktop_core::default_data_dir()
            .map(|d| d.join("chat"))
            .unwrap_or_else(|_| self.cwd.join(".chat"))
    }

    /// 新会话跑在哪个目录：聊天是占位目录，其余是当前工作目录。
    fn new_session_dir(&self, kind: SessionKind) -> PathBuf {
        match kind {
            SessionKind::Chat => self.chat_dir(),
            SessionKind::Code => self.cwd.clone(),
        }
    }

    /// 某个空间新会话的内核和目录：聊天空间只能是自研内核、目录是占位目录。
    fn space_defaults(&self, space: Space) -> (KernelChoice, PathBuf) {
        (self.settings.kernel_for_space(space), self.new_session_dir(space.kind()))
    }

    /// 某个空间在 `last_active` 里的下标（[0] 代码 / [1] 聊天）。
    fn space_slot(space: Space) -> usize {
        match space {
            Space::Code => 0,
            Space::Chat => 1,
        }
    }

    /// 记下某个空间此刻看的是哪个会话（按令牌记，删会话不会错位）。
    fn remember_space(&mut self, space: Space) {
        let token = self.sessions[self.active].token;
        self.last_active[Self::space_slot(space)] = Some(token);
    }

    fn save_active_selection(&mut self) {
        let Some(session) = self.sessions.get(self.active).filter(|s| !s.ephemeral) else { return };
        let Some(meta) = session.meta.as_ref().filter(|meta| startup_candidate(meta, session.kind))
        else {
            return;
        };
        let Some(store) = &self.store else { return };
        let last_opened = &mut self.last_opened[Self::space_slot(Space::of(session.kind))];
        if last_opened.as_deref() != Some(&meta.id) {
            if let Err(err) = store.save_last_opened_id(session.kind, &meta.id) {
                eprintln!("保存上次打开的会话失败：{err}");
            }
            *last_opened = Some(meta.id.clone());
        }
    }

    /// 切空间（侧栏顶部「聊天 | 代码」）：回到那个空间上次看的会话，
    /// 没有就开一个空会话；空间本身写回设置，下次启动回到这里。
    pub(crate) fn switch_space(&mut self, space: Space, cx: &mut Context<Self>) {
        if space == self.space() {
            return;
        }
        self.remember_space(self.space());
        self.settings.space = space;
        self.update_settings(|s| s.space = space);
        let token = self.last_active[Self::space_slot(space)];
        match token.and_then(|t| self.sessions.iter().position(|s| s.token == t)) {
            Some(idx) => self.activate_session(idx, cx),
            None => {
                // 那个空间还没有会话：开着设置页就先不建（首页在那儿），只换空间
                self.open_in_space(space, cx);
            }
        }
        cx.notify();
    }

    /// 「在项目里继续…」（见设计说明第八章）：把当前聊天**复制**成一个 Code 会话。
    ///
    /// 新会话拿一份新的日志（新 ID、`kind: Code`、选的那个目录），内容原样抄过来；
    /// 自研内核续接时按日志重建上下文，所以它「记得」前面聊过什么，而且现在有了工具。
    /// 原来的聊天不动（转换会让原聊天消失，复制干净）。
    pub(crate) fn continue_in_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let src = self.active;
        if self.refuse_managed(src, cx) {
            return;
        }
        if !self.sessions[src].history_loaded {
            self.toast(Notification::warning("这段对话还在读取，稍等再接到项目里"), cx);
            return;
        }
        let Some(store) = self.store.as_ref() else {
            self.toast(Notification::warning("数据目录不可用，没法把这段聊天接到项目里"), cx);
            return;
        };
        let records = match &self.sessions[src].meta {
            Some(meta) => store.load(&meta.id).unwrap_or_default(),
            // 还没落过盘（一个字都没发）：没有可复制的东西
            None => Vec::new(),
        };
        // 先折算回退（回退掉的轮次不能在新会话里复活），再只抄对话本身：
        // 文件改动 / 检查点 / 回退不抄（新目录里没有那些文件，抄过去回退会乱）
        let records = claudesktop_core::into_effective(records).into_iter().filter(copyable);
        let title = format!("{}（接着聊）", self.sessions[src].title);
        let kind = self.settings.kernel_for_space(Space::Code);
        let agent_cmd = self.slot(&kind.key()).map(|s| s.agent_cmd.clone()).unwrap_or_default();
        let created =
            store.create(&title, dir.clone(), &agent_cmd).and_then(|(mut meta, mut log)| {
                meta.kind = SessionKind::Code;
                meta.task = false;
                store.save_meta(&meta)?;
                for record in records {
                    let record = match record {
                        // 图片附件拷进新会话自己的资产目录：删掉原聊天时会连资产一起删。
                        // 已经不在的去掉
                        Record::User { text, images, sent } => Record::User {
                            text,
                            images: images
                                .iter()
                                .filter_map(|p| copy_image(store, &meta.id, Path::new(p)))
                                .collect(),
                            sent,
                        },
                        other => other,
                    };
                    log.append(record)?;
                }
                Ok(meta)
            });
        let meta = match created {
            Ok(meta) => meta,
            Err(err) => {
                self.toast(Notification::error(format!("没能接到项目里：{err}")), cx);
                return;
            }
        };
        // 在代码空间里开出来并切过去（新会话要先续接内核、重建上下文）
        self.register_project(&dir, cx);
        self.remember_space(self.space());
        self.settings.space = Space::Code;
        self.update_settings(|s| s.space = Space::Code);
        let idx = self.open_session_of(kind, dir.clone(), SessionKind::Code);
        self.sessions[idx].meta = Some(meta);
        self.sessions[idx].title = title.into();
        self.sessions[idx].restored = true;
        self.sessions[idx].renamed = true;
        self.sessions[idx].note(format!(
            "从聊天接过来的（目录：{}）。前面聊过的内容都在上下文里，现在可以动文件、跑命令了",
            dir.display()
        ));
        self.active = idx;
        self.remember_space(Space::Code);
        self.suggestion.clear();
        cx.notify();
    }

    /// 从第 `item_idx` 条助手回复处分叉：复制前 N 轮有效日志到新会话并切过去继续聊。
    pub(crate) fn fork_session_at(
        &mut self,
        token: u64,
        item_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(src) = self.index_of_token(token) else { return };
        if self.refuse_managed(src, cx) {
            return;
        }
        {
            let s = &self.sessions[src];
            if s.ephemeral || s.kernel.is_demo() {
                return;
            }
            if s.kernel_rewinding {
                self.toast(Notification::warning("正在回退，稍等再分叉"), cx);
                return;
            }
            if s.kernel != KernelChoice::Builtin {
                self.toast(Notification::warning("当前内核不支持分叉会话"), cx);
                return;
            }
            if !s.history_loaded {
                self.toast(Notification::warning("这段对话还在读取，稍等再分叉"), cx);
                return;
            }
        }
        let Some(store) = self.store.clone() else {
            self.toast(Notification::warning("数据目录不可用，无法分叉会话"), cx);
            return;
        };
        let Some(records) = self.effective_records(src) else {
            self.toast(Notification::warning("这个会话没有保存记录，无法分叉"), cx);
            return;
        };
        let (turn_count, last_user_text) = {
            let s = &self.sessions[src];
            if item_idx >= s.transcript.len() {
                return;
            }
            let prefix_items = &s.transcript[..=item_idx];
            let count = prefix_items.iter().filter(|item| item.starts_turn()).count();
            let last_user =
                prefix_items.iter().rfind(|item| item.starts_turn()).and_then(|item| match item {
                    ChatItem::User { text, .. } => Some(text.to_string()),
                    _ => None,
                });
            (count, last_user)
        };
        if turn_count == 0 {
            self.toast(Notification::warning("这条回复前没有用户消息，无法分叉"), cx);
            return;
        }
        if let Some(expected_text) = last_user_text {
            let logged = records
                .iter()
                .filter(|r| r.starts_turn())
                .nth(turn_count - 1)
                .and_then(Record::user_message);
            if logged != Some(expected_text.as_str()) {
                self.toast(Notification::warning("对话和保存的记录对不上，无法分叉"), cx);
                return;
            }
        }

        let prefix = claudesktop_core::prefix_turns(&records, turn_count);
        let (
            title,
            cwd,
            kind,
            task,
            web,
            mode,
            agent_cmd,
            model_label,
            pending_model,
            thinking,
            pending_thinking,
            git_branch,
            git_detached,
            same_cwd,
        ) = {
            let s = &self.sessions[src];
            let cwd = s.group_dir().to_path_buf();
            let same_cwd = cwd == s.cwd;
            let kind = s.kind;
            let mode = (kind == SessionKind::Code)
                .then(|| {
                    s.mode_id()
                        .map(str::to_owned)
                        .or_else(|| s.meta.as_ref().and_then(|m| m.mode.clone()))
                })
                .flatten();
            let agent_cmd = s
                .meta
                .as_ref()
                .map(|m| m.agent.clone())
                .filter(|a| a.starts_with("builtin:"))
                .or_else(|| self.slot(&s.kernel_key).map(|slot| slot.agent_cmd.clone()))
                .unwrap_or_default();
            (
                fork_title(s.title.as_ref()),
                cwd,
                kind,
                s.task,
                (kind == SessionKind::Chat).then_some(s.web),
                mode,
                agent_cmd,
                s.model_label.clone(),
                s.pending_model.clone(),
                s.thinking,
                s.pending_thinking,
                s.git_branch.clone(),
                s.git_detached,
                same_cwd,
            )
        };

        let mut forked_records = Vec::new();
        let created =
            store.create(&title, cwd.clone(), &agent_cmd).and_then(|(mut meta, mut log)| {
                let new_id = meta.id.clone();
                let write_result = (|| -> std::io::Result<()> {
                    meta.kind = kind;
                    meta.task = task;
                    meta.web = web;
                    meta.mode = mode.clone();
                    meta.worktree = None;
                    meta.origin = None;
                    store.save_meta(&meta)?;
                    for record in prefix.iter().filter(|r| fork_copyable(r)).cloned() {
                        let record = transform_fork_record(record, |p| {
                            copy_image(&store, &meta.id, Path::new(p))
                        });
                        log.append(record.clone())?;
                        forked_records.push(record);
                    }
                    log.flush()?;
                    Ok(())
                })();
                if let Err(err) = write_result {
                    drop(log);
                    let _ = store.delete(&new_id);
                    return Err(err);
                }
                Ok(meta)
            });
        let meta = match created {
            Ok(meta) => meta,
            Err(err) => {
                self.toast(Notification::error(format!("分叉会话失败：{err}")), cx);
                return;
            }
        };

        let new_token = self.next_token;
        self.next_token += 1;
        let mut forked = Session::from_records(new_token, meta, forked_records, &self.settings);
        forked.renamed = true;
        if forked.model_label == UNKNOWN_MODEL && model_label != UNKNOWN_MODEL {
            forked.model_label = model_label;
        }
        forked.pending_model = pending_model;
        if thinking.is_some() {
            forked.thinking = thinking;
            forked.pending_thinking = Some(thinking);
        } else if pending_thinking.is_some() {
            forked.pending_thinking = pending_thinking;
        }
        if same_cwd {
            forked.git_branch = git_branch;
            forked.git_detached = git_detached;
        }
        forked.follow_tail();
        self.sessions.push(forked);
        let new_idx = self.sessions.len() - 1;

        if self.chat_pane_of_token(token, cx).is_some() {
            self.focus_chat(token, window, cx);
        }
        self.activate_session(new_idx, cx);
        self.sync_focus_to_active(window, cx);
        self.sync_sidebar(cx);
        self.focus_input(window, cx);
        self.toast(Notification::success("已分叉到新会话"), cx);
        cx.notify();
    }

    /// 在某个空间里开一个新会话（用该空间的默认内核和目录），并切过去。
    fn open_in_space(&mut self, space: Space, cx: &mut Context<Self>) {
        // 会话列表可能刚被删空（见 `delete_session`），这一路要能空着手走过来
        let leaving = self.sessions.get(self.active).map(|s| s.token);
        let (kind, cwd) = self.space_defaults(space);
        let idx = self.open_session_of(kind, cwd, space.kind());
        self.active = idx;
        self.remember_space(space);
        self.refresh_composer(cx);
        // 切空间留下的空会话顺手收掉（`switch_space` 里这一路没走 `activate_session`）
        if leaving.is_some_and(|leaving| leaving != self.sessions[self.active].token) {
            self.reclaim_blank_sessions(leaving, cx);
        }
    }

    /// 命令面板的「新建聊天 / 新建代码会话」：先切到那个空间，再按那个空间的规矩新建
    ///（已经有空会话就切过去，见 `add_session`）。
    pub(crate) fn new_in_space(&mut self, space: Space, cx: &mut Context<Self>) {
        if space != self.space() {
            self.switch_space(space, cx);
        }
        self.add_session(cx);
    }

    /// 新建一个会话并切过去（在当前空间里：聊天空间建聊天，代码空间按设置的默认内核）。
    pub(crate) fn add_session(&mut self, cx: &mut Context<Self>) {
        let leaving = self.session().token;
        let space = self.space();
        if space == Space::Code {
            let dir = self.session().group_dir().to_path_buf();
            if self.session().task {
                self.add_task_session(cx);
            } else {
                self.add_session_in_project(dir, cx);
            }
            return;
        }
        let kind_of_session = space.kind();
        let (kind, cwd) = self.space_defaults(space);
        // 已经有一个还没开始的空会话（启动时开的、刚点过的）就切过去，别在侧栏堆一串「新会话」；
        // 它要是建过一个没动过的 worktree，顺手清掉（见 worktree.rs）
        let blank = self.sessions.iter().position(|s| {
            !s.ephemeral
                && !s.has_user_message()
                && !s.busy
                && !s.renamed
                && s.kernel == kind
                && s.cwd == cwd
                && s.kind == kind_of_session
        });
        if let Some(idx) = blank {
            self.cleanup_worktree(idx);
        }
        self.active = match blank {
            Some(idx) => idx,
            None => self.open_session_of(kind, cwd, kind_of_session),
        };
        self.remember_space(space);
        // 换会话了：上一条对话猜的灰字作废
        self.suggestion.clear();
        if leaving != self.sessions[self.active].token {
            self.reclaim_blank_sessions(Some(leaving), cx);
        }
        cx.notify();
    }

    /// 在指定目录开（或复用）一个空 Code 会话；任务和项目即使同目录也不能混用。
    fn open_or_reuse_code_session(&mut self, dir: PathBuf, task: bool, cx: &mut Context<Self>) {
        let leaving = self.session().token;
        let kind = self.settings.kernel_for_space(Space::Code);
        let blank = self.sessions.iter().position(|s| {
            !s.ephemeral
                && !s.has_user_message()
                && !s.busy
                && !s.renamed
                && s.kind == SessionKind::Code
                && s.kernel == kind
                && s.cwd == dir
                && s.task == task
                && s.worktree.is_none()
                && s.worktree_busy.is_none()
        });
        let idx = match blank {
            Some(idx) => idx,
            None => {
                let idx = self.open_session_of(kind, dir, SessionKind::Code);
                self.sessions[idx].task = task;
                idx
            }
        };
        self.active = idx;
        self.settings_open = false;
        self.remember_space(Space::Code);
        self.suggestion.clear();
        self.refresh_git_branch(idx, cx);
        self.refresh_composer(cx);
        if leaving != self.sessions[self.active].token {
            self.reclaim_blank_sessions(Some(leaving), cx);
        }
        cx.notify();
    }

    /// 侧栏项目组标题的「+」：新对话直接落在这个项目里。
    pub(crate) fn add_session_in_project(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.register_project(&dir, cx);
        if self.space() != Space::Code {
            self.remember_space(self.space());
            self.settings.space = Space::Code;
            self.update_settings(|s| s.space = Space::Code);
        }
        self.cwd = dir.clone();
        self.project_name = project_label(&dir);
        self.update_settings(|s| s.workspace = Some(dir.clone()));
        self.open_or_reuse_code_session(dir, false, cx);
    }

    /// 「任务」组标题的「+」：默认目录、明确标成任务。
    pub(crate) fn add_task_session(&mut self, cx: &mut Context<Self>) {
        if self.space() != Space::Code {
            self.remember_space(self.space());
            self.settings.space = Space::Code;
            self.update_settings(|s| s.space = Space::Code);
        }
        let dir = self.acp_base.cwd.clone();
        self.open_or_reuse_code_session(dir, true, cx);
    }

    /// 把目录登记进侧栏的项目列表（已经登记过就什么都不做，写盘持久化）。
    /// 凡是用户明确选过一个目录（选文件夹、在项目里继续、组头「+」）都走这里，
    /// 这样空项目也能常驻在侧栏。
    pub(crate) fn register_project(&mut self, dir: &Path, cx: &mut Context<Self>) {
        if dir.as_os_str().is_empty()
            || self.settings.sidebar_projects.iter().any(|p| same_project_path(p, dir))
        {
            return;
        }
        let path = dir.to_path_buf();
        self.save_ui_pref(
            move |s| {
                if !s.sidebar_projects.iter().any(|p| same_project_path(p, &path)) {
                    s.sidebar_projects.push(path.clone());
                }
            },
            cx,
        );
    }

    /// 侧栏导航的「添加项目」：系统对话框选一个目录。
    pub(crate) fn pick_and_add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("添加项目文件夹".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |app, _, cx| app.add_project(dir, cx));
            }
        })
        .detach();
    }

    /// 添加项目：登记进侧栏（没有会话也常驻一组）、顺手展开它那一组，
    /// 并在里面开一个空会话（立刻能开始干活）。
    pub(crate) fn add_project(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.register_project(&dir, cx);
        // 之前折叠过这个项目：加进来却看不见就说不过去了
        let folded =
            self.settings.sidebar_folded.iter().any(|k| {
                k.strip_prefix("dir:").is_some_and(|p| same_project_path(Path::new(p), &dir))
            });
        if folded {
            let target = dir.clone();
            self.save_ui_pref(
                move |s| {
                    s.sidebar_folded.retain(|k| {
                        k.strip_prefix("dir:")
                            .is_none_or(|p| !same_project_path(Path::new(p), &target))
                    });
                },
                cx,
            );
        }
        self.add_session_in_project(dir, cx);
    }

    /// 某个项目下还没归档的会话（侧栏项目组里的那些，不含任务）。
    pub(super) fn project_unarchived_sessions(&self, dir: &Path) -> Vec<usize> {
        (0..self.sessions.len())
            .filter(|&i| {
                let s = &self.sessions[i];
                s.kind == SessionKind::Code
                    && !s.task
                    && !s.meta.as_ref().is_some_and(|m| m.archived)
                    && same_project_path(s.group_dir(), dir)
            })
            .collect()
    }

    /// 这条会话有没有真内容：落过盘或发过消息。纯空会话（刚开、一个字没发）可以随手丢掉。
    pub(super) fn is_real_session(&self, i: usize) -> bool {
        self.sessions[i].meta.is_some() || self.sessions[i].has_user_message()
    }

    /// 项目组头的「X」：没有真会话就直接移除，有就走组头行内确认（真会话会被归档）。
    pub(crate) fn request_remove_project(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let indices = self.project_unarchived_sessions(&dir);
        if indices.iter().any(|&i| self.sessions[i].busy) {
            self.toast(Notification::warning("这个项目里有会话在跑，等它停下来再移除"), cx);
            return;
        }
        // 空项目（或只剩一条没发过消息的空会话）：没有会丢的东西，不用二次确认
        if indices.iter().all(|&i| !self.is_real_session(i)) {
            self.remove_project(&dir, cx);
            return;
        }
        // 侧栏同一时间只留一条编辑 / 确认态
        self.renaming = None;
        self.confirm_delete = None;
        self.confirm_remove_project = Some(dir);
        cx.notify();
    }

    /// 把项目从侧栏移除：真会话归档到「已归档」（零丢失），纯空会话丢掉，
    /// 登记 / 折叠记录一起清掉；当前目录指着它的话切到别的项目，一个都不剩就开个任务对话。
    pub(crate) fn remove_project(&mut self, dir: &Path, cx: &mut Context<Self>) {
        self.confirm_remove_project = None;
        let indices = self.project_unarchived_sessions(dir);
        if indices.iter().any(|&i| self.sessions[i].busy) {
            self.toast(Notification::warning("这个项目里有会话在跑，等它停下来再移除"), cx);
            return;
        }
        let active_token = self.sessions[self.active].token;
        // 真会话归档（不删），空会话丢掉。空会话先只记令牌：连着删几条按下标会错位。
        // 有用户消息但从没落过盘（数据目录不可用）的会话归不到档，也只能丢掉——
        // 留着的话下一帧又会从会话列表里长出一组，看着像移除失败
        let mut blanks: Vec<u64> = Vec::new();
        let mut archive_error: Option<String> = None;
        for i in indices {
            if !self.is_real_session(i) {
                blanks.push(self.sessions[i].token);
                continue;
            }
            self.cleanup_worktree(i);
            let s = &mut self.sessions[i];
            match &mut s.meta {
                Some(meta) => {
                    meta.archived = true;
                    if let Some(store) = &self.store
                        && let Err(err) = store.save_meta(meta)
                    {
                        archive_error.get_or_insert_with(|| err.to_string());
                    }
                }
                None => blanks.push(s.token),
            }
        }
        for token in blanks {
            if let Some(idx) = self.session_index(token) {
                self.drop_blank_session(idx, cx);
            }
        }
        if let Some(err) = archive_error {
            self.toast(Notification::error(format!("会话没能归档：{err}")), cx);
        }
        // 登记、折叠记录，以及「新会话默认开在这里」的 workspace 一起清掉
        let target = dir.to_path_buf();
        let fallback = self
            .settings
            .sidebar_projects
            .iter()
            .find(|p| !same_project_path(p, dir) && p.is_dir())
            .cloned();
        let keep = target.clone();
        self.save_ui_pref(
            move |s| {
                s.sidebar_projects.retain(|p| !same_project_path(p, &keep));
                s.sidebar_folded.retain(|k| {
                    k.strip_prefix("dir:").is_none_or(|p| !same_project_path(Path::new(p), &keep))
                });
                if s.workspace.as_deref().is_some_and(|w| same_project_path(w, &keep)) {
                    s.workspace = fallback.clone();
                }
            },
            cx,
        );
        if same_project_path(&self.cwd, dir) {
            self.cwd = self.settings.workspace.clone().unwrap_or_else(|| self.acp_base.cwd.clone());
            self.project_name = project_label(&self.cwd);
        }
        // 当前会话被删 / 归档了：有干净的空会话就切过去，没有就按空间默认开一个
        // （别退回某条很久以前的历史对话，那等于替用户切换上下文）
        let space = self.space();
        let still_there = self
            .session_index(active_token)
            .filter(|&i| !self.sessions[i].meta.as_ref().is_some_and(|m| m.archived));
        match still_there {
            Some(idx) => self.active = idx,
            None => {
                let blank = self.sessions.iter().position(|s| {
                    !s.ephemeral
                        && s.kind == space.kind()
                        && !s.meta.as_ref().is_some_and(|m| m.archived)
                        && !s.busy
                        && !s.has_user_message()
                });
                match blank {
                    Some(idx) => self.activate_session(idx, cx),
                    None => self.open_in_space(space, cx),
                }
            }
        }
        self.suggestion.clear();
        cx.notify();
    }

    /// 丢掉一条还没落盘的空会话（它没有日志文件，只是从内存和内核里撤掉）。
    fn drop_blank_session(&mut self, idx: usize, cx: &mut Context<Self>) {
        let kernel = self.session_kernel(idx);
        let s = &mut self.sessions[idx];
        s.cancel_pending_permissions(kernel.as_ref());
        s.cancel_token += 1;
        if let (Some(kernel), Some(id)) = (&kernel, s.acp_id.clone()) {
            kernel.close_session(&id);
        }
        let removed = self.sessions.remove(idx);
        self.sidebar_expanded_children.remove(&removed.token);
        self.cleanup_worktree_of(&removed, cx);
    }

    /// 真输入框（连同待发图片 / 文本附件）此刻是不是空的。
    fn composer_input_blank(&self, cx: &App) -> bool {
        self.input.read(cx).value().trim().is_empty()
            && self.pending.is_empty()
            && self.pending_files.is_empty()
    }

    /// 这个会话有没有还没发出去的草稿：在真输入框里（该输入框属于 `owners`），
    /// 或切走时存进了 `chat_drafts`。
    fn has_composer_draft(&self, token: u64, owners: &[u64], input_blank: bool) -> bool {
        if owners.contains(&token) {
            return !input_blank;
        }
        self.chat_drafts.get(&token).is_some_and(|draft| !draft.is_blank())
    }

    /// 收掉离开后不再需要的空会话（未落盘、没用户消息、没草稿、没开在分屏里）。
    ///
    /// `leaving` 是刚离开的那个会话：聚焦的那块 Pane 还挂着它的 token，下一帧才换绑，
    /// 所以它不算「开在分屏里」（同一会话最多一块 Pane，其余并排的 Pane 照样挡住回收）。
    /// 返回回收了几个。
    pub(crate) fn reclaim_blank_sessions(
        &mut self,
        leaving: Option<u64>,
        cx: &mut Context<Self>,
    ) -> usize {
        // 设置页盖着的时候不动：关掉设置页多半要回到原来的会话
        if self.settings_open {
            return 0;
        }
        let Some(active_token) = self.sessions.get(self.active).map(|s| s.token) else {
            return 0;
        };
        let input_blank = self.composer_input_blank(cx);
        // 真输入框里的草稿属于聚焦的那块 Pane；没有 Pane 聚焦时属于活跃会话。
        // `activate_session` 里 `active` 已经换过去、Pane 还没换绑，把离开的那个也补上
        let owners: Vec<u64> = match self.focused_chat {
            Some(token) => vec![token],
            None => {
                let mut owners = vec![active_token];
                if let Some(leaving) = leaving
                    && leaving != active_token
                {
                    owners.push(leaving);
                }
                owners
            }
        };
        let mut displayed: Vec<u64> = Vec::new();
        for pane in self.chat_panes.iter().filter_map(|pane| pane.upgrade()) {
            let token = pane.read(cx).token();
            if leaving == Some(token) && self.focused_chat == Some(token) {
                continue;
            }
            displayed.push(token);
        }
        // 先只记令牌：按下标边删边找会错位
        let tokens: Vec<u64> = self
            .sessions
            .iter()
            .filter(|s| {
                s.token != active_token
                    && s.is_reclaimable_blank()
                    && !displayed.contains(&s.token)
                    && !self.has_composer_draft(s.token, &owners, input_blank)
            })
            .map(|s| s.token)
            .collect();
        if tokens.is_empty() {
            return 0;
        }
        for token in &tokens {
            self.chat_drafts.remove(token);
            // 侧问的影子会话指着被回收的主会话：一并摘掉，免得指向不存在的 token
            self.side_chat_sources.retain(|_, source| source != token);
            for slot in &mut self.last_active {
                if *slot == Some(*token) {
                    *slot = None;
                }
            }
            if self.confirm_delete == Some(*token) {
                self.confirm_delete = None;
            }
            if self.renaming == Some(*token) {
                self.renaming = None;
            }
            if let Some(idx) = self.session_index(*token) {
                self.drop_blank_session(idx, cx);
            }
        }
        if let Some(idx) = self.index_of_token(active_token) {
            self.active = idx;
        }
        self.sync_sidebar(cx);
        tokens.len()
    }

    /// 在某种内核上开一个 Code 会话，返回下标（`rerun_on` / worktree 那几处用）。
    fn open_session(&mut self, kind: KernelChoice, cwd: PathBuf) -> usize {
        self.open_session_of(kind, cwd, SessionKind::Code)
    }

    /// 在某种内核上开一个会话，返回下标。自研内核随默认会话启动；
    /// 外部 agent 等首次发送，连接就绪后再创建会话。
    fn open_session_of(&mut self, kind: KernelChoice, cwd: PathBuf, sk: SessionKind) -> usize {
        // 自研内核保持现有启动路径；外部 agent 等首次发送时再启动。
        if !self.settings.needs_setup() && kind == KernelChoice::Builtin {
            self.ensure_kernel(&kind);
        }
        let token = self.next_token;
        self.next_token += 1;
        self.sessions.push(self.new_session_of(kind, cwd, token, sk));
        self.request_pending_sessions();
        self.sessions.len() - 1
    }

    /// 新建一个会话（还没向内核要）。设置里开着「自动」（自研内核）时，新对话默认就用它：
    /// 先改界面上的选中项，内核会话建立（Started）后再交给内核。
    /// 没为 `cwd` 选过文件夹的会话算**任务**（侧栏归到「任务」区，见 `sidebar.rs`）；
    /// 聊天会话没有工作目录，恒为任务之外（`task = false`，侧栏按日期分组）
    fn new_session_of(
        &self,
        kind: KernelChoice,
        cwd: PathBuf,
        token: u64,
        sk: SessionKind,
    ) -> Session {
        let is_builtin = kind == KernelChoice::Builtin;
        let mut session = Session::of_kind(token, kind, cwd.clone(), sk);
        session.sync_builtin_modes(self.settings.auto_mode_default());
        session.task = sk == SessionKind::Code && !self.is_project_dir(&cwd);
        if sk == SessionKind::Chat {
            // 联网默认值取设置里的「默认联网」，用户可以在输入框里随时关
            session.web = self.settings.chat.web;
            session.pending_web = Some(session.web);
        }
        if is_builtin && sk == SessionKind::Code && self.settings.auto_mode_default() {
            session.default_to(MODE_AUTO_ID);
        }
        // agent 档案记着上次用的模型：Started 后 agent 没报模型就切过去
        if let KernelChoice::Acp(id) = &session.kernel {
            session.last_model = self.settings.acp.get(id).and_then(|a| a.last_model.clone());
        }
        session
    }

    /// 这个目录是不是项目：默认目录（环境变量给的或启动目录）以外的都是用户选过的；
    /// 默认目录本身只有在侧栏「项目」菜单里明确选过（记进设置）或登记成项目了才算。
    /// 不是项目的，在里面的对话算任务
    pub(super) fn is_project_dir(&self, dir: &Path) -> bool {
        self.settings.workspace.as_deref().is_some_and(|w| same_project_path(w, dir))
            || self.settings.sidebar_projects.iter().any(|p| same_project_path(p, dir))
            || !same_project_path(dir, &self.acp_base.cwd)
    }

    /// 把一个还没对话的会话换到另一种内核上：原地换成新会话，
    /// 旧内核会话的迟到事件因为令牌 / 内核不同会被忽略。
    pub(crate) fn rebind_session(
        &mut self,
        idx: usize,
        kind: KernelChoice,
        cx: &mut Context<Self>,
    ) {
        let s = &self.sessions[idx];
        if s.kernel == kind || s.has_user_message() || s.busy {
            return;
        }
        let cwd = s.cwd.clone();
        self.replace_session(idx, kind, cwd, cx);
    }

    /// 空会话里换内核，并把这次选择记成默认：之后新建的 Code 会话沿用。
    /// 只对还没对话、没在跑的 Code 会话生效（聊天会话永远是自研内核）。
    pub(crate) fn choose_session_kernel(&mut self, kind: KernelChoice, cx: &mut Context<Self>) {
        if self.refuse_managed(self.active, cx) {
            return;
        }
        let s = &self.sessions[self.active];
        if s.is_chat() || s.has_user_message() || s.busy || s.kernel == kind {
            return;
        }
        self.rebind_session(self.active, kind.clone(), cx);
        self.update_settings(|s| s.kernel = Some(kind.clone()));
        self.refresh_composer(cx);
        cx.notify();
    }

    /// 第 `idx` 个会话原地换成 `kind` 内核、`cwd` 目录下的新会话（调用方保证它还没对话）。
    fn replace_session(
        &mut self,
        idx: usize,
        kind: KernelChoice,
        cwd: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let old = self.session_kernel(idx);
        self.sessions[idx].cancel_pending_permissions(old.as_ref());
        if kind == KernelChoice::Builtin {
            self.ensure_kernel(&kind);
        }
        let token = self.next_token;
        self.next_token += 1;
        // 原地换内核要沿用原来的会话类型、任务归属和 worktree 元信息：
        // 直接 new_session 会把它重算成 Code / 任务，或把 worktree 丢掉
        let (task, worktree, sk) = {
            let s = &self.sessions[idx];
            (s.task, s.worktree.clone(), s.kind)
        };
        let mut fresh = self.new_session_of(kind, cwd, token, sk);
        fresh.task = task;
        fresh.worktree = worktree;
        self.sessions[idx] = fresh;
        self.request_pending_sessions();
        self.refresh_git_branch(idx, cx);
    }

    /// 侧栏切换项目：设为新会话的默认目录并记进设置；
    /// 当前会话还没对话就原地换到这个目录，已有对话就在那里开一个新会话（对话中途不换目录）。
    /// 选过文件夹之后，在当前这个目录里的对话不再算「任务」（见 `Session::task`）
    pub(crate) fn switch_workspace(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if self.refuse_managed(self.active, cx) {
            return;
        }
        self.register_project(&dir, cx);
        self.project_name = project_label(&dir);
        self.cwd = dir.clone();
        self.update_settings(|s| s.workspace = Some(dir.clone()));
        let s = self.session();
        let (same_dir, has_chat, kind, task) =
            (s.cwd == dir, s.has_user_message() || s.busy, s.kernel.clone(), s.task);
        let mut refresh = false;
        if !same_dir {
            if has_chat {
                self.active = self.open_session(self.settings.kernel(), dir);
                refresh = true;
            } else {
                // 原地换目录时由 `replace_session` 刷新分支缓存
                self.replace_session(self.active, kind, dir, cx);
            }
        } else if task {
            // 选的就是它已经在跑的目录：只是从「任务」改成项目，对话不动
            self.sessions[self.active].task = false;
            self.save_task(self.active);
            refresh = true;
        }
        if refresh {
            let active = self.active;
            self.refresh_git_branch(active, cx);
        }
        cx.notify();
    }

    /// 侧栏「项目」菜单里的「不选项目（任务）」：当前对话回到任务区。
    /// 已经跑在默认目录里就只改归类；还没对话就原地换到默认目录，否则在默认目录另开一个（对话中途不换目录）。
    pub(crate) fn as_task(&mut self, cx: &mut Context<Self>) {
        if self.refuse_managed(self.active, cx) {
            return;
        }
        let default_dir = self.acp_base.cwd.clone();
        let s = self.session();
        let (same_dir, has_chat, kind) =
            (s.cwd == default_dir, s.has_user_message() || s.busy, s.kernel.clone());
        let mut refresh = false;
        if same_dir {
            self.sessions[self.active].task = true;
            self.save_task(self.active);
            refresh = true;
        } else if !has_chat {
            // 原地换目录时由 `replace_session` 刷新分支缓存
            self.replace_session(self.active, kind, default_dir, cx);
            self.sessions[self.active].task = true;
        } else {
            let idx = self.open_session(kind, default_dir);
            self.sessions[idx].task = true;
            self.active = idx;
            refresh = true;
        }
        if refresh {
            let active = self.active;
            self.refresh_git_branch(active, cx);
        }
        cx.notify();
    }

    /// 把第 `idx` 个会话的「任务」归类写进元信息（还没落盘的会话在建档时按 `Session::task` 写）。
    fn save_task(&mut self, idx: usize) {
        let Some(store) = &self.store else {
            return;
        };
        let s = &mut self.sessions[idx];
        if let Some(meta) = &mut s.meta {
            meta.task = s.task;
            let _ = store.save_meta(meta);
        }
    }

    /// 「在项目里继续…」（顶栏的按钮）：选一个目录，把当前聊天接到那个目录的 Code 会话里。
    pub(crate) fn continue_in_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选一个项目目录，把这段聊天接过去".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |app, _, cx| app.continue_in_dir(dir, cx));
            }
        })
        .detach();
    }

    /// 侧栏「项目」菜单里的「选择文件夹…」：系统对话框选一个目录切过去。
    pub(crate) fn pick_workspace(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择工作目录".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |app, cx| app.switch_workspace(dir, cx));
            }
        })
        .detach();
    }

    /// 侧栏「项目」菜单列出的工作目录：默认目录在前，其余按代码会话最近活动排，最多 8 个。
    /// 登记过的项目（哪怕还没有会话）也列出来，刚添加的空项目马上能选到。
    /// 不列聊天占位目录和 worktree 目录，已不存在的略去。
    pub(crate) fn recent_workspaces(&self) -> Vec<PathBuf> {
        // 无元信息的会话（刚开、还没落盘）视为最新；排序稳定，默认目录排在同为最新的前面
        let mut dirs: Vec<(&Path, u64)> = vec![(self.cwd.as_path(), u64::MAX)];
        // 登记过的项目也算候选（没有活动记录，按「刚开」排）
        for dir in &self.settings.sidebar_projects {
            if !dirs.iter().any(|(d, _)| same_project_path(d, dir)) {
                dirs.push((dir.as_path(), u64::MAX));
            }
        }
        for s in
            self.sessions.iter().filter(|s| s.kind == SessionKind::Code && s.worktree.is_none())
        {
            let dir = &s.cwd;
            let at = s.meta.as_ref().map_or(u64::MAX, |m| m.updated_ms);
            match dirs.iter_mut().find(|(d, _)| same_project_path(d, dir.as_path())) {
                Some((_, last)) => *last = (*last).max(at),
                None => dirs.push((dir.as_path(), at)),
            }
        }
        dirs.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
        dirs.into_iter().map(|(d, _)| d.to_path_buf()).filter(|d| d.is_dir()).take(8).collect()
    }

    /// 按需加载历史日志或显示快照；显示快照恢复保留原会话，后台结果按令牌和快照身份接回。
    fn ensure_history_loaded(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.sessions[idx].history_loaded || self.sessions[idx].history_loading {
            return;
        }
        if let Some(snapshot) = self.sessions[idx].display_snapshot.clone() {
            let token = self.sessions[idx].token;
            self.sessions[idx].history_loading = true;
            self.sessions[idx].history_error = None;
            cx.spawn(async move |this, cx| {
                let started = Instant::now();
                let (snapshot, result) = cx
                    .background_executor()
                    .spawn(async move {
                        let result = snapshot.read();
                        (snapshot, result)
                    })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    let Some(idx) = app.session_index(token) else { return };
                    if !app.sessions[idx]
                        .display_snapshot
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &snapshot))
                    {
                        return;
                    }
                    app.sessions[idx].history_loading = false;
                    match result {
                        Ok(data) => {
                            app.sessions[idx].restore_display(data);
                            eprintln!(
                                "[perf] display_wake total_ms={:.3}",
                                started.elapsed().as_secs_f64() * 1000.
                            );
                            app.finish_history_load(idx, cx);
                        }
                        Err(error) => {
                            app.sessions[idx].history_error =
                                Some(format!("恢复这段对话失败：{error:#}。切回可重试。"));
                        }
                    }
                    app.notify_control_waiters();
                    app.sync_sidebar(cx);
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let (Some(store), Some(meta)) = (self.store.clone(), self.sessions[idx].meta.clone())
        else {
            return;
        };
        let token = self.sessions[idx].token;
        self.sessions[idx].history_loading = true;
        self.sessions[idx].history_error = None;
        cx.spawn(async move |this, cx| {
            let started_at = Instant::now();
            let result = cx.background_executor().spawn(async move { store.load(&meta.id) }).await;
            this.update(cx, |app, cx| {
                crate::perf_elapsed("history_open", started_at);
                let Some(idx) = app.sessions.iter().position(|s| s.token == token) else {
                    return;
                };
                match result {
                    Ok(records) => {
                        let Some(meta) = app.sessions[idx].meta.clone() else { return };
                        let reveal = app.sessions[idx].pending_reveal_turn;
                        let old = &app.sessions[idx];
                        // 冷回收时留下的显示状态（滚动位置、展开的组）跟着新读出来的会话走
                        let display_scroll = old.display_scroll;
                        let follow = old.follow;
                        let open_groups = old.open_groups.clone();
                        let folded_live_groups = old.folded_live_groups.clone();
                        let changes_open = old.changes_open.clone();
                        let plan_folded = old.plan_folded;
                        let git_branch = old.git_branch.clone();
                        let git_detached = old.git_detached;
                        // 托管子会话的运行期父链接不在元信息里，整对象重建时要带上
                        let parent_token = old.parent_token;
                        let mut loaded = Session::from_records(token, meta, records, &app.settings);
                        loaded.parent_token = parent_token;
                        loaded.diff_revision = app.sessions[idx].diff_revision + 1;
                        loaded.diff_epoch = app.sessions[idx].diff_epoch + 1;
                        loaded.pending_reveal_turn = reveal;
                        loaded.display_scroll = display_scroll;
                        loaded.follow = follow;
                        loaded.open_groups = open_groups;
                        loaded.folded_live_groups = folded_live_groups;
                        loaded.changes_open = changes_open;
                        loaded.plan_folded = plan_folded;
                        loaded.git_branch = git_branch;
                        loaded.git_detached = git_detached;
                        loaded.queued = std::mem::take(&mut app.sessions[idx].queued);
                        loaded.compact_queued = app.sessions[idx].compact_queued;
                        app.sessions[idx] = loaded;
                        app.finish_history_load(idx, cx);
                    }
                    Err(err) => {
                        let s = &mut app.sessions[idx];
                        s.history_loading = false;
                        s.history_error = Some(format!("读取历史会话失败：{err}"));
                    }
                }
                app.notify_control_waiters();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn finish_history_load(&mut self, idx: usize, cx: &mut Context<Self>) {
        let token = self.sessions[idx].token;
        let events = std::mem::take(&mut self.sessions[idx].deferred_events);
        let replayed = !events.is_empty();
        for (key, routed) in events {
            if let KernelEvent::ChildSessionPrompted { child_session_id, prompt, model } =
                &routed.event
                && routed.session.as_deref() == Some(child_session_id.as_str())
                && let Some(idx) = self.session_index(token)
            {
                self.append_managed_prompt(idx, prompt.clone(), model);
            } else {
                self.apply_kernel_event(key, routed, true, cx);
            }
        }
        let Some(idx) = self.session_index(token) else { return };
        self.sessions[idx].touch();
        if replayed && self.sessions[idx].is_agent_managed() && !self.sessions[idx].busy {
            self.finish_managed_display(idx, cx);
        }
        if self.active == idx {
            self.probe_context_window(idx, cx);
            self.settle_undo();
            self.reveal_pending_turn(idx);
        }
        // 读取期间的消息留在队列；启动历史需续接内核，显示快照沿用原来的会话绑定。
        if !self.queued_compaction(idx) {
            if self.sessions[idx].restored && !self.sessions[idx].queued.is_empty() {
                let queued = self.sessions[idx].queued.remove(0);
                self.persist_queued(idx, cx);
                self.submit_to(idx, queued.into_prompt(), cx);
            } else {
                self.dispatch_queued(idx, cx);
                self.dispatch_background(idx, cx);
            }
        }
    }

    /// 切到第 `i` 个会话（侧栏点击 / 快捷键共用）：重开会话的模型名从日志恢复了，
    /// 但窗口大小可能还没缓存过，顺带悄悄探测一次（见 [`Self::probe_context_window`]）。
    pub(crate) fn activate_session(&mut self, i: usize, cx: &mut Context<Self>) {
        let leaving = self.sessions[self.active].token;
        self.active = i;
        let mut restored_blocks = false;
        if self.sessions[i].has_external_blocks() || self.sessions[i].blocks_error.is_some() {
            let started = Instant::now();
            match self.sessions[i].restore_all_blocks() {
                Ok(count) => {
                    restored_blocks = count > 0;
                    if count > 0 {
                        eprintln!(
                            "[perf] warm_wake entries={count} total_ms={:.3}",
                            started.elapsed().as_secs_f64() * 1000.
                        );
                    }
                }
                Err(error) => eprintln!("[perf] warm_wake error={error}"),
            }
        }
        self.settings_open = false;
        self.sessions[i].touch();
        // 从搜索结果、系统通知点进别的空间的会话时自动切过去（空间本来就是它那个）
        let space = Space::of(self.sessions[i].kind);
        if space != self.space() {
            self.settings.space = space;
            self.update_settings(|s| s.space = space);
        }
        self.last_active[Self::space_slot(space)] = Some(self.sessions[i].token);
        self.sessions[i].wheel = None;
        self.sessions[i].release_pin();
        self.ensure_history_loaded(i, cx);
        self.refresh_git_branch(i, cx);
        self.wake_kernel_session(i, cx);
        // worktree 目录被用户删了 / 换了电脑：切过来时试着重新检出接上（见 worktree.rs）
        if ChatApp::worktree_is_missing(&self.sessions[i]) {
            self.repair_worktree(i, cx);
        }
        // worktree 会话：切过来时读一次分支现状（后台跑），chip 上才显示「几个文件 / 领先几个」，
        // 主目录那边的变化（换了分支、有了改动）也在这时候反映到菜单里
        if self.sessions[i].worktree.is_some() {
            self.refresh_worktree(i, cx);
        }
        // 换会话了：上一条对话猜的灰字作废，输入框里的字留着，停顿一下会为新会话重猜
        self.suggestion.clear();
        // 猜的「下一句」也一样：那句话是接着另一个对话说的
        self.next_suggestion.clear();
        self.refresh_composer(cx);
        self.schedule_suggestion(cx);
        if self.sessions[i].history_loaded {
            self.probe_context_window(i, cx);
            self.settle_undo();
            self.reveal_pending_turn(i);
        }
        if restored_blocks {
            self.dispatch_queued(i, cx);
        }
        // 切走了：留在原地、一个字没发的空会话顺手收掉（有草稿 / 还开在别的分屏里的留着）
        if leaving != self.sessions[self.active].token {
            self.reclaim_blank_sessions(Some(leaving), cx);
        }
        cx.notify();
    }

    /// 失败卡片上的「继续」：这一轮已经做了一部分，发一句「继续」让模型接着做
    /// （上下文里有做过的步骤和失败记录），不把整轮重来。
    pub(crate) fn resume_turn(&mut self, cx: &mut Context<Self>) {
        let idx = self.active;
        if self.refuse_managed(idx, cx) {
            return;
        }
        if self.sessions[idx].busy {
            return;
        }
        self.submit_to(
            idx,
            UserPrompt { text: "继续".into(), images: Vec::new(), attachments: Vec::new() },
            cx,
        );
    }

    /// 失败卡片上的「重试」：把第 `failed_idx` 行所在这一轮的用户消息原样再发一遍。
    pub(crate) fn retry_turn(&mut self, failed_idx: usize, cx: &mut Context<Self>) {
        let idx = self.active;
        if self.refuse_managed(idx, cx) {
            return;
        }
        let s = &self.sessions[idx];
        if s.busy {
            return;
        }
        let Some(user) = s.turn_prompt(failed_idx) else {
            return;
        };
        let Some(prompt) = self.resend_prompt(idx, user, cx) else {
            return;
        };
        self.submit_to(idx, prompt, cx);
    }

    /// 把对话里的一条用户消息还原成能再发一遍的提示词（重试 / 换内核重跑）。
    ///
    /// 气泡里那行附件名不是用户打的字，去掉；文本附件这次运行里还在就原样带上。
    /// 从日志恢复的会话里附件内容已经不在手里：照发用户的话，并提示一句。
    fn resend_prompt(
        &mut self,
        idx: usize,
        item_idx: usize,
        cx: &mut Context<Self>,
    ) -> Option<UserPrompt> {
        let Some(ChatItem::User { text, images, files }) =
            self.sessions[idx].transcript.get(item_idx)
        else {
            return None;
        };
        let typed = claudesktop_core::attach::strip_display(text);
        let lost = files.is_empty() && typed.len() != text.len();
        let prompt = UserPrompt {
            text: typed.to_string(),
            images: images.iter().filter_map(|p| load_prompt_image(p)).collect(),
            attachments: files.as_ref().clone(),
        };
        if lost {
            self.toast(
                Notification::warning(
                    "这条消息的文本附件已经不在了，只重发了文字和图片；需要的话请重新添加文件",
                ),
                cx,
            );
        }
        Some(prompt)
    }

    /// 同一任务换个内核跑：拿当前会话里第 `item_idx` 条用户消息，在 `kind` 上新开会话发出去。
    pub(crate) fn rerun_on(&mut self, item_idx: usize, kind: KernelChoice, cx: &mut Context<Self>) {
        let src = self.active;
        let Some(prompt) = self.resend_prompt(src, item_idx, cx) else {
            return;
        };
        let from = self.sessions[src].title.clone();
        let cwd = self.sessions[src].cwd.clone();
        let idx = self.open_session(kind.clone(), cwd);
        self.active = idx;
        self.sessions[idx].note(format!(
            "同一任务换到「{}」上跑（原会话：{from}）",
            kind.label(&self.settings.acp)
        ));
        // 内核不可用时 submit_to 会给出提示
        if self.sessions[idx].ready || self.kernel_of(&kind).is_none() {
            self.submit_to(idx, prompt, cx);
        } else {
            self.sessions[idx].autoprompt = Some(prompt);
        }
        cx.notify();
    }

    /// 压测钩子：`CLAUDESKTOP_STRESS_SESSIONS=N` 生成 N 个历史会话并逐轮激活。
    /// 每个会话 80 轮问答、每轮回复约 12 KB，合计约 1 MB/会话（50 个约 50 MB，
    /// 超 32 MiB 显示预算，用来触发回收）。`CLAUDESKTOP_STRESS_ROUNDS` 默认 3。
    pub(crate) fn debug_stress_sessions(
        &mut self,
        n: usize,
        rounds: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.store.clone() else {
            eprintln!("[stress] 无存储目录，跳过会话压测");
            return;
        };
        let mut ids = Vec::with_capacity(n);
        for i in 0..n {
            let title = format!("压测会话 {i}");
            let created = store.create(&title, self.cwd.clone(), "");
            let (meta, mut log) = match created {
                Ok(pair) => pair,
                Err(err) => {
                    eprintln!("[stress] 建会话失败: {err}");
                    continue;
                }
            };
            for j in 0..80 {
                let ask = format!("第 {i} 会话第 {j} 轮：请给出一段足够长的说明");
                if let Err(err) = log.append(Record::user(&ask)) {
                    eprintln!("[stress] 写日志失败: {err}");
                    break;
                }
                let answer = "0123456789abcdef".repeat(800);
                let event = KernelEvent::AgentMessageChunk { text: answer };
                if let Err(err) = log.append(Record::Event { event }) {
                    eprintln!("[stress] 写日志失败: {err}");
                    break;
                }
            }
            let _ = log.append(Record::Turn {
                at_ms: 0,
                model: Some("stress".into()),
                input_tokens: 80,
                output_tokens: 80 * 800,
                elapsed_ms: Some(80),
                context_tokens: Some(80 * 800),
                forked: false,
            });
            if let Err(err) = store.save_meta(&meta) {
                eprintln!("[stress] 写元信息失败: {err}");
            }
            let token = self.next_token;
            self.next_token += 1;
            let session = Session::placeholder(token, meta, &self.settings);
            self.sessions.push(session);
            ids.push(self.sessions.len() - 1);
        }
        if ids.is_empty() {
            return;
        }
        self.session_stress = Some(SessionStress { ids, round: 0, next: 0, rounds, done_at: None });
        self.sync_sidebar(cx);
        cx.notify();
    }

    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn debug_agent_completion(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let column = text.chars().count() as u32;
        self.input.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_cursor_position(Position::new(0, column), window, cx);
        });
        self.focus_input(window, cx);
        self.update_completion(cx);
    }

    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn debug_authenticate_first(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self
            .session()
            .auth
            .as_ref()
            .and_then(|auth| auth.methods.first())
            .map(|method| method.id.clone())
        {
            self.authenticate_agent(id, cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            for _ in 0..400 {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let done = this
                    .update(cx, |app, cx| {
                        let id = app
                            .session()
                            .auth
                            .as_ref()
                            .and_then(|auth| auth.methods.first())
                            .map(|method| method.id.clone());
                        let found = id.is_some();
                        if let Some(id) = id {
                            app.authenticate_agent(id, cx);
                        }
                        found
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn debug_answer_elicitation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(idx) = self.session().pending_question() else {
            cx.spawn_in(window, async move |this, cx| {
                for _ in 0..400 {
                    cx.background_executor().timer(Duration::from_millis(50)).await;
                    let done = this
                        .update_in(cx, |app, window, cx| {
                            if app.session().pending_question().is_some() {
                                app.debug_answer_elicitation(window, cx);
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(true);
                    if done {
                        break;
                    }
                }
            })
            .detach();
            return;
        };
        let questions = match self.session().transcript.get(idx) {
            Some(ChatItem::Question { questions, .. }) => questions.clone(),
            _ => return,
        };
        for (q, question) in questions.iter().enumerate() {
            match question.kind {
                claudesktop_core::QuestionKind::Text
                | claudesktop_core::QuestionKind::Number
                | claudesktop_core::QuestionKind::Integer => {
                    let text = match question.kind {
                        claudesktop_core::QuestionKind::Number => "3.5",
                        claudesktop_core::QuestionKind::Integer => "3",
                        _ => "demo",
                    };
                    self.input.update(cx, |state, cx| state.set_value(text, window, cx));
                    self.submit_freeform_question(window, cx);
                }
                claudesktop_core::QuestionKind::Choice
                | claudesktop_core::QuestionKind::Boolean => {
                    if !question.options.is_empty() {
                        self.pick_question(idx, q, 0, window, cx);
                    }
                    if question.multi_select && question.options.len() > 1 {
                        self.pick_question(idx, q, 1, window, cx);
                    }
                    if question.multi_select || q + 1 == questions.len() {
                        self.submit_question(idx, cx);
                    }
                }
            }
        }
    }

    /// 调试钩子：CLAUDESKTOP_OPEN=sample-reply，把 `tools/markdown-sample.md` 作为一轮
    /// 回复摆进当前会话——无头截图验证回复排版用（见「方案-回复排版对比修复.md」）。
    pub(crate) fn debug_sample_reply(&mut self, cx: &mut Context<Self>) {
        let s = &mut self.sessions[self.active];
        s.transcript.push(ChatItem::User {
            text: "daemon 排障进展到哪了".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript
            .push(ChatItem::Agent(include_str!("../../../../tools/markdown-sample.md").into()));
        cx.notify();
    }

    /// 调试钩子：CLAUDESKTOP_OPEN=sample-code，摆出多语言代码块回复，用于无头截图检查语法高亮。
    pub(crate) fn debug_sample_code(&mut self, cx: &mut Context<Self>) {
        let s = &mut self.sessions[self.active];
        s.transcript.push(ChatItem::User {
            text: "请用 Rust、Python、TypeScript 和 Shell 写几个简短示例".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Agent(
            concat!(
                "下面是各语言的简短示例：\n\n",
                "```rust\n",
                "/// 统计条目数量\n",
                "pub fn count_items(items: &[&str]) -> usize {\n",
                "    let total = items.iter().filter(|s| !s.is_empty()).count();\n",
                "    println!(\"valid = {total}\");\n",
                "    total\n",
                "}\n",
                "```\n\n",
                "```python\n",
                "def greet(name: str, times: int = 2) -> list[str]:\n",
                "    # 返回问候语列表\n",
                "    return [f\"Hello, {name}!\" for _ in range(times)]\n",
                "```\n\n",
                "```typescript\n",
                "interface Config { readonly port: number; debug?: boolean }\n",
                "export async function start(cfg: Config): Promise<void> {\n",
                "  console.log(`listening on :${cfg.port}`);\n",
                "}\n",
                "```\n\n",
                "```json\n",
                "{\"name\": \"claudesktop\", \"port\": 4390, \"enabled\": true}\n",
                "```\n\n",
                "```shell\n",
                "cargo test --workspace && echo \"done\"\n",
                "```\n",
            )
            .into(),
        ));
        cx.notify();
    }

    /// 调试钩子：CLAUDESKTOP_OPEN=question[:multi|:many|:picked]，摆一张待答的提问卡
    /// （单题单选 / 单题多选 / 三题带「自己说」/ 多选已勾两项并填了自定义文本），
    /// 供无头截图和手动核对面板排版。
    pub(crate) fn debug_question(&mut self, kind: &str, cx: &mut Context<Self>) {
        let option =
            |label: &str, description: Option<&str>| claudesktop_core::QuestionOptionView {
                label: label.into(),
                description: description.map(Into::into),
                value: None,
            };
        let question = |text: &str, header: &str, multi: bool, options: Vec<_>| {
            claudesktop_core::QuestionView {
                question: text.into(),
                header: Some(header.into()),
                options,
                multi_select: multi,
                ..Default::default()
            }
        };
        let rewrite = || {
            vec![
                option("重写这段", Some("覆盖整个文件，旧内容不再保留")),
                option("只改这几行", Some("按行替换，其余保持原样")),
            ]
        };
        let (prompt, questions) = if kind == "multi" || kind == "picked" {
            (
                "先把这几块一起动一遍",
                vec![question(
                    "这一轮动哪几块？",
                    "范围",
                    true,
                    vec![
                        option("内核", Some("自研 ask_user 的多选与自定义回答")),
                        option("界面", Some("提问面板的题签与行内输入")),
                        option("文档", Some("同步 gpui-ui 与 kernel-and-mcp")),
                    ],
                )],
            )
        } else if kind == "many" {
            (
                "照这个方案往下改",
                vec![
                    question("先动哪一块？", "范围", false, rewrite()),
                    question(
                        "要顺手补测试吗？",
                        "测试",
                        false,
                        vec![
                            option("补上", Some("内核与会话各加一条")),
                            option("先不补", Some("留到下一轮一起做")),
                        ],
                    ),
                    question(
                        "提交方式呢？",
                        "提交",
                        false,
                        vec![
                            option("直接提交", Some("本地一条 conventional commit")),
                            option("开 PR", Some("推分支等 CI")),
                        ],
                    ),
                ],
            )
        } else {
            ("这段怎么改", vec![question("用哪种方式改？", "改法", false, rewrite())])
        };
        let total = questions.len();
        let picks = vec![None; total];
        let mut multi_picks = vec![Vec::new(); total];
        let mut custom_answers = vec![String::new(); total];
        let mut custom_selected = vec![false; total];
        // `question:picked`：多选勾上两项再加一句自己的话，用来核对已选底色和勾选图标
        if kind == "picked" {
            multi_picks[0] = vec![0, 2];
            custom_selected[0] = true;
            custom_answers[0] = "顺便把 HANDOFF 一起过一遍".into();
        }
        let s = &mut self.sessions[self.active];
        s.transcript.push(ChatItem::User {
            text: prompt.into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Question {
            id: 9_999_999,
            subagent: None,
            picks,
            multi_picks,
            text_answers: vec![None; total],
            answered: vec![false; total],
            custom_answers,
            custom_selected,
            cursor: 0,
            questions,
            answer: None,
        });
        s.follow_tail();
        cx.notify();
    }

    /// 调试钩子：CLAUDESKTOP_OPEN=goal[:running|:waiting|:recovered]，摆出三种目标条状态，
    /// 供无头截图核对单行进行中态、等待续办态与恢复态排版。
    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn debug_goal_bar(&mut self, kind: &str, cx: &mut Context<Self>) {
        use claudesktop_core::{GoalProgress, KernelEvent};

        let s = &mut self.sessions[self.active];
        s.transcript.push(ChatItem::User {
            text: "/goal 统一输入框上方的目标进度条并在运行中展示剩余请求与子任务".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();
        let (remaining, waiting_background, recovered, waiting) = match kind {
            "waiting" => (11, true, false, true),
            "recovered" => (9, true, true, true),
            _ => (14, false, false, false),
        };
        s.apply_event(
            KernelEvent::GoalChanged {
                goal: Some(GoalProgress {
                    id: "debug-goal".into(),
                    objective: "统一输入框上方的目标进度条并在运行中展示剩余请求与子任务".into(),
                    remaining,
                    child_tasks: vec!["goal-task-1".into()],
                    waiting_background,
                }),
            },
            None,
        );
        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "goal-task-1".into(),
                title: "核对输入框布局与子任务状态".into(),
                status: "in_progress".into(),
                kind: "think".into(),
                parent: None,
            },
            None,
        );
        s.apply_event(
            KernelEvent::SubagentStarted {
                task: "goal-task-1".into(),
                agent: "explore".into(),
                prompt: "核对输入框布局与子任务状态".into(),
                todo_id: None,
            },
            None,
        );
        if waiting {
            s.apply_event(KernelEvent::TurnEnded { stop_reason: "waiting_for_task".into() }, None);
        }
        if recovered {
            s.goal_recovery = true;
        }
        s.follow_tail();
        cx.notify();
    }

    /// 调试钩子：CLAUDESKTOP_OPEN=live-preview:<thinking|tool-empty|tool-output|tool-other|parallel>，
    /// 摆出底部状态行 + 实时预览槽的几种样子，供无头截图验收。
    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn debug_live_preview(&mut self, kind: &str, cx: &mut Context<Self>) {
        self.settings.view_mode = ViewMode::Normal;
        let s = &mut self.sessions[self.active];
        s.title = "实时预览".into();
        s.transcript.push(ChatItem::User {
            text: "看看这个仓库为什么构建慢".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.transcript.push(ChatItem::Agent("先量一下各阶段的耗时，再看热点。".into()));
        let tool = |kind: &str, name: &str, arg: &str, output: &str| {
            ChatItem::Tool(ToolCard {
                id: None,
                kind: kind.into(),
                name: name.into(),
                arg: arg.into(),
                result: SharedString::default(),
                output: output.into(),
                content: SharedString::default(),
                phase: ToolPhase::Running,
                diffs: Vec::new(),
                expanded: false,
                task: false,
                grant: None,
                images: Vec::new(),
            })
        };
        // 刚跑完的工具：确认底部驻留 1.5 秒时仍显示最终输出
        let mut linger_tool = None;
        match kind {
            // 仅状态行「正在处理」：去掉预设的占位回复，让当前轮停在工作等待态
            "working" => {
                s.transcript.pop();
            }
            // 单条命令、还没有输出：确认 `No output` 和命令首行
            "tool-empty" => {
                s.transcript
                    .push(tool("execute", "Bash", "cargo build -p claudesktop --release", ""));
            }
            "tool-done" => {
                let ix = s.transcript.len();
                let mut card = tool(
                    "execute",
                    "Bash",
                    "cargo build -p claudesktop --release",
                    "   Compiling claudesktop v0.19.0\n    Finished `release` profile in 1.8s",
                );
                if let ChatItem::Tool(c) = &mut card {
                    c.phase = ToolPhase::Done;
                    c.result = "Finished in 1.8s".into();
                }
                s.transcript.push(card);
                linger_tool = Some(ix);
            }
            // 长输出：确认限高 10rem 的滚动窗、常显滚动条和贴底
            "tool-output" => {
                let output: String = (1..=40)
                    .map(|i| format!("   Compiling crate-{i:02} v0.{i}.0 (/d/t3/build/crate-{i:02})"))
                    .chain(std::iter::once("    Finished `release` profile".to_string()))
                    .collect::<Vec<_>>()
                    .join("\n");
                s.transcript.push(tool("execute", "Bash", "cargo build -p claudesktop --release", &output));
            }
            // 非命令类工具（fetch / MCP）：确认「图标 + 名称 + 参数」和下方输出是竖排
            "tool-other" => {
                s.transcript.push(tool(
                    "fetch",
                    "Fetch",
                    "https://docs.rs/gpui/latest/gpui/",
                    "HTTP 200 OK\ncontent-length: 18432\ntitle: gpui - Rust",
                ));
            }
            // 并行三个工具：确认紧凑多行列表
            "parallel" => {
                s.transcript.push(tool("fetch", "Fetch", "https://docs.rs/gpui", ""));
                s.transcript.push(tool("execute", "Bash", "cargo clippy --workspace", ""));
                s.transcript.push(tool("other", "MCP", "核对依赖树里重复的 crate", ""));
            }
            // 默认：流式思考，溢出 4 行后冻结
            _ => s.transcript.push(ChatItem::Thinking {
                text: (0..10)
                    .map(|i| format!("第 {i} 行：先看看各个 crate 的编译时间，再按耗时从高到低排序，找能并行的那几步。"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                streaming: true,
                open: false,
                started: Some(std::time::Instant::now()),
                elapsed_ms: None,
            }),
        }
        s.begin_turn();
        if let Some(ix) = linger_tool {
            s.live_linger = Some(crate::session::layout::LiveLinger {
                snapshot: crate::session::layout::LingerSnapshot::Tool(ix),
                until: std::time::Instant::now() + crate::session::layout::LIVE_PREVIEW_LINGER,
            });
        }
        cx.notify();
    }

    /// 压测钩子：往当前会话灌 `n` 行混合内容（用户消息 / markdown 回复 / 工具行 / 备注）。
    pub(crate) fn debug_stress(&mut self, n: usize, busy: bool, cx: &mut Context<Self>) {
        let s = &mut self.sessions[self.active];
        for i in 0..n {
            s.transcript.push(match i % 4 {
                0 => ChatItem::User {
                    text: format!("第 {i} 条：帮我看看这段代码为什么慢").into(),
                    images: Vec::new(),
                    files: Default::default(),
                },
                1 => ChatItem::Agent(format!(
                    "**第 {i} 条回复。** 先看热点：\n\n- 每帧重建整棵树\n- 列表没有虚拟化\n\n```rust\nfn hot(i: usize) -> usize {{ i * {i} }}\n```\n\n改完再测一次。"
                )),
                2 => ChatItem::Tool(ToolCard {
                    id: None,
                    kind: "read".into(),
                    name: "Read".into(),
                    arg: format!("src/module_{i}.rs").into(),
                    result: "120 行".into(),
                    output: SharedString::default(),
                    content: SharedString::default(),
                    phase: ToolPhase::Done,
                    diffs: Vec::new(),
                    expanded: false,
                    task: false,
                    grant: None,
                    images: Vec::new(),
                }),
                _ => ChatItem::Note(format!("备注 {i}").into()),
            });
        }
        s.title = format!("压测 {n} 行").into();
        // 置忙：状态行和侧栏的转圈常驻（只看重绘频率，不会真的有内核事件来收尾），
        // 末尾再挂一段思考中（扫光）和一个跑着的工具（转圈）
        if busy {
            s.transcript.push(ChatItem::Thinking {
                text: "先看看热点在哪".into(),
                streaming: true,
                open: false,
                started: Some(std::time::Instant::now()),
                elapsed_ms: None,
            });
            s.transcript.push(ChatItem::Tool(ToolCard {
                id: None,
                kind: "execute".into(),
                name: "Bash".into(),
                arg: "cargo test".into(),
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
            s.begin_turn();
        }
        cx.notify();
    }

    /// 压测钩子：逐帧滚动（先往上 150 帧再往下 150 帧，每帧 400px），走完出统计。
    /// 每帧画完（`on_next_frame`）才滚下一段，量到的帧间隔就是真实的一帧有多长。
    pub(crate) fn debug_scroll_frames(
        &mut self,
        step: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const STEPS: usize = 300;
        if step >= STEPS {
            self.stress_report();
            return;
        }
        let dy = if step < STEPS / 2 { -400. } else { 400. };
        self.sessions[self.active].list.scroll_by(px(dy));
        cx.notify();
        let this = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = this.update(cx, |app, cx| app.debug_scroll_frames(step + 1, window, cx));
        });
    }

    /// 压测钩子：把内容区换成要压的页面（`CLAUDESKTOP_STRESS_VIEW`）。`settings:N` 是设置页第 N 个分类，
    /// `home` 是首页概览，`requests` 是首页「请求」页签（灌 `n` 轮假请求，列第一页），
    /// `requests-all` 同上但全部列出来。
    /// 首页要有内核才显示用量面板，没配过的就在内存里先当演示内核（不写盘）。
    pub(crate) fn debug_stress_view(
        &mut self,
        view: &str,
        n: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match view {
            "home" | "requests" | "requests-all" => {
                self.settings.kernel.get_or_insert(KernelChoice::Demo);
                self.overview_tab = 0;
                if view != "home" {
                    self.overview_tab = 2;
                    self.debug_fill_requests(n, view == "requests-all");
                }
            }
            _ => {
                let tab = view.strip_prefix("settings:").and_then(|t| t.parse().ok());
                self.open_settings_at(tab.unwrap_or(0), window, cx);
            }
        }
        cx.notify();
    }

    /// 压测钩子：逐帧往内容区发一格滚轮（先往下 150 帧再往上 150 帧），走完出统计。
    /// 走真实的滚轮路径：事件交给窗口分发，滚动容器自己改偏移、通知内容区重画。
    /// 滚到头不动了也让内容区照样重画一帧，量的始终是「滚一格要画多久」。
    /// 分发事件时不能占着 `ChatApp`（滚轮监听里会再去更新它），所以是关联函数、拿弱引用。
    pub(crate) fn debug_wheel_frames(
        this: WeakEntity<Self>,
        step: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        const STEPS: usize = 300;
        if step >= STEPS {
            let _ = this.update(cx, |app, _| app.stress_report());
            return;
        }
        let size = window.viewport_size();
        // 内容区中间偏右：设置页避开左侧分类导航，首页落在用量面板上
        let position = point(size.width * 0.65, size.height * 0.45);
        let lines = if step < STEPS / 2 { -3. } else { 3. };
        window.dispatch_event(
            PlatformInput::ScrollWheel(ScrollWheelEvent {
                position,
                delta: ScrollDelta::Lines(point(0., lines)),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
            }),
            cx,
        );
        let _ = this.update(cx, |app, cx| app.content_view.update(cx, |_, cx| cx.notify()));
        window
            .on_next_frame(move |window, cx| Self::debug_wheel_frames(this, step + 1, window, cx));
    }

    /// 压测钩子：逐帧往输入框里打一个字（300 帧，每 40 字换一行），走完清空输入框出统计。
    /// 和真打字走同一条路：输入框改内容 + 刷新补全 + 只重画输入区。
    pub(crate) fn debug_type_frames(
        &mut self,
        step: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const STEPS: usize = 300;
        if step >= STEPS {
            self.stress_report();
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
            return;
        }
        let ch = if step % 40 == 39 { "\n" } else { "字" };
        self.input.update(cx, |s, cx| s.insert(ch, window, cx));
        self.update_completion(cx);
        self.refresh_composer(cx);
        let this = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = this.update(cx, |app, cx| app.debug_type_frames(step + 1, window, cx));
        });
    }

    /// 压测钩子：流式输出。先置忙，再逐帧推一个 `AgentMessageChunk`（走真实的
    /// `Session::apply_event` + `cx.notify`）：前 20 帧正文，然后开一个代码块直到 250 帧才收尾，
    /// 让流式补齐半截标记（`reading_markdown`）的路径全程生效。量「每来一个 chunk 画一帧多贵」，
    /// 末尾另报「多少个 chunk 真正并进了正文」（流式合批后远小于 chunk 数）。
    pub(crate) fn debug_stream_frames(
        &mut self,
        step: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const STEPS: usize = 300;
        static FLUSHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if step >= STEPS {
            self.stress_report();
            eprintln!(
                "stream: chunks={STEPS} flushes={}",
                FLUSHES.load(std::sync::atomic::Ordering::Relaxed)
            );
            return;
        }
        if step == 0 {
            FLUSHES.store(0, std::sync::atomic::Ordering::Relaxed);
            self.sessions[self.active].begin_turn();
        }
        let text = match step {
            0 => "先看这段代码：\n\n".to_string(),
            1 => "```rust\n".to_string(),
            250 => "```\n\n改完了。".to_string(),
            _ if step < 250 => format!("fn f{step}() {{ i * {step} }}\n"),
            _ => "收尾。\n\n".to_string(),
        };
        let _ =
            self.sessions[self.active].apply_event(KernelEvent::AgentMessageChunk { text }, None);
        // 和 on_kernel_event 同一条路径：只进合批缓冲的 chunk 不重画。
        // 末尾报「300 个 chunk 实际并进正文几次」——那才是真正画帧的次数
        let flushed = self.sessions[self.active].take_stream_dirty();
        FLUSHES.fetch_add(flushed as usize, std::sync::atomic::Ordering::Relaxed);
        cx.notify();
        let this = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = this.update(cx, |app, cx| app.debug_stream_frames(step + 1, window, cx));
        });
    }

    /// 压测钩子：把记下的帧时刻整理成「帧数、每秒帧数、帧间隔 p50 / p95 / max」，
    /// 写到 CLAUDESKTOP_STRESS_OUT（默认 stderr）。
    pub(crate) fn stress_report(&mut self) {
        crate::session::wheel_trace::flush();
        let log = self.frame_log.take().unwrap_or_default();
        let mut work = std::mem::take(&mut *self.frame_work.borrow_mut());
        work.sort_by(|a, b| a.total_cmp(b));
        let wpct =
            |p: f64| work.get(((work.len() as f64 - 1.) * p) as usize).copied().unwrap_or(0.);
        let mut gaps: Vec<f64> =
            log.windows(2).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.).collect();
        gaps.sort_by(|a, b| a.total_cmp(b));
        let pct = |p: f64| gaps.get(((gaps.len() as f64 - 1.) * p) as usize).copied().unwrap_or(0.);
        let span = match (log.first(), log.last()) {
            (Some(a), Some(b)) => (*b - *a).as_secs_f64(),
            _ => 0.,
        };
        let fps = if span > 0. { (log.len() as f64 - 1.) / span } else { 0. };
        let report = format!(
            "rows={} frames={} fps={fps:.1} p50={:.1}ms p95={:.1}ms max={:.1}ms work p50={:.2}ms p95={:.2}ms max={:.2}ms
",
            self.session().transcript.len(),
            log.len(),
            pct(0.5),
            pct(0.95),
            pct(1.0),
            wpct(0.5),
            wpct(0.95),
            wpct(1.0)
        );
        match std::env::var("CLAUDESKTOP_STRESS_OUT") {
            Ok(path) => {
                let _ = std::fs::write(path, report);
            }
            Err(_) => eprint!("{report}"),
        }
    }

    /// 调试钩子：把当前会话的首条提示词放到 `kind` 上重跑。
    pub(crate) fn rerun_first_prompt(&mut self, kind: KernelChoice, cx: &mut Context<Self>) {
        let first = self.sessions[self.active]
            .transcript
            .iter()
            .position(|i| matches!(i, ChatItem::User { .. }));
        if let Some(item) = first {
            self.rerun_on(item, kind, cx);
        }
    }

    /// 向内核要还没要过的会话（`session/new`），以及要续接的历史会话。连接未就绪的内核先跳过。
    pub(crate) fn request_pending_sessions(&mut self) {
        for idx in 0..self.sessions.len() {
            let Some(slot) = self.slot(&self.sessions[idx].kernel_key) else {
                continue;
            };
            let Some(kernel) = slot.kernel.clone().filter(|_| slot.ready) else {
                continue;
            };
            let s = &mut self.sessions[idx];
            if s.requested {
                continue;
            }
            if s.resuming {
                self.send_resume(idx, &kernel);
            } else if !s.restored && s.acp_id.is_none() {
                s.requested = true;
                s.bind_model_profile(&self.settings);
                let spec = SessionSpec { cwd: Some(s.cwd.clone()), kind: s.kind };
                if let Err(err) = kernel.new_session(s.token, spec) {
                    s.requested = false;
                    s.note(format!("创建会话失败：{err}"));
                }
            }
        }
    }

    /// 历史会话续接内核会话，就绪后再发待发的消息。同一个 ACP agent 才尝试；
    /// 自研内核用本地日志重建上下文，换了端点 / 模型也能续接。
    fn send_resume(&mut self, idx: usize, kernel: &Arc<dyn Kernel>) {
        let agent_cmd = self
            .slot(&self.sessions[idx].kernel_key)
            .map(|s| s.agent_cmd.clone())
            .unwrap_or_default();
        let s = &mut self.sessions[idx];
        s.requested = true;
        s.bind_model_profile(&self.settings);
        let builtin = s.kernel == KernelChoice::Builtin;
        let resumable = s.meta.as_ref().filter(|m| {
            if builtin {
                m.agent.starts_with("builtin:")
            } else {
                crate::settings::same_acp_agent(&m.agent, &agent_cmd)
                    && m.kernel_session_id.is_some()
            }
        });
        let cwd = Some(s.cwd.clone());
        let kind = s.kind;
        let sent = match resumable {
            Some(meta) => {
                let history = match &self.store {
                    Some(store) if builtin => store.load(&meta.id).unwrap_or_default(),
                    _ => Vec::new(),
                };
                let previous = meta.kernel_session_id.clone().unwrap_or_default();
                kernel.resume_session(s.token, &previous, SessionSpec { cwd, kind }, &history)
            }
            None => kernel.new_session(s.token, SessionSpec { cwd, kind }),
        };
        if let Err(err) = sent {
            s.requested = false;
            s.resuming = false;
            s.restored = true;
            s.autoprompt = None;
            s.pending_subagent = None;
            s.pending_goal_resume = false;
            s.note(format!("续接会话失败：{err}"));
        }
    }

    /// 调试钩子：CLAUDESKTOP_AUTODEMO=1 时自动发一条提示词
    /// （有内核则等会话就绪后经内核发送，否则播放演示脚本）。
    pub(crate) fn autodemo_hook(&mut self, cx: &mut Context<Self>) {
        if std::env::var("CLAUDESKTOP_AUTODEMO").ok().as_deref() != Some("1") {
            return;
        }
        // CLAUDESKTOP_AUTOPROMPT 指定提示词；未指定时只在不连真实 agent
        // （ACP_AGENT 未设置）时发默认演示词，避免对真实 agent 误发写文件任务。
        let text = match std::env::var("CLAUDESKTOP_AUTOPROMPT") {
            Ok(text) if !text.trim().is_empty() => text,
            _ if std::env::var_os("ACP_AGENT").is_none() => {
                "帮我配置一个有图形界面的动态壁纸软件".to_string()
            }
            _ => return,
        };
        // CLAUDESKTOP_AUTODEMO_SESSION 指定历史会话（从 1 起）；默认发到空白新会话。
        let target = std::env::var("CLAUDESKTOP_AUTODEMO_SESSION")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| self.sessions.iter().enumerate().filter(|(_, s)| s.meta.is_some()).nth(i))
            .map(|(idx, _)| idx);
        if let Some(idx) = target {
            self.activate_session(idx, cx);
        } else if self.session().meta.is_some() {
            self.open_in_space(self.space(), cx);
        }
        // 新会话和历史会话都走 submit_to：它负责懒启动内核，历史会话先续接再发
        self.submit_to(self.active, UserPrompt::text(text), cx);
        cx.notify();
    }

    /// 发出输入框里的内容；这一轮还在跑时先排队（输入框上方的队列），这一轮正常结束后自动发出。
    pub(crate) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sessions[self.active].pending_freeform().is_some() {
            self.submit_freeform_question(window, cx);
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() && self.pending.is_empty() && self.pending_files.is_empty() {
            return;
        }
        // 还有图在后台转正 / 缩小：等处理完再发（缩略图上半透明占位，发送键也置灰）
        if self.pending.iter().any(|p| p.preparing) {
            self.toast(Notification::warning("图片还在处理，稍等一下再发"), cx);
            return;
        }
        // 这个模型明确看不了图：不发，图留在输入框里（换模型后再发）
        if let Some(why) = self.pending_images_unviewable() {
            self.toast(Notification::warning(why), cx);
            return;
        }
        let active = self.active;
        // 还没接模型：默认内核起不来，发出去也只会石沉大海。留着输入框里的字，先指去配置
        if self.settings.needs_setup() && self.sessions[active].kernel != KernelChoice::Demo {
            self.toast(
                Notification::warning("还没接上模型，先在上面选一种接法；刚写的内容还在输入框里"),
                cx,
            );
            return;
        }
        let queued =
            QueuedPrompt { text, images: self.pending.clone(), files: self.pending_files.clone() };
        // 发出去了：光标后面那句灰字、以及轮结束时猜的下一句都作废
        self.suggestion.clear();
        self.next_suggestion.clear();
        if !self.sessions[active].history_loaded {
            self.ensure_history_loaded(active, cx);
            self.input.update(cx, |state, cx| state.set_value("", window, cx));
            self.pending.clear();
            self.pending_files.clear();
            self.history.push(&queued.text);
            self.sessions[active].steering = None;
            self.sessions[active].queued.push(queued);
            self.persist_queued(active, cx);
            cx.notify();
            return;
        }
        if self.sessions[active].busy
            || self.sessions[active].stopping
            || self.sessions[active].kernel_rewinding
        {
            self.input.update(cx, |state, cx| state.set_value("", window, cx));
            self.pending.clear();
            self.pending_files.clear();
            self.history.push(&queued.text);
            self.sessions[active].steering = None;
            self.sessions[active].queued.push(queued);
            self.persist_queued(active, cx);
            cx.notify();
            return;
        }
        // worktree 还在后台建：先排队，建好了自动发出（见 `adopt_worktree`）
        if self.sessions[active].worktree_busy.is_some() {
            self.input.update(cx, |state, cx| state.set_value("", window, cx));
            self.pending.clear();
            self.pending_files.clear();
            self.history.push(&queued.text);
            self.sessions[active].steering = None;
            self.sessions[active].queued.push(queued);
            self.persist_queued(active, cx);
            cx.notify();
            return;
        }
        // 发不出去（内核不可用、会话还没就绪）就别清空，免得写好的内容丢了
        let sent_text = queued.text.clone();
        if self.submit_to(active, queued.into_prompt(), cx) {
            self.input.update(cx, |state, cx| state.set_value("", window, cx));
            self.pending.clear();
            self.pending_files.clear();
            // 真发出去了才进输入历史（排队的两处上面已经记过）；发失败的不记，
            // 免得 ↑ 翻出来一条从没发出去的消息
            self.history.push(&sent_text);
            self.refresh_composer(cx);
        }
    }

    /// 第 `idx` 个会话这一轮结束（正常结束，或用户停下后内核确认了）：发出排队的第一条，
    /// 其余等它这一轮结束再发。会话还没就绪时留着（`Started` 到来时再发，见 `apply` 里的事件处理）。
    fn dispatch_queued(&mut self, idx: usize, cx: &mut Context<Self>) {
        let s = &mut self.sessions[idx];
        if s.busy
            || s.stopping
            || s.kernel_rewinding
            || !s.history_loaded
            || s.queued.is_empty()
            || !s.ready
        {
            return;
        }
        let queued = s.queued.remove(0);
        self.persist_queued(idx, cx);
        self.submit_to(idx, queued.into_prompt(), cx);
    }

    /// 先处理用户消息。进程可能早在发起轮收尾前就退出，快照和轮末都来这里试一次。
    fn dispatch_background(&mut self, idx: usize, cx: &mut Context<Self>) {
        let s = &self.sessions[idx];
        let Some(id) = &s.acp_id else { return };
        if s.busy
            || s.stopping
            || s.kernel_rewinding
            || !s.ready
            || !s.queued.is_empty()
            || s.compact_queued
        {
            return;
        }
        let Some(kernel) = self.session_kernel(idx) else { return };
        let shell_ready = self
            .slot(&s.kernel.key())
            .is_some_and(|slot| slot.tasks.iter().any(|t| t.ready_to_resume && &t.session == id));
        if !shell_ready && !kernel.subagent_resume_ready(id) {
            return;
        }
        if !s.history_loaded {
            self.ensure_history_loaded(idx, cx);
            return;
        }
        match kernel.resume_background(id) {
            Ok(true) => self.sessions[idx].begin_turn(),
            Ok(false) => {}
            Err(error) => self.sessions[idx].note(format!("后台续办启动失败：{error}")),
        }
    }

    /// 恢复指定会话上中断的目标；返回明确错误供界面提示或控制接口回写。
    pub(crate) fn resume_goal_at(
        &mut self,
        idx: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), (u16, String)> {
        if self.refuse_managed(idx, cx) {
            return Err((409, "托管子会话不能从外部恢复目标".into()));
        }
        let s = &self.sessions[idx];
        if s.kernel != KernelChoice::Builtin {
            return Err((400, "只有自研内核会话支持目标".into()));
        }
        let Some(goal) = s.goal.as_ref() else {
            return Err((409, "该会话没有可恢复的目标".into()));
        };
        if !s.goal_recovery {
            return Err((409, "该目标并未处于待恢复状态".into()));
        }
        if s.busy || s.stopping || s.kernel_rewinding {
            return Err((409, "会话正在运行或回退中，暂不能恢复目标".into()));
        }
        if goal.remaining < 3 {
            return Err((409, "目标的剩余请求预算不足，请重新发送目标".into()));
        }
        let kind = s.kernel.clone();
        self.ensure_kernel(&kind);
        if self.slot(&kind.key()).is_some_and(|slot| slot.fatal.is_some()) {
            self.restart_kernel(&kind, cx);
        }
        let Some(kernel) = self.session_kernel(idx) else {
            return Err((503, "目标内核未就绪，请检查内核设置".into()));
        };
        let s = &mut self.sessions[idx];
        let Some(id) = s.acp_id.as_deref().filter(|_| s.ready) else {
            s.pending_goal_resume = true;
            if s.restored {
                s.restored = false;
                s.resuming = true;
            }
            self.request_pending_sessions();
            cx.notify();
            return Ok(());
        };
        match kernel.resume_goal(id) {
            Ok(()) => {
                s.begin_turn();
                s.follow_tail();
                cx.notify();
                Ok(())
            }
            Err(error) => Err((409, error.to_string())),
        }
    }

    /// 恢复目标前先接回历史会话。用户点击一次即可，内核就绪后沿用原预算继续。
    fn resume_goal(&mut self, token: u64, cx: &mut Context<Self>) {
        let Some(idx) = self.session_index_by_token(token) else { return };
        let s = &self.sessions[idx];
        if !s.goal_recovery || s.goal.is_none() || s.busy || s.stopping || s.kernel_rewinding {
            return;
        }
        if let Err((_, message)) = self.resume_goal_at(idx, cx) {
            self.toast(Notification::warning(message), cx);
        }
    }

    /// 把排队消息同步进会话元信息：应用退出 / 崩溃后重开，队列还在（见 `SessionMeta::queued`）。
    /// 落盘失败只提示一次，不影响这一轮。
    pub(crate) fn persist_queued(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else { return };
        let Some(session) = self.sessions.get(idx) else { return };
        if session.meta.is_none() {
            return;
        }
        let queued: Vec<_> = session.queued.iter().map(|q| q.meta()).collect();
        let Some(meta) = self.sessions[idx].meta.as_mut() else { return };
        if meta.queued == queued {
            return;
        }
        meta.queued = queued;
        if let Err(err) = store.save_meta(meta) {
            self.toast(Notification::error(format!("排队消息未能保存：{err}")), cx);
        }
    }

    /// 运行中插话（Ctrl+Shift+Enter，或排队条上的「插话」）：自研内核在下一步开头
    /// 把它追加成新的用户消息（见 `Kernel::steer`）。没在跑就照常发送。
    pub(crate) fn steer_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active;
        if self.refuse_managed(active, cx) {
            return;
        }
        if !self.sessions[active].busy || self.sessions[active].kernel_rewinding {
            self.send(window, cx);
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() && self.pending.is_empty() && self.pending_files.is_empty() {
            return;
        }
        if self.pending.iter().any(|p| p.preparing) {
            self.toast(Notification::warning("图片还在处理，稍等一下再插话"), cx);
            return;
        }
        // 插话在界面 / 日志里只落一行纯文字（`SteerInjected` 不带附件），带图或带文件
        // 会看着像发出去了、其实右侧气泡和续接后的历史里都没有——先拦住，等这一轮结束再发
        if !self.pending.is_empty() || !self.pending_files.is_empty() {
            self.toast(Notification::warning("插话只支持纯文字，图片和附件等这一轮结束再发"), cx);
            return;
        }
        let queued =
            QueuedPrompt { text, images: self.pending.clone(), files: self.pending_files.clone() };
        if self.steer_to(active, queued.into_prompt(), cx) {
            self.input.update(cx, |state, cx| state.set_value("", window, cx));
            self.pending.clear();
            self.pending_files.clear();
            self.sessions[active].steering = None;
            self.refresh_composer(cx);
        }
    }

    /// 排队条上的「插话」：把这一条从队列里拿出来，直接追加给正在跑的这一轮。
    pub(crate) fn steer_queued(&mut self, i: usize, cx: &mut Context<Self>) {
        let active = self.active;
        if !self.sessions[active].busy || i >= self.sessions[active].queued.len() {
            return;
        }
        // 插话只落纯文字（见 `steer_send`）：带附件的原样留在队列里，别先取出再放回
        let item = &self.sessions[active].queued[i];
        if !item.images.is_empty() || !item.files.is_empty() {
            self.toast(Notification::warning("插话只支持纯文字，图片和附件等这一轮结束再发"), cx);
            return;
        }
        let prompt = self.sessions[active].queued.remove(i).into_prompt();
        if !self.steer_to(active, prompt.clone(), cx)
            && let Ok(back) = QueuedPrompt::from_prompt(prompt)
        {
            // 插不进去（内核不支持 / 这一轮刚好收尾）：放回原位，别丢
            self.sessions[active].queued.insert(i, back);
        }
        self.persist_queued(active, cx);
        cx.notify();
    }

    /// 把一条消息交给内核的插话通道；失败时提示并返回 false。
    fn steer_to(&mut self, idx: usize, prompt: UserPrompt, cx: &mut Context<Self>) -> bool {
        if self.sessions[idx].kernel == KernelChoice::Builtin
            && crate::complete::goal_objective(&prompt.text).is_some()
        {
            self.toast(Notification::warning("请用发送键提交 /goal"), cx);
            return false;
        }
        let Some(kernel) = self.session_kernel(idx) else {
            self.toast(Notification::warning("内核还没连上，插不了话"), cx);
            return false;
        };
        let Some(id) = self.sessions[idx].acp_id.clone() else {
            self.toast(Notification::warning("会话还没就绪，插不了话"), cx);
            return false;
        };
        let shown = prompt.text.clone();
        match kernel.steer(&id, prompt) {
            Ok(()) => {
                let s = &mut self.sessions[idx];
                s.note_pending_steer(shown);
                s.follow_tail();
                cx.notify();
                true
            }
            Err(err) => {
                self.toast(Notification::warning(format!("没能插话：{err}")), cx);
                false
            }
        }
    }

    /// 把当前会话排队的消息退回输入框：`only` 给了只退这一条，否则全部（按 Esc 停下时）。
    /// 文字按排队顺序接在一起，输入框里已经写的放在最后；附件放回待发送。
    pub(crate) fn unqueue(
        &mut self,
        only: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        let queue = &mut self.sessions[active].queued;
        let items = match only {
            Some(i) if i < queue.len() => vec![queue.remove(i)],
            Some(_) => return,
            None => std::mem::take(queue),
        };
        if items.is_empty() {
            return;
        }
        let mut parts = Vec::new();
        for item in items {
            if !item.text.trim().is_empty() {
                parts.push(item.text);
            }
            self.pending.extend(item.images);
            for file in item.files {
                if !self.pending_files.iter().any(|f| f.path == file.path) {
                    self.pending_files.push(file);
                }
            }
        }
        let draft = self.input.read(cx).value().to_string();
        if !draft.trim().is_empty() {
            parts.push(draft);
        }
        self.fill_prompt(
            &parts.join(
                "

",
            ),
            window,
            cx,
        );
        self.persist_queued(active, cx);
        cx.notify();
    }

    /// 队列里的「现在发送」：上一轮没有正常结束（停了 / 出错）时队列不会自己走，由用户决定。
    pub(crate) fn send_queued(&mut self, i: usize, cx: &mut Context<Self>) {
        let active = self.active;
        let s = &mut self.sessions[active];
        if s.busy || s.kernel_rewinding || i >= s.queued.len() {
            return;
        }
        let queued = s.queued.remove(i);
        self.persist_queued(active, cx);
        self.submit_to(active, queued.into_prompt(), cx);
    }

    /// 队列里的「不发了」。
    pub(crate) fn remove_queued(&mut self, i: usize, cx: &mut Context<Self>) {
        let active = self.active;
        if i < self.sessions[active].queued.len() {
            self.sessions[active].queued.remove(i);
            self.persist_queued(active, cx);
            cx.notify();
        }
    }

    // ---------- 图片附件 ----------

    /// 待发送图片张数上限（多了模型端也吃不下，界面先挡住）。
    const MAX_PENDING_IMAGES: usize = 8;

    /// 加入待发送图片（超出上限截断并提示）。
    pub(crate) fn add_pending_images(&mut self, images: Vec<PendingImage>, cx: &mut Context<Self>) {
        let room = Self::MAX_PENDING_IMAGES.saturating_sub(self.pending.len());
        if images.is_empty() {
            return;
        }
        if images.len() > room {
            self.toast(
                Notification::warning(format!(
                    "一轮最多附 {} 张图片，多出的没有加上",
                    Self::MAX_PENDING_IMAGES
                )),
                cx,
            );
        }
        self.pending.extend(images.into_iter().take(room));
        self.refresh_composer(cx);
        // 新来的图片在后台转正 / 缩小（粘贴、拖放、选文件都走这里）
        self.prepare_pending_images(cx);
    }

    /// 把刚收下的图片放到后台去转正 / 缩小 / 重编码（一张 1200 万像素的照片要一两百毫秒）。
    ///
    /// 处理期间缩略图先按原图半透明显示（不放转圈：输入区画在 `ChatApp` 里，循环动画会
    /// 带着内容区一起重画，见 AGENTS.md「动效」）；还有图没处理完时发送键置灰。
    pub(crate) fn prepare_pending_images(&mut self, cx: &mut Context<Self>) {
        if !self.pending.iter().any(|p| p.preparing) {
            return;
        }
        // 只处理还没处理过的那些，按编号找回（后台跑的时候列表可能被删过、挪过）
        let jobs: Vec<(u64, SharedString, Vec<u8>)> = self
            .pending
            .iter()
            .filter(|p| p.preparing)
            .filter_map(|p| {
                use base64::Engine as _;
                let raw =
                    base64::engine::general_purpose::STANDARD.decode(p.data.as_bytes()).ok()?;
                Some((p.id, p.name.clone(), raw))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let quality = claudesktop_core::image_prep::Quality::Standard;
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    jobs.into_iter()
                        .map(|(id, name, raw)| {
                            let out = claudesktop_core::image_prep::prepare(&name, &raw, quality);
                            (id, name, out)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |app, cx| {
                let mut failed: Vec<String> = Vec::new();
                for (id, name, out) in results {
                    // 处理期间被删了（或另一批已经处理好了）：跳过
                    let Some(slot) = app.pending.iter_mut().find(|p| p.id == id && p.preparing)
                    else {
                        continue;
                    };
                    match out {
                        Ok(prepared) => *slot = PendingImage::from_prepared(id, name, &prepared),
                        Err(err) => {
                            failed.push(err.message());
                            slot.preparing = false;
                        }
                    }
                }
                for why in failed {
                    app.toast(Notification::warning(why), cx);
                }
                // 处理失败的也留着（用户可以自己删），只是不再挂着「处理中」
                app.refresh_composer(cx);
            })
            .ok();
        })
        .detach();
    }

    /// 撤掉第 `i` 张待发送图片。
    pub(crate) fn remove_pending_image(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.pending.len() {
            self.pending.remove(i);
            self.refresh_composer(cx);
        }
    }

    // ---------- 文本附件（只有聊天会话用：内容内联进消息） ----------

    /// 在当前会话的模型上，这些待发送图片有没有「看不了」的问题；返回提示里要说的那句话。
    ///
    /// 两种来源：能力表知道这个模型只吃文字（`vision_support == Some(false)`），或者用户
    /// 之前被端点回过 400、已经记进 `no_vision_models`（见设置）。
    pub(crate) fn pending_images_unviewable(&self) -> Option<String> {
        if self.pending.is_empty() || self.sessions[self.active].kernel != KernelChoice::Builtin {
            return None;
        }
        let (protocol, model) = self.session_executor(self.session()).map_or_else(
            || {
                (
                    self.model_profile(self.session()).protocol,
                    self.sessions[self.active].model_label.as_ref(),
                )
            },
            |(profile, model)| (profile.protocol, model),
        );
        let known_bad =
            self.settings.no_vision_models.iter().any(|m| m.eq_ignore_ascii_case(model));
        let support = claudesktop_core::image_prep::vision_support(
            &serde_json::to_string(&protocol).unwrap_or_default(),
            model,
        );
        (known_bad || support == Some(false))
            .then(|| format!("当前模型 {model} 看不了图片，换一个能看图的模型再发"))
    }

    pub(crate) fn add_pending_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        use claudesktop_core::attach;
        let mut images = Vec::new();
        let mut refused: Vec<String> = Vec::new();
        for path in paths {
            // 图片还是图片附件（发送前按图片那样处理，见设计说明第七章）
            if let Some(image) = PendingImage::from_path(path) {
                images.push(image);
                continue;
            }
            // 已经带上了就不再读一遍
            if self.pending_files.iter().any(|f| &f.path == path) {
                continue;
            }
            match attach::read_text(path) {
                Ok(file) => {
                    if attach::fits_total(&self.pending_files, &file) {
                        self.pending_files.push(file);
                    } else {
                        let bytes = file.bytes();
                        refused.push(
                            attach::AttachError::TotalTooLarge { name: file.name, bytes }.message(),
                        );
                    }
                }
                // 读不了 / 不是文本：一句说明，不打断其余文件
                Err(err) => refused.push(err.message()),
            }
        }
        self.add_pending_images(images, cx);
        for why in refused {
            self.toast(Notification::warning(why), cx);
        }
        self.refresh_composer(cx);
    }

    /// 撤掉第 `i` 个待发送文本附件。
    pub(crate) fn remove_pending_file(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.pending_files.len() {
            self.pending_files.remove(i);
            self.refresh_composer(cx);
        }
    }

    /// 把附件图片写进会话的资产目录，返回各自的绝对路径（仅文本消息返回空）。
    /// 演示回放没有会话存储，跳过（消息仍发送，只是不带图）。
    fn store_images(&mut self, idx: usize, images: &[PromptImage]) -> Vec<String> {
        use base64::Engine as _;
        if images.is_empty() || self.session_kernel(idx).is_none() {
            return Vec::new();
        }
        self.ensure_log(idx);
        let Some(store) = &self.store else {
            return Vec::new();
        };
        let Some(meta) = self.sessions[idx].meta.clone() else {
            return Vec::new();
        };
        images
            .iter()
            .filter_map(|image| {
                let bytes =
                    base64::engine::general_purpose::STANDARD.decode(image.data.as_bytes()).ok()?;
                let ext = ext_of(&image.media_type);
                store
                    .save_image(&meta.id, ext, &bytes)
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .collect()
    }

    /// 向第 `idx` 个会话发一轮用户消息：有内核走内核，演示回放会话播放演示脚本。
    /// 把一条消息发给第 `idx` 个会话。没发出去（会话忙、内核不可用、还没就绪）时返回 false，
    /// 原因已经告诉用户了。
    pub(crate) fn submit_to(
        &mut self,
        idx: usize,
        mut prompt: UserPrompt,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.refuse_managed(idx, cx) {
            return false;
        }
        let kind = self.sessions[idx].kernel.clone();
        let goal = if kind == KernelChoice::Builtin {
            crate::complete::goal_objective(&prompt.text).map(str::to_owned)
        } else {
            None
        };
        if goal.as_deref() == Some("") {
            self.toast(Notification::warning("请在 /goal 后输入目标"), cx);
            return false;
        }
        if let Some(slot) = self.slot_mut(&kind.key()) {
            slot.last_used = Some(Instant::now());
        }
        if self.sessions[idx].busy || self.sessions[idx].kernel_rewinding {
            return false;
        }
        let blocks_failed = (self.sessions[idx].has_external_blocks()
            || self.sessions[idx].blocks_error.is_some())
            && self.sessions[idx].restore_all_blocks().is_err();
        if !self.sessions[idx].history_loaded || blocks_failed {
            let queued = match QueuedPrompt::from_prompt(prompt) {
                Ok(queued) => queued,
                Err(error) => {
                    self.toast(Notification::warning(error), cx);
                    return false;
                }
            };
            self.sessions[idx].queued.push(queued);
            self.persist_queued(idx, cx);
            self.ensure_history_loaded(idx, cx);
            cx.notify();
            return true;
        }
        if !kind.is_demo() {
            // 历史会话的内核可能还没启动
            self.ensure_kernel(&kind);
            if self.kernel_of(&kind).is_none() {
                let status = self.slot(&kind.key()).map(|s| s.status.clone()).unwrap_or_default();
                let reason =
                    format!("{}不可用：{status}（可在设置里修改）", kind.label(&self.settings.acp));
                self.refuse_send(idx, reason, cx);
                return false;
            }
        }
        let kernel = self.session_kernel(idx);
        let kernel_fatal = self.slot(&kind.key()).is_some_and(|slot| slot.fatal.is_some());
        let mut start_demo_token = None;
        {
            let s = &mut self.sessions[idx];
            if kernel.is_some() && s.restored {
                // 历史会话：先续接内核会话（连接就绪后发出），就绪后再发这条消息
                s.restored = false;
                s.resuming = true;
                s.autoprompt = Some(prompt);
                self.request_pending_sessions();
                cx.notify();
                return true;
            }
            if kernel.is_some() && !s.ready {
                if !kernel_fatal {
                    // 首次发送才启动的 agent：保留这条消息，Started 后自动发出。
                    s.autoprompt = Some(prompt);
                    self.request_pending_sessions();
                    cx.notify();
                    return true;
                }
                // 内核已经报错退出了：用户可能已修好命令，重新启动一次。
                self.restart_kernel(&kind, cx);
                self.refuse_send(
                    idx,
                    format!("正在重新启动「{}」，稍等一下再发送", kind.label(&self.settings.acp)),
                    cx,
                );
                return false;
            }
            s.steering = None;
            // 聊天会话的文本附件：内容拼在发给内核的全文里；气泡和日志里只写文件名
            let attachments = std::mem::take(&mut prompt.attachments);
            let has_attachments = !attachments.is_empty();
            let shown = claudesktop_core::attach::display_text(&prompt.text, &attachments);
            let full = claudesktop_core::attach::compose(
                goal.as_deref().unwrap_or(&prompt.text),
                &attachments,
            );
            if !s.has_user_message() && !s.renamed {
                // 只有附件时用第一个文件名当标题
                let basis = if prompt.text.trim().is_empty() {
                    attachments.first().map(|a| a.name.as_str()).unwrap_or("").to_string()
                } else {
                    prompt.text.clone()
                };
                s.title = crate::model::title_from_prompt(&basis).into();
            }
            // 图片附件先落盘（需要会话元信息），路径进记录与气泡
            let stored = self.store_images(idx, &prompt.images);
            if !prompt.images.is_empty() && stored.is_empty() && kind.is_demo() {
                self.sessions[idx].note("演示回放不保存图片附件，本轮只发送文字");
            }
            let image_paths = stored.iter().map(PathBuf::from).collect::<Vec<_>>();
            self.sessions[idx].transcript.push(ChatItem::User {
                text: SharedString::from(shown.clone()),
                images: image_paths,
                files: std::sync::Arc::new(attachments.clone()),
            });
            // 插件的斜杠命令：对话里显示原样的「/命令 参数」，发给内核的是展开后的模板
            let enabled = self.enabled_plugins();
            let expanded = if goal.is_none() {
                claudesktop_core::plugin::find_command(&enabled, &prompt.text).map(
                    |(_, command, args)| {
                        claudesktop_core::plugin::expand_command(&command.body, &args)
                    },
                )
            } else {
                None
            };
            // 聊天附件的内容跟在（展开后的）文字后面一起发出去
            let mut sent = match &expanded {
                Some(text) => text.clone(),
                None => full,
            };
            // 上一轮在审查页里撤回过块 / 这批消息带了行内批注：发给内核的文字前面附上说明，
            // 气泡里照常只显示用户写的（或那句「（N 条行内批注）」摘要）
            let mut notes = Vec::new();
            if let Some(note) = self.take_review_note(idx) {
                notes.push(note);
            }
            if let Some(note) = self.take_comment_note(idx) {
                notes.push(note);
            }
            let reviewed = !notes.is_empty();
            if reviewed {
                sent = format!("{}\n\n{sent}", notes.join("\n\n"));
            }
            // 和用户写的一样就不必另存一份（`sent` 只在不一样时进日志）
            let sent = (goal.is_some() || reviewed || expanded.is_some() || has_attachments)
                .then_some(sent);
            if kernel.is_some()
                && self.persist(
                    idx,
                    Record::User { text: shown.clone(), images: stored, sent: sent.clone() },
                )
            {
                self.touch_meta(idx);
            }
            let prompt = match sent {
                // 附件内容已经在 `sent` 里了，内核不必再拼一遍
                Some(text) => UserPrompt { text, images: prompt.images, attachments: Vec::new() },
                None => prompt,
            };
            let s = &mut self.sessions[idx];
            s.begin_turn();
            s.follow_tail();
            match (&kernel, s.acp_id.clone()) {
                (Some(kernel), Some(id)) => {
                    // ACP agent 经用量网关时，网关据此把这个会话接下来的请求归到这一轮
                    if matches!(s.kernel, KernelChoice::Acp(_)) {
                        let turn =
                            s.transcript.iter().filter(|i| matches!(i, ChatItem::User { .. }));
                        claudesktop_builtin::gateway::note_turn(&id, turn.count() as u64);
                    }
                    // 附件内容已经在 `sent` 里：内核只看文字，不必再拼一遍
                    let result = match goal {
                        Some(objective) => kernel.send_goal(&id, prompt, objective),
                        None => kernel.send_prompt(&id, prompt),
                    };
                    if let Err(err) = result {
                        s.busy = false;
                        s.fail(format!("发送失败：{err}"));
                    }
                }
                (Some(_), None) => {
                    s.busy = false;
                    s.note("会话尚未就绪，请稍候再发送");
                }
                (None, _) => {
                    s.cancel_token += 1;
                    start_demo_token = Some(s.cancel_token);
                }
            }
        }
        if let Some(token) = start_demo_token {
            self.start_demo(idx, token, cx);
        }
        cx.notify();
        true
    }

    /// 消息没发出去：在对话流里说明原因。还没发过消息的会话显示的是首页、看不到对话流，
    /// 改用应用内提示，不然这句话写进去了也没人看见。
    fn refuse_send(&mut self, idx: usize, reason: String, cx: &mut Context<Self>) {
        if self.sessions[idx].has_user_message() {
            self.sessions[idx].note(reason);
        } else {
            self.toast(Notification::warning(reason), cx);
        }
        cx.notify();
    }

    /// 应答当前会话里的某条权限请求。
    pub(crate) fn resolve_permission(
        &mut self,
        item_idx: usize,
        choice: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        self.resolve_permission_in(self.active, item_idx, choice, cx);
    }

    /// 按会话下标应答权限请求（控制接口操作非激活会话时走这里，不动输入框 / 焦点）。
    pub(crate) fn resolve_permission_in(
        &mut self,
        idx: usize,
        item_idx: usize,
        choice: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let kernel = self.session_kernel(idx);
        self.sessions[idx].resolve_permission(item_idx, choice, kernel.as_ref());
        // 接着跑的这一轮跟着到底，和发消息一致
        self.sessions[idx].follow_tail();
        if let Some(ChatItem::Permission { id, resolved: Some(label), tool, .. }) =
            self.sessions[idx].transcript.get(item_idx)
        {
            let record = Record::PermissionResolved { id: *id, label: label.to_string() };
            if tool.as_deref().is_some_and(|id| id.contains('/')) {
                let token = self.sessions[idx].token;
                self.hub.update(cx, |_, cx| cx.emit(hub::HubEvent::SubagentChanged(token)));
            }
            self.persist(idx, record);
        }
        cx.notify();
    }

    /// 点选提问面板上的一个选项。单选且都答完了就直接交给模型；多选和 ACP 表单
    /// 一律等底栏的「提交」，免得点了第一项就把面板收走。
    pub(crate) fn pick_question(
        &mut self,
        item_idx: usize,
        q: usize,
        option: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        self.sessions[active].pick_question(item_idx, q, option);
        self.sync_question_input(item_idx, window, cx);
        if self.question_auto_submits(item_idx, q)
            && self.sessions[active].question_answers(item_idx).is_some()
        {
            self.submit_question(item_idx, cx);
            return;
        }
        cx.notify();
    }

    /// 这一题点完是不是就该把整张卡片交出去（判定见 `ChatItem::question_auto_submits`）。
    fn question_auto_submits(&self, item_idx: usize, q: usize) -> bool {
        self.session().transcript.get(item_idx).is_some_and(|item| item.question_auto_submits(q))
    }

    /// 点「自己说」那一行：选中它并把光标放进行内输入框；已经选中的再点一次只是落光标
    /// （多选要取消勾选就点左边那个图标）。
    pub(crate) fn focus_custom_question(
        &mut self,
        item_idx: usize,
        q: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        let selected = match self.sessions[active].transcript.get(item_idx) {
            Some(ChatItem::Question { custom_selected, .. }) => {
                custom_selected.get(q).copied().unwrap_or(false)
            }
            _ => return,
        };
        if !selected {
            self.sessions[active].toggle_custom_question(item_idx, q);
        }
        self.sync_question_input(item_idx, window, cx);
        self.question_input.update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    /// 点「自己说」左边的图标：勾上 / 取消都行（单选取消后就回到没选）。
    pub(crate) fn toggle_custom_question(
        &mut self,
        item_idx: usize,
        q: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        self.sessions[active].toggle_custom_question(item_idx, q);
        let selected = match self.sessions[active].transcript.get(item_idx) {
            Some(ChatItem::Question { custom_selected, .. }) => {
                custom_selected.get(q).copied().unwrap_or(false)
            }
            _ => false,
        };
        self.sync_question_input(item_idx, window, cx);
        if selected {
            self.question_input.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// 点顶部的题签切题：只换显示的那一题，已选内容一个都不清。
    pub(crate) fn select_question(
        &mut self,
        item_idx: usize,
        q: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sessions[self.active].set_question_cursor(item_idx, q);
        self.sync_question_input(item_idx, window, cx);
        cx.notify();
    }

    /// 底栏「下一题」：先把这题的确认记上（ACP 多选点过选项后还得确认一次），
    /// 再跳到下一道还空着的题。
    pub(crate) fn next_question(
        &mut self,
        item_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(q) = self.session().question_cursor(item_idx) else {
            return;
        };
        self.sessions[self.active].confirm_question(item_idx);
        let next = self.sessions[self.active].transcript[item_idx].next_open_question(q);
        self.select_question(item_idx, next, window, cx);
    }

    /// 把当前题「自己说」的文本回填进行内输入框（切题、点中那一行时）。
    fn sync_question_input(
        &mut self,
        item_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (token, custom, cursor) = {
            let s = self.session();
            let Some(custom) = s.custom_answer(item_idx) else {
                return;
            };
            (s.token, custom, s.question_cursor(item_idx))
        };
        let Some(cursor) = cursor else {
            return;
        };
        let id = match self.session().transcript.get(item_idx) {
            Some(ChatItem::Question { id, .. }) => *id,
            _ => return,
        };
        // 记下这一格装的是哪一题的草稿，下一帧 `render_question_panel` 就不用再写一遍
        self.question_input_for.set(Some((token, id, cursor)));
        if self.question_input.read(cx).value().as_ref() == custom.as_str() {
            return;
        }
        self.question_input.update(cx, |state, cx| state.set_value(custom, window, cx));
    }

    /// 行内输入框打字：写回当前题「自己说」的文本。
    fn question_input_changed(&mut self, cx: &mut Context<Self>) {
        let Some(item_idx) = self.session().pending_question() else {
            return;
        };
        let Some(q) = self.session().question_cursor(item_idx) else {
            return;
        };
        let text = self.question_input.read(cx).value().to_string();
        self.sessions[self.active].set_custom_question_text(item_idx, q, text);
        cx.notify();
    }

    /// 行内输入框回车：答完了就提交，否则跳到下一道还没答的题。
    fn question_input_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item_idx) = self.session().pending_question() else {
            return;
        };
        self.question_input_changed(cx);
        if self.sessions[self.active].question_answers(item_idx).is_some() {
            self.submit_question(item_idx, cx);
            return;
        }
        if let Some(q) = self.session().question_cursor(item_idx) {
            let next = self.sessions[self.active].transcript[item_idx].next_open_question(q);
            self.sessions[self.active].set_question_cursor(item_idx, next);
            self.sync_question_input(item_idx, window, cx);
        }
        cx.notify();
    }

    /// 把提问的答案交给内核，并记进日志（重放时卡片上还看得见答了什么）。
    pub(crate) fn answer_question(
        &mut self,
        item_idx: usize,
        answer: claudesktop_core::QuestionAnswer,
        cx: &mut Context<Self>,
    ) {
        self.answer_question_in(self.active, item_idx, answer, cx);
    }

    /// 按会话下标回答提问（控制接口操作非激活会话时走这里）。
    pub(crate) fn answer_question_in(
        &mut self,
        idx: usize,
        item_idx: usize,
        answer: claudesktop_core::QuestionAnswer,
        cx: &mut Context<Self>,
    ) {
        let kernel = self.session_kernel(idx);
        self.sessions[idx].resolve_question(item_idx, answer, kernel.as_ref());
        // 答完提问模型接着跑：和发消息一样回到底部
        self.sessions[idx].follow_tail();
        if let Some(ChatItem::Question { id, answer: Some(answer), subagent, .. }) =
            self.sessions[idx].transcript.get(item_idx)
        {
            let record = Record::QuestionAnswered { id: *id, answer: answer.clone() };
            if subagent.is_some() {
                let token = self.sessions[idx].token;
                self.hub.update(cx, |_, cx| cx.emit(hub::HubEvent::SubagentChanged(token)));
            }
            self.persist(idx, record);
        }
        cx.notify();
    }

    /// 所有题都答好了才提交：每题选中的项和「自己说」一起交给内核，
    /// 由 [`Self::pick_question`]（单题 / 最后一题）或「提交」按钮调。
    pub(crate) fn submit_question(&mut self, item_idx: usize, cx: &mut Context<Self>) {
        // 行内输入框里的内容先落回当前题，免得刚打完字就点提交丢一行
        self.question_input_changed(cx);
        let is_form = match self.sessions[self.active].transcript.get(item_idx) {
            Some(ChatItem::Question { questions, .. }) => {
                questions.iter().any(|question| question.id.is_some())
            }
            _ => false,
        };
        if is_form {
            let confirmed = self.sessions[self.active].confirm_question(item_idx);
            if let Some(values) = self.sessions[self.active].form_answers(item_idx) {
                self.answer_question(
                    item_idx,
                    claudesktop_core::QuestionAnswer::Form { values },
                    cx,
                );
            } else if confirmed {
                cx.notify();
            } else {
                self.toast(Notification::warning("还有必填项未完成"), cx);
            }
            return;
        }
        let Some(answers) = self.sessions[self.active].question_answers(item_idx) else {
            self.toast(Notification::warning("还有题没答完"), cx);
            return;
        };
        self.answer_question(item_idx, claudesktop_core::QuestionAnswer::Answers { answers }, cx);
    }

    fn submit_freeform_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((idx, q, kind)) = self.sessions[self.active].pending_freeform() else {
            return;
        };
        let (required, default_value) = match self.sessions[self.active].transcript.get(idx) {
            Some(ChatItem::Question { questions, .. }) => {
                let question = questions.get(q);
                (
                    question.is_some_and(|question| question.required),
                    question.and_then(|question| question.default_value.clone()),
                )
            }
            _ => (false, None),
        };
        let text = self.input.read(cx).value().trim().to_string();
        let text = default_value.filter(|_| text.is_empty()).unwrap_or(text);
        if required && text.is_empty() {
            self.toast(Notification::warning("这一项还没有填写"), cx);
            return;
        }
        let valid = match kind {
            claudesktop_core::QuestionKind::Text => true,
            claudesktop_core::QuestionKind::Number => {
                text.is_empty() && !required
                    || text.parse::<f64>().ok().is_some_and(|number| number.is_finite())
            }
            claudesktop_core::QuestionKind::Integer => {
                text.is_empty() && !required || text.parse::<i64>().is_ok()
            }
            claudesktop_core::QuestionKind::Choice | claudesktop_core::QuestionKind::Boolean => {
                return;
            }
        };
        if !valid {
            self.toast(
                Notification::warning(if kind == claudesktop_core::QuestionKind::Integer {
                    "请输入整数"
                } else {
                    "请输入数字"
                }),
                cx,
            );
            return;
        }
        self.sessions[self.active].answer_text_question(idx, q, text);
        self.input.update(cx, |state, cx| state.set_value("", window, cx));
        if let Some(values) = self.sessions[self.active].form_answers(idx) {
            self.answer_question(idx, claudesktop_core::QuestionAnswer::Form { values }, cx);
        } else {
            cx.notify();
        }
        self.focus_input(window, cx);
    }

    /// 权限卡上的「拒绝并说明」：按拒绝应答，停下这一轮，请用户在输入框里说要怎么改
    /// （对照 CLI 的 "No, and tell Claude what to do differently"）。输入框里已经写好了就直接发出。
    pub(crate) fn reject_and_steer(
        &mut self,
        item_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reject = match self.session().transcript.get(item_idx) {
            Some(ChatItem::Permission { options, resolved: None, .. }) => options
                .iter()
                .find(|o| o.kind == "reject_once")
                .or_else(|| options.iter().find(|o| o.kind.starts_with("reject")))
                .map(|o| (o.id.clone(), o.name.clone())),
            _ => return,
        };
        // 内核没给拒绝项时按取消应答
        self.resolve_permission(item_idx, reject, cx);
        if self.session().busy {
            self.stop(window, cx);
        }
        let active = self.active;
        self.sessions[active].steering = Some("说说要它怎么改，回车发送");
        self.send(window, cx);
        self.focus_input(window, cx);
        cx.notify();
    }

    /// 排队的压缩（`Session::compact_queued`）：一轮正常结束后、发排队的消息**之前**压成一轮。
    /// 返回是不是这会儿接着压（调用方据此别再往下走）。和 [`Self::dispatch_queued`] 同样的前提：
    /// 会话忙着、正在停、还没就绪时不动它，留着等下一个时机（一轮结束 / `Started`）。
    fn queued_compaction(&mut self, idx: usize) -> bool {
        let s = &self.sessions[idx];
        if !s.compact_queued || s.busy || s.stopping || s.kernel_rewinding || !s.ready {
            return false;
        }
        self.sessions[idx].compact_queued = false;
        self.start_compaction(idx, "这个会话还没接上内核：压缩没有做")
    }

    /// 让内核把第 `idx` 个会话的上下文压成摘要，自成一轮；返回压起来了没有。
    /// `unbound` 是会话还没接上内核时记进对话的说明。
    fn start_compaction(&mut self, idx: usize, unbound: &str) -> bool {
        if self.sessions[idx].is_agent_managed() {
            return false;
        }
        let kernel = self.session_kernel(idx);
        let s = &mut self.sessions[idx];
        match (kernel, s.acp_id.clone()) {
            (Some(kernel), Some(id)) => match kernel.compact(&id) {
                Ok(()) => {
                    s.begin_turn();
                    s.compact_turn = true;
                    true
                }
                Err(err) => {
                    s.note(format!("压缩上下文失败：{err}"));
                    false
                }
            },
            _ => {
                s.note(unbound);
                false
            }
        }
    }

    /// 手动压缩当前会话的上下文（自研内核、空闲时）：自成一轮，进度和结果作为一行出现在对话里。
    /// 一轮跑着时排到这一轮后面（和排队的消息一样，见 `ChatApp::queued_compaction`）。
    pub(crate) fn compact_session(&mut self, cx: &mut Context<Self>) {
        let active = self.active;
        let s = &mut self.sessions[active];
        // 发出去了：光标后面那句灰字作废（它按上下文猜的，压完就不成立了）
        self.suggestion.clear();
        if s.busy || s.stopping || s.kernel_rewinding || !s.history_loaded {
            s.compact_queued = true;
            self.ensure_history_loaded(active, cx);
            cx.notify();
            return;
        }
        self.start_compaction(active, "这个会话还没接上内核：先发一条消息，再压缩");
        cx.notify();
    }

    /// 停下当前会话这一轮。排队的消息退回输入框（对照 CLI：停下来通常是要改主意）。
    pub(crate) fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pending_steers) = self.stop_session_at(self.active, cx) {
            self.sessions[self.active].queued.splice(
                0..0,
                pending_steers.into_iter().map(|steer| QueuedPrompt {
                    text: steer.text.to_string(),
                    images: Vec::new(),
                    files: Vec::new(),
                }),
            );
            self.unqueue(None, window, cx);
        }
    }

    /// 停下第 `idx` 个会话这一轮（不动输入框）。控制接口操作非激活会话时走这里；
    /// 返回收回的插话，托管子会话被拒时返回 None。
    pub(crate) fn stop_session_at(
        &mut self,
        idx: usize,
        cx: &mut Context<Self>,
    ) -> Option<std::collections::VecDeque<PendingSteer>> {
        if self.refuse_managed(idx, cx) {
            return None;
        }
        let kernel = self.session_kernel(idx);
        let s = &mut self.sessions[idx];
        let pending_steers = std::mem::take(&mut s.pending_steers);
        s.cancel_token += 1;
        let ended_event_expected = s.busy || s.stopping;
        s.busy = false;
        // 正在流式的思考块收起，不然停下后还挂着「思考中…」；压缩到一半的那行也收尾
        s.flush_stream();
        s.finish_thinking();
        s.interrupt_foreground(kernel.as_ref());
        s.settle_compaction(CompactState::Failed("已停止".into()));
        let thought = s.take_thought_done();
        match (&kernel, s.acp_id.clone()) {
            (Some(kernel), Some(id)) => {
                // 只等前台轮的结束事件。空闲时取消后台等待或重复停止，无需挡住新消息。
                s.stopping = kernel.cancel(&id).is_ok() && ended_event_expected;
                s.note("已请求停止");
            }
            _ => s.note("已停止（演示回放）"),
        }
        // 演示回放不落盘
        if let (Some(ms), Some(_)) = (thought, &kernel) {
            self.persist(idx, Record::Thought { elapsed_ms: ms });
        }
        // 停下通常是要改主意：排着的压缩也撤掉，说明一句
        self.sessions[idx].drop_queued_compaction("已停下");
        self.notify_control_waiters();
        cx.notify();
        Some(pending_steers)
    }

    pub(crate) fn register_browser_pane(
        &mut self,
        pane: WeakEntity<pane::browser_pane::BrowserPane>,
    ) {
        self.browser_pane = Some(pane);
    }

    fn on_browser_bridge_event(
        &mut self,
        ev: browser_bridge::BridgeUiEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use browser_bridge::BridgeUiEvent;
        use claudesktop_core::browser::BrowserControlState;

        match ev {
            BridgeUiEvent::Execute { req_id, session, action_label, cmd } => {
                let pane = self.ensure_browser_pane_for_agent(window, cx);
                let state = BrowserControlState::AgentControlling { session, action: action_label };
                pane.update(cx, |pane, cx| {
                    pane.set_control_state(state, cx);
                    pane.enqueue_command(req_id, cmd, window, cx);
                });
            }
            BridgeUiEvent::ControlChanged { state } => {
                if let Some(pane) = self.browser_pane.as_ref().and_then(|p| p.upgrade()) {
                    pane.update(cx, |pane, cx| pane.set_control_state(state, cx));
                }
            }
            BridgeUiEvent::CancelCommand { req_id } => {
                if let Some(pane) = self.browser_pane.as_ref().and_then(|p| p.upgrade()) {
                    pane.update(cx, |pane, _| pane.cancel_pending_command(req_id));
                }
            }
        }
    }

    /// 用户点击「接管」：立即切换状态、打断进行中/步间的浏览器操作并解除页面遮罩。
    pub(crate) fn browser_takeover(&mut self, cx: &mut Context<Self>) {
        if let Some(session_id) = self.browser_bridge.user_takeover() {
            let state = claudesktop_core::browser::BrowserControlState::UserTakeover {
                session: session_id,
            };
            if let Some(pane) = self.browser_pane.as_ref().and_then(|p| p.upgrade()) {
                pane.update(cx, |pane, cx| pane.set_control_state(state, cx));
            }
        }
    }

    /// 用户点击「交还 Agent」：唤醒等待中的浏览器工具并恢复控制权。
    pub(crate) fn browser_handback(&mut self, url: String, title: String, cx: &mut Context<Self>) {
        if self.browser_bridge.user_handback(url, title) {
            let state = self.browser_bridge.control_state();
            if let Some(pane) = self.browser_pane.as_ref().and_then(|p| p.upgrade()) {
                pane.update(cx, |pane, cx| pane.set_control_state(state, cx));
            }
        }
    }

    /// 用户在接管或控制态点击「停止」：释放浏览器控制并取消对应内核轮次。
    pub(crate) fn browser_stop_takeover(&mut self, cx: &mut Context<Self>) {
        if let Some(session_id) = self.browser_bridge.user_stop_takeover() {
            if let Some(pane) = self.browser_pane.as_ref().and_then(|p| p.upgrade()) {
                pane.update(cx, |pane, cx| {
                    pane.set_control_state(
                        claudesktop_core::browser::BrowserControlState::Idle,
                        cx,
                    );
                });
            }
            if let Some(idx) =
                self.sessions.iter().position(|s| s.acp_id.as_deref() == Some(session_id.as_str()))
            {
                self.stop_session_at(idx, cx);
            } else if let Some(kernel) = self.kernel_by_key(&KernelChoice::Builtin.key()) {
                let _ = kernel.cancel(&session_id);
            }
        }
    }

    /// 调试钩子：CLAUDESKTOP_OPEN=browser-agent | browser-takeover
    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn debug_browser_preview(
        &mut self,
        mode: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use claudesktop_core::browser::BrowserControlState;

        let state = if mode == "browser-takeover" {
            BrowserControlState::UserTakeover { session: "preview".into() }
        } else {
            BrowserControlState::AgentControlling {
                session: "preview".into(),
                action: "正在浏览文档并填充表单".into(),
            }
        };
        let pane = self.ensure_browser_pane_for_agent(window, cx);
        pane.update(cx, |pane, cx| {
            pane.set_debug_preview(
                "https://docs.anthropic.com/en/docs/build-with-claude/computer-use".into(),
                "Browser use — Anthropic Docs".into(),
                state,
                window,
                cx,
            );
        });
    }

    /// 内核把一次 `task` 调用升格成一等子会话：界面跟着建一个只读 Session，
    /// 侧栏挂在父会话行下面，不抢焦点。日志照常落盘，重开应用还能回看。
    fn add_managed_child(
        &mut self,
        key: &str,
        kind: &KernelChoice,
        parent_idx: usize,
        created: ManagedChildCreated,
        cx: &mut Context<Self>,
    ) {
        let ManagedChildCreated {
            child_session_id,
            call_id,
            title,
            agent,
            prompt,
            cwd,
            model,
            worktree,
        } = created;
        if self
            .sessions
            .iter()
            .any(|s| s.kernel == *kind && s.acp_id.as_deref() == Some(child_session_id.as_str()))
        {
            return;
        }
        let token = self.next_token;
        self.next_token += 1;
        let session_kind = self.sessions[parent_idx].kind;
        let mut child = self.new_session_of(kind.clone(), cwd, token, session_kind);
        child.kernel_key = key.to_owned();
        child.builtin_profile = self.sessions[parent_idx].builtin_profile;
        child.title = title.into();
        child.acp_id = Some(child_session_id);
        child.requested = true;
        child.ready = true;
        // 和磁盘恢复的会话同一套：不向内核 session/new，重放走本地日志
        child.restored = true;
        child.task = false;
        child.worktree = worktree;
        // 托管子会话从建立起就在跑，侧栏显示运行点
        child.busy = true;
        child.parent_token = Some(self.sessions[parent_idx].token);
        if !model.is_empty() {
            child.model_label = model.into();
        }
        // 只读归属绝不能因为存储不可用 / 父会话还没建档就丢掉
        let parent_id =
            self.sessions[parent_idx].meta.as_ref().map(|meta| meta.id.clone()).unwrap_or_default();
        child.origin = Some(SessionOrigin { parent_id, role: agent, call_id, managed: true });
        let idx = self.sessions.len();
        self.sessions.push(child);
        // 首条任务气泡也在内存里摆好（落盘的重放路径只补日志）
        self.sessions[idx].transcript.push(crate::model::ChatItem::User {
            text: prompt.as_str().into(),
            images: Vec::new(),
            files: Default::default(),
        });
        self.ensure_log(idx);
        self.persist(idx, Record::user(prompt));
        cx.notify();
    }

    /// 托管子会话收到新一轮指令：取消归档、恢复运行态，指令落成它的用户气泡。
    fn resume_managed_child(
        &mut self,
        idx: usize,
        key: &str,
        child_session_id: String,
        prompt: String,
        model: String,
        cx: &mut Context<Self>,
    ) {
        if !self.sessions[idx].is_agent_managed() {
            return;
        }
        if let Some(parent) =
            self.sessions[idx].parent_token.and_then(|token| self.session_index(token))
        {
            self.sessions[idx].builtin_profile = self.sessions[parent].builtin_profile;
        }
        let mut unarchived = false;
        if let Some(mut meta) = self.sessions[idx].meta.clone()
            && meta.archived
        {
            meta.archived = false;
            if let Some(store) = &self.store
                && let Err(err) = store.save_meta(&meta)
            {
                self.toast(Notification::error(format!("保存会话失败：{err}")), cx);
            }
            self.sessions[idx].meta = Some(meta);
            unarchived = true;
        }
        let s = &mut self.sessions[idx];
        s.busy = true;
        if s.history_loaded {
            self.append_managed_prompt(idx, prompt, &model);
        } else {
            // 和后续内核事件一起按顺序应用，避免恢复快照时覆盖新指令。
            s.deferred_events.push((
                key.to_owned(),
                RoutedEvent {
                    session: Some(child_session_id.clone()),
                    event: KernelEvent::ChildSessionPrompted { child_session_id, prompt, model },
                },
            ));
            self.ensure_history_loaded(idx, cx);
        }
        if unarchived {
            self.sync_sidebar(cx);
        }
        cx.notify();
    }

    fn append_managed_prompt(&mut self, idx: usize, prompt: String, model: &str) {
        if !model.is_empty() {
            self.sessions[idx].model_label = model.to_owned().into();
        }
        self.sessions[idx].flush_stream();
        self.sessions[idx].transcript.push(crate::model::ChatItem::User {
            text: prompt.as_str().into(),
            images: Vec::new(),
            files: Default::default(),
        });
        self.persist(idx, Record::user(prompt));
    }

    fn finish_managed_display(&mut self, idx: usize, cx: &mut Context<Self>) {
        let child = &mut self.sessions[idx];
        if !child.history_loaded {
            return;
        }
        child.flush_stream();
        // 子会话没有自己的 TurnEnded。归档时把最后一块写出并释放日志句柄。
        if let Some(mut log) = child.log.take()
            && let Err(err) = parallel_trace::measure("log_flush", || log.flush())
        {
            self.toast(Notification::error(format!("保存子会话失败：{err}")), cx);
        }
        if idx != self.active && self.chat_pane_of_token(self.sessions[idx].token, cx).is_none() {
            self.hibernate_display(idx, cx);
        }
    }

    /// 托管子会话结束后保留归档记录，仍可从父会话行和任务卡片打开。
    fn archive_managed_child(&mut self, idx: usize, cx: &mut Context<Self>) {
        let _trace = parallel_trace::span("child_archive", "");
        if !self.sessions[idx].is_agent_managed() {
            return;
        }
        let Some(mut meta) = self.sessions[idx].meta.clone() else { return };
        if meta.archived {
            return;
        }
        meta.archived = true;
        if let Some(store) = &self.store
            && let Err(err) = parallel_trace::measure("meta_save", || store.save_meta(&meta))
        {
            self.toast(Notification::error(format!("保存会话失败：{err}")), cx);
        }
        self.sessions[idx].meta = Some(meta);
        self.sync_sidebar(cx);
        cx.notify();
    }

    /// 托管子会话只读：用户发起的写操作统一在这里挡掉（返回 true = 已挡）。
    fn refuse_managed(&mut self, idx: usize, cx: &mut Context<Self>) -> bool {
        if !self.sessions[idx].is_agent_managed() {
            return false;
        }
        self.toast(Notification::warning("子会话由 agent 管理，只读"), cx);
        true
    }

    /// 按令牌找会话下标（侧栏嵌套、面包屑跳回父会话用）。
    pub(crate) fn session_index_by_token(&self, token: u64) -> Option<usize> {
        self.sessions.iter().position(|s| s.token == token)
    }

    /// 内核事件分发：连接级事件自己处理，会话级事件在绑定这个内核的会话里按 sessionId / token 找。
    pub(crate) fn on_kernel_event(
        &mut self,
        key: String,
        routed: RoutedEvent,
        cx: &mut Context<Self>,
    ) {
        self.apply_kernel_event(key, routed, false, cx);
    }

    fn apply_kernel_event(
        &mut self,
        key: String,
        routed: RoutedEvent,
        replaying: bool,
        cx: &mut Context<Self>,
    ) {
        let RoutedEvent { session, event } = routed;
        #[cfg(feature = "parallel-trace")]
        let _trace = parallel_trace::span("event_apply", event.tag());
        #[cfg(feature = "headless-screenshot")]
        hibernate_bench::record_event(&session, &event);
        let kernel = self.kernel_by_key(&key);
        let acp = self.settings.acp.clone();
        let kind = KernelChoice::from_key(&key, &acp);
        let Some(slot) = self.slot_mut(&key) else {
            return;
        };
        let slot = &mut *slot;
        slot.last_used = Some(Instant::now());
        let is_chunk = matches!(
            event,
            KernelEvent::AgentMessageChunk { .. } | KernelEvent::AgentThoughtChunk { .. }
        );
        // 工具进度（命令每 0.5 秒报一次）：输出没画在屏幕上时不必整窗重绘
        let progress_id = match &event {
            KernelEvent::ToolCallProgress { id, .. } => Some(id.clone()),
            _ => None,
        };
        let mut skip_notify = false;
        match event {
            KernelEvent::Connected { agent_name, .. } => {
                slot.ready = true;
                slot.error = false;
                slot.fatal = None;
                // 去掉 npm 作用域前缀（@scope/name → name），底栏空间有限
                let short = agent_name.rsplit('/').next().unwrap_or(&agent_name);
                slot.status = format!("{short} · 已连接").into();
                self.request_pending_sessions();
            }
            KernelEvent::AuthRequired { token, methods, message } => {
                if let Some(s) =
                    self.sessions.iter_mut().find(|s| s.kernel == kind && s.token == token)
                {
                    s.requested = false;
                    s.resuming = false;
                    s.apply_event(KernelEvent::AuthRequired { token, methods, message }, None);
                }
            }
            KernelEvent::AuthCompleted { method_id, success, message } => {
                for s in self.sessions.iter_mut().filter(|s| s.kernel == kind) {
                    s.apply_event(
                        KernelEvent::AuthCompleted {
                            method_id: method_id.clone(),
                            success,
                            message: message.clone(),
                        },
                        None,
                    );
                }
                if success {
                    self.request_pending_sessions();
                }
            }
            KernelEvent::UserQuestion { id, questions, tool } if session.is_none() => {
                let idx = self.active;
                self.sessions[idx]
                    .apply_event(KernelEvent::UserQuestion { id, questions, tool }, None);
            }
            KernelEvent::SessionFailed { token, message } => {
                if let Some(s) =
                    self.sessions.iter_mut().find(|s| s.kernel == kind && s.token == token)
                {
                    s.requested = false;
                    s.restored |= s.resuming;
                    s.resuming = false;
                    // 建会话失败：别把这条消息攥在手里等一个不会再来的 Started
                    s.autoprompt = None;
                    s.pending_subagent = None;
                    s.pending_goal_resume = false;
                    s.note(format!("创建会话失败：{message}"));
                }
            }
            KernelEvent::McpStatus { servers } => slot.mcp = servers,
            KernelEvent::PluginsChanged { enable, disable } => {
                if !enable.is_empty() || !disable.is_empty() {
                    self.save_ui_pref(
                        move |s| {
                            s.plugins_enabled.retain(|n| !disable.contains(n));
                            for name in &enable {
                                if !s.plugins_enabled.contains(name) {
                                    s.plugins_enabled.push(name.clone());
                                }
                            }
                        },
                        cx,
                    );
                }
                self.rescan_plugins(cx);
            }
            KernelEvent::MemorySuggested { candidates } => {
                // 只进设置页顶部的待确认区，不进对话流（误记的代价比漏记大）。
                // 来源会话用事件自己的 sessionId；第几轮按对话里的用户消息数算（和内核的轮次对齐）
                let sid = session.clone().unwrap_or_default();
                let turn = self
                    .sessions
                    .iter()
                    .find(|s| s.acp_id.as_deref() == Some(sid.as_str()))
                    .map(Session::user_message_count)
                    .unwrap_or(0) as u64;
                self.memory_candidates.push(candidates, &sid, turn);
                cx.notify();
            }
            KernelEvent::BackgroundTasks { tasks } => {
                let ready: std::collections::BTreeSet<_> =
                    tasks.iter().filter(|t| t.ready_to_resume).map(|t| t.session.clone()).collect();
                let old = std::mem::replace(&mut slot.tasks, tasks.clone());
                let counts_changed = self.sync_background_ui(&old, &tasks);
                for sid in ready {
                    if let Some(idx) = self
                        .sessions
                        .iter()
                        .position(|s| s.kernel == kind && s.acp_id.as_ref() == Some(&sid))
                    {
                        self.dispatch_background(idx, cx);
                    }
                }
                if counts_changed {
                    self.sync_sidebar(cx);
                    cx.notify();
                }
                self.refresh_composer(cx);
            }
            KernelEvent::SubagentWaitReady => {
                if let Some(idx) = session.as_deref().and_then(|id| {
                    self.sessions
                        .iter()
                        .position(|s| s.kernel == kind && s.acp_id.as_deref() == Some(id))
                }) {
                    self.dispatch_background(idx, cx);
                }
            }
            KernelEvent::Fatal(message) => {
                slot.ready = false;
                slot.error = true;
                slot.status = "内核错误".into();
                // 多半发生在刚启动时（命令找不到、agent 一起来就退出），这会儿用户常常还在首页，
                // 对话流里的说明看不到，所以另弹一条提示
                let text = crate::model::kernel_failure_text(
                    &kind.label(&acp),
                    crate::settings::agent_command(&slot.agent_cmd),
                    &message,
                );
                slot.fatal = Some(message.clone());
                for s in self.sessions.iter_mut().filter(|s| s.kernel == kind) {
                    s.on_fatal(&message, kernel.as_ref());
                }
                self.toast(Notification::error(text), cx);
            }
            event => {
                // 后台任务的回执已经落进对话流了，停靠条上的驻留就撤掉（别两处重复）
                if let KernelEvent::BackgroundResumed { id, .. }
                | KernelEvent::BackgroundExited { id, .. } = &event
                {
                    let id = id.clone();
                    if self.drop_bg_linger(&id) {
                        self.refresh_composer(cx);
                    }
                }
                // 内核记下一条记忆时顺手刷新「记忆」页
                if matches!(&event, KernelEvent::MemoryChanged { .. })
                    && self.settings_open
                    && self.settings_form.tab == memory_view::MEMORY_TAB
                {
                    self.reload_memory_view();
                }
                // 托管子会话建立：跟父会话的映射建一个只读 Session（不切过去）
                let child_created = match &event {
                    KernelEvent::ChildSessionCreated {
                        child_session_id,
                        call_id,
                        title,
                        agent,
                        prompt,
                        cwd,
                        model,
                        worktree,
                        ..
                    } if !replaying => Some(ManagedChildCreated {
                        child_session_id: child_session_id.clone(),
                        call_id: call_id.clone(),
                        title: title.clone(),
                        agent: agent.clone(),
                        prompt: prompt.clone(),
                        cwd: cwd.clone(),
                        model: model.clone(),
                        worktree: worktree.clone(),
                    }),
                    _ => None,
                };
                if let Some(created) = child_created
                    && let Some(parent_idx) = parallel_trace::measure("session_lookup", || {
                        session.as_deref().and_then(|id| {
                            self.sessions
                                .iter()
                                .position(|s| s.kernel == kind && s.acp_id.as_deref() == Some(id))
                        })
                    })
                {
                    self.add_managed_child(&key, &kind, parent_idx, created, cx);
                }
                // 子会话续发一轮：取消归档、恢复运行态，并把这条指令记成它的用户气泡
                let child_prompted = match &event {
                    KernelEvent::ChildSessionPrompted { child_session_id, prompt, model }
                        if !replaying =>
                    {
                        Some((child_session_id.clone(), prompt.clone(), model.clone()))
                    }
                    _ => None,
                };
                if let Some((child_id, prompt, model)) = child_prompted
                    && let Some(child_idx) = parallel_trace::measure("session_lookup", || {
                        self.sessions
                            .iter()
                            .position(|s| s.acp_id.as_deref() == Some(child_id.as_str()))
                    })
                {
                    self.resume_managed_child(child_idx, &key, child_id, prompt, model, cx);
                }
                // 会话级事件：Started 按令牌认领，其余按 sessionId
                let idx = parallel_trace::measure("session_lookup", || match &event {
                    KernelEvent::Started { token, .. } => {
                        self.sessions.iter().position(|s| s.kernel == kind && s.token == *token)
                    }
                    _ => session.as_deref().and_then(|id| {
                        self.sessions
                            .iter()
                            .position(|s| s.kernel == kind && s.acp_id.as_deref() == Some(id))
                    }),
                });
                if let Some(idx) = idx {
                    // 托管子会话一轮结束：事件是按父会话发的，归档要找到子会话自己
                    if !replaying
                        && let KernelEvent::ChildSessionClosed { child_session_id, .. } = &event
                        && let Some(child_idx) = parallel_trace::measure("session_lookup", || {
                            self.sessions.iter().position(|s| {
                                s.acp_id.as_deref() == Some(child_session_id.as_str())
                            })
                        })
                    {
                        self.sessions[child_idx].busy = false;
                        self.archive_managed_child(child_idx, cx);
                        self.finish_managed_display(child_idx, cx);
                    }
                    if !self.sessions[idx].history_loaded
                        && self.sessions[idx].display_snapshot.is_some()
                    {
                        self.sessions[idx]
                            .deferred_events
                            .push((key, RoutedEvent { session, event }));
                        self.ensure_history_loaded(idx, cx);
                        return;
                    }
                    // 有事发生的会话算「在用」：LRU 冷会话回收不先冷它
                    self.sessions[idx].touch();
                    // 检查点：内容存成 blob、日志里记哈希，不进对话
                    let event = match event {
                        KernelEvent::FileChanged { path, before, after } => {
                            self.record_file_change(idx, path, before, after);
                            return;
                        }
                        // 工具加载：模型手里多出来的工具定义，续接时要还给模型
                        KernelEvent::ToolsLoaded { names } => {
                            self.persist(idx, Record::ToolLoadout { names });
                            return;
                        }
                        event => event,
                    };
                    let turn_over = matches!(
                        event,
                        KernelEvent::TurnEnded { .. } | KernelEvent::PromptFailed { .. }
                    );
                    // 正常结束才接着发排队的消息，出错、被取消时先停着，由用户决定；
                    // 用户停下以后才排的（停止期间发的、「拒绝并说明」的理由）等停稳了就发
                    let clean_end = matches!(
                        &event,
                        KernelEvent::TurnEnded { stop_reason } if matches!(stop_reason.as_str(), "end_turn" | "waiting_for_task")
                    ) || (turn_over && self.sessions[idx].stopping);
                    // 先看（record_turn 会清掉手动压缩的标记）
                    let attention = self.sessions[idx].attention(&event);
                    if Record::worth_keeping(&event) {
                        self.persist(idx, Record::Event { event: event.clone() });
                    }
                    if turn_over {
                        self.record_turn(idx);
                        self.touch_meta(idx);
                        // 上一轮出错了：排着的压缩丢掉，说明一句；排队的消息不自动发，
                        // 由用户看着决定（见输入框上方的队列）。用户停下的在 `stop` 里已经撤掉了
                        if !clean_end {
                            self.sessions[idx].drop_queued_compaction("这一轮出错了");
                        }
                    }
                    // 思考 chunk 不按 50ms 流式重画：整块攒好才会跳出（见 sync_live_think），
                    // 只在刚开始思考或 GPT 摘要标题变化时立刻通知一次，其余交给 1 秒定时器推进
                    let was_thinking = self.sessions[idx].is_streaming_thinking();
                    let before_summary =
                        self.sessions[idx].live_thinking_summary().map(str::to_owned);
                    let prompt = self.sessions[idx].apply_event(event.clone(), kernel.as_ref());
                    let thinking_started = matches!(event, KernelEvent::AgentThoughtChunk { .. })
                        && !was_thinking
                        && self.sessions[idx].is_streaming_thinking();
                    let thinking_summary_changed =
                        matches!(event, KernelEvent::AgentThoughtChunk { .. })
                            && before_summary.as_deref()
                                != self.sessions[idx].live_thinking_summary();
                    if idx == self.active
                        && matches!(event, KernelEvent::AvailableCommandsChanged { .. })
                    {
                        self.update_completion(cx);
                    }
                    if matches!(event, KernelEvent::Started { .. }) {
                        if let Some(choice) = self.sessions[idx].pending_executor.take() {
                            self.apply_executor_choice(idx, choice);
                        }
                        self.persist_session_mode(idx, cx);
                    }
                    // 端点回了「这个模型看不了图片」：把这轮用过的模型记进设置，
                    // 下次附上图时直接按「看不了」提醒（设置页里能清掉）
                    if let KernelEvent::PromptFailed { message } = &event
                        && claudesktop_core::image_prep::image_rejection(message)
                    {
                        let model = if self.sessions[idx].kernel == KernelChoice::Builtin {
                            self.session_executor(&self.sessions[idx]).map(|(_, model)| model)
                        } else {
                            None
                        }
                        .unwrap_or(&self.sessions[idx].model_label)
                        .to_string();
                        if !model.is_empty()
                            && !self
                                .settings
                                .no_vision_models
                                .iter()
                                .any(|m| m.eq_ignore_ascii_case(&model))
                        {
                            let record = model.clone();
                            self.save_ui_pref(move |s| s.no_vision_models.push(record.clone()), cx);
                            self.push_no_vision_models();
                        }
                    }
                    // 网关又记了请求：用量页的费用、请求跟着刷新（不用等这一轮跑完再手动重读）。
                    // 工具循环每一步都会报用量，只在请求日志真看得见时才读（它自己攒 2 秒）
                    if turn_over
                        || (self.requests_shown()
                            && matches!(event, KernelEvent::UsageUpdated { .. }))
                    {
                        self.refresh_requests_soon(cx);
                    }
                    // 模型起了标题：元信息也跟着更新（TurnEnded 时写的还是旧标题）
                    if matches!(event, KernelEvent::TitleGenerated { .. }) {
                        self.touch_meta(idx);
                    }
                    // 这条事件收尾了一段思考：用时紧跟着写进日志，重放时挂回那段思考
                    if let Some(ms) = self.sessions[idx].take_thought_done() {
                        self.persist(idx, Record::Thought { elapsed_ms: ms });
                    }
                    if turn_over {
                        self.probe_context_window(idx, cx);
                        if attention.is_some() {
                            self.mark_unread(idx);
                        }
                    }
                    if let Some(body) = attention {
                        self.notify_attention(idx, body, cx);
                    }
                    if let Some(prompt) = prompt {
                        self.submit_to(idx, prompt, cx);
                    }
                    if clean_end {
                        // 排着的压缩先压（它自成一轮），压起来了排队的话等压完再发
                        if !self.queued_compaction(idx) {
                            self.dispatch_queued(idx, cx);
                            // 这一轮正常结束、输入框空着：猜用户接下来会发的那一句（见 suggest.rs）
                            if idx == self.active
                                && !self.settings_open
                                && matches!(&event, KernelEvent::TurnEnded { stop_reason } if stop_reason == "end_turn")
                            {
                                self.schedule_next_suggestion(cx);
                            }
                        }
                    }
                    // 一轮结束、worktree 会话：刷新分支状态（脏文件数、领先几个提交）
                    if turn_over {
                        self.dispatch_background(idx, cx);
                        self.refresh_worktree(idx, cx);
                        self.refresh_git_branch(idx, cx);
                    }
                    // 刚就绪（Started）：建 worktree 期间排队的话这会儿能发了
                    if matches!(event, KernelEvent::Started { .. }) {
                        self.flush_pending_thinking(idx, kernel.as_deref());
                        self.flush_pending_web(idx, kernel.as_deref());
                        if let Some((task, request)) = self.sessions[idx].pending_subagent.take() {
                            self.request_subagent_action(idx, task, request, cx);
                        }
                        if std::mem::take(&mut self.sessions[idx].pending_goal_resume) {
                            self.resume_goal(self.sessions[idx].token, cx);
                        }
                        if !self.queued_compaction(idx) {
                            self.dispatch_queued(idx, cx);
                        }
                    }
                    // 流式 chunk 只是进了合批缓冲、还没并进正文时不重画
                    // （界面按 STREAM_FLUSH 的节奏出字）；并进过的那一拍照常重画。
                    // 折叠着的工具行收到进度也不重画：内容照常写进卡片，展开就能看到最新的
                    let hidden_progress = progress_id.as_deref().is_some_and(|id| {
                        !(idx == self.active
                            && self.sessions[idx]
                                .is_tool_output_visible(id, self.settings.view_mode))
                    });
                    let thought_update = thinking_started || thinking_summary_changed;
                    skip_notify = (is_chunk
                        && !self.sessions[idx].take_stream_dirty()
                        && !thought_update)
                        || hidden_progress
                        // 思考只进缓冲不重画（刚创建或 GPT 摘要标题变化时立即刷新）
                        || (matches!(event, KernelEvent::AgentThoughtChunk { .. })
                            && !thought_update);
                }
            }
        }
        // 驻留只有 1.5 秒：排一个准点定时器，别让 1 秒心跳把收起拖到两秒多
        if let Some(until) = parallel_trace::measure("linger_scan", || {
            self.sessions.iter().filter_map(|s| s.live_linger_until()).min()
        }) && self.linger_timer != Some(until)
        {
            self.linger_timer = Some(until);
            cx.spawn(async move |this, cx| {
                let wait = until.saturating_duration_since(Instant::now());
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |app: &mut Self, cx| {
                    app.linger_timer = None;
                    cx.notify();
                });
            })
            .detach();
        }
        // 控制接口的等待者只在非 chunk 事件上扫：流式 token 每秒几十次，不能每次都过一遍
        if !is_chunk {
            self.notify_control_waiters();
        }
        if !skip_notify {
            cx.notify();
        }
    }

    /// 确保第 `idx` 个会话的日志已打开（首次写入时建档）；失败时提示并停用存储。
    fn ensure_log(&mut self, idx: usize) {
        if self.sessions[idx].log.is_some() || self.sessions[idx].ephemeral {
            // 侧问影子会话不开日志、不建档
            return;
        }
        // 存储可能已在别处停用（写盘失败）。这里取局部引用，不再 `unwrap`——
        // 那是运行期持久化路径，存储异常不该让整个界面 panic。
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let agent_cmd = self.session_agent_identity(idx);
        let s = &mut self.sessions[idx];
        let opened = match &s.meta {
            Some(meta) => store.append_log(&meta.id),
            None => store.create(&s.title, s.cwd.clone(), &agent_cmd).map(|(mut meta, log)| {
                meta.set_kernel_session(s.acp_id.clone());
                // 是不是任务、跑在哪个 worktree 在建档时定下来（侧栏据此分组，见 sidebar.rs）；
                // 会话类型也在这里写死（建好就不再改）
                meta.task = s.task;
                meta.worktree = s.worktree.clone();
                meta.kind = s.kind;
                meta.web = (s.kind == SessionKind::Chat).then_some(s.web);
                meta.mode = s.mode_id().map(str::to_string);
                // 托管子会话的归属也要落盘：重开应用后才知道它挂在谁下面、只读
                meta.origin = s.origin.clone();
                let _ = store.save_meta(&meta);
                s.meta = Some(meta);
                log
            }),
        };
        match opened {
            Ok(log) => s.log = Some(log),
            Err(err) => {
                s.note(format!("会话未能保存：{err}"));
                self.store = None;
            }
        }
    }

    /// 往第 `idx` 个会话的日志追加一条记录；首次写入时建档。返回是否写入成功。
    /// 写盘失败只提示一次，不影响对话本身。
    fn persist(&mut self, idx: usize, record: Record) -> bool {
        if self.store.is_none() || self.sessions[idx].ephemeral {
            // 侧问影子会话：整份都不落盘（不建档、不开日志、不写记录）
            return false;
        }
        parallel_trace::measure("log_open", || self.ensure_log(idx));
        parallel_trace::measure("log_append", || {
            self.sessions[idx].log.as_mut().is_some_and(|log| log.append(record).is_ok())
        })
    }

    /// 内核改了文件：改动前后的内容存成 blob，日志里记哈希（回退时还原，见 rewind.rs）。
    /// 存储不可用时不记，回退时就没有这个文件。
    fn record_file_change(
        &mut self,
        idx: usize,
        path: String,
        before: Option<String>,
        after: Option<String>,
    ) {
        if self.store.is_none() {
            return;
        }
        self.ensure_log(idx);
        let (Some(store), Some(meta)) = (&self.store, &self.sessions[idx].meta) else {
            return;
        };
        let save = |text: Option<String>| text.map(|t| store.save_blob(&meta.id, &t)).transpose();
        match (save(before), save(after)) {
            (Ok(before), Ok(after)) => {
                self.persist(idx, Record::FileChanged { path, before, after, reverted: None });
            }
            (Err(err), _) | (_, Err(err)) => {
                self.sessions[idx].note(format!("检查点没存上（回退时还原不了 {path}）：{err}"))
            }
        }
    }

    /// 首帧后在后台恢复用量缓存并补扫追加日志，不让统计读取阻塞启动。
    fn start_usage_index(&mut self, metas: Vec<SessionMeta>, cx: &mut Context<Self>) {
        if self.usage_indexing {
            return;
        }
        let Some(store) = self.store.clone() else { return };
        let indexed: std::collections::HashSet<String> =
            metas.iter().map(|m| m.id.clone()).collect();
        self.usage_indexing = true;
        let generation = self.usage_index_generation;
        let index_started_ms = now_ms();
        cx.spawn(async move |this, cx| {
            let started_at = Instant::now();
            let turns = cx
                .background_executor()
                .spawn(async move { usage::build_index(&store, &metas) })
                .await;
            this.update(cx, |app, cx| {
                app.usage_indexing = false;
                if app.usage_index_generation != generation {
                    let metas = app.store.as_ref().map(|s| s.list()).unwrap_or_default();
                    app.start_usage_index(metas, cx);
                    return;
                }
                crate::perf_elapsed("usage_index", started_at);
                // 索引运行期间新产生的轮次不在快照里，不能被旧结果覆盖。
                app.usage.retain(|t| !indexed.contains(&t.session) || t.at_ms >= index_started_ms);
                let recent: std::collections::HashSet<(String, u64)> = app
                    .usage
                    .iter()
                    .filter(|t| t.at_ms >= index_started_ms)
                    .map(|t| (t.session.clone(), t.at_ms))
                    .collect();
                app.usage.extend(
                    turns.into_iter().filter(|t| !recent.contains(&(t.session.clone(), t.at_ms))),
                );
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 一轮结束：把时间、模型、token、用时记进日志和用量统计。
    fn record_turn(&mut self, idx: usize) {
        let s = &mut self.sessions[idx];
        // 手动压缩自成一轮但没有用户消息：不记（用量概览只数跟在用户消息后面的轮次），
        // 也不能挂到上一轮名下，把那一轮回复下面的用时和用量换掉
        if std::mem::take(&mut s.compact_turn) {
            s.turn_started = None;
            s.turn_usage = Default::default();
            return;
        }
        let summary = s.close_turn();
        let TurnUsage { input: input_tokens, output: output_tokens, .. } = summary.usage;
        let model = Some(s.model_label.to_string()).filter(|m| m != UNKNOWN_MODEL);
        let context_tokens = Some(s.context_tokens).filter(|n| *n > 0);
        let at_ms = now_ms();
        self.persist(
            idx,
            Record::Turn {
                at_ms,
                model: model.clone(),
                input_tokens,
                output_tokens,
                elapsed_ms: summary.elapsed_ms,
                context_tokens,
                forked: false,
            },
        );
        let s = &self.sessions[idx];
        let session = s.meta.as_ref().map_or_else(|| format!("live-{}", s.token), |m| m.id.clone());
        self.usage.push(TurnStat { session, at_ms, model, tokens: input_tokens + output_tokens });
    }

    /// 用量统计：结束了的轮，加上还在跑的轮（按目前已知的用量算；跑完 `record_turn` 换成准数）。
    pub(super) fn usage_stats(&self) -> std::borrow::Cow<'_, [TurnStat]> {
        let live: Vec<TurnStat> = self
            .sessions
            .iter()
            .filter(|s| s.busy && !s.compact_turn && s.turn_started.is_some())
            .map(|s| TurnStat {
                session: s
                    .meta
                    .as_ref()
                    .map_or_else(|| format!("live-{}", s.token), |m| m.id.clone()),
                at_ms: now_ms(),
                model: Some(s.model_label.to_string()).filter(|m| m != UNKNOWN_MODEL),
                tokens: s.turn_usage.input + s.live_output_tokens(),
            })
            .collect();
        if live.is_empty() {
            return self.usage.as_slice().into();
        }
        let mut all = self.usage.clone();
        all.extend(live);
        all.into()
    }

    /// 发出消息或一轮结束时，刷新日志并保存元信息（标题 / 内核会话 ID / 更新时间）。
    fn touch_meta(&mut self, idx: usize) {
        let Some(store) = &self.store else {
            return;
        };
        let agent_cmd = self.session_agent_identity(idx);
        let s = &mut self.sessions[idx];
        let mode = s.mode_id().map(str::to_string);
        if let Some(log) = &mut s.log {
            let _ = parallel_trace::measure("log_flush", || log.flush());
        }
        if let Some(meta) = &mut s.meta {
            // 续接到别的 agent 后，会话就归新的 agent 了
            meta.agent = agent_cmd;
            meta.title = s.title.to_string();
            meta.set_kernel_session(s.acp_id.clone());
            meta.task = s.task;
            meta.worktree = s.worktree.clone();
            meta.kind = s.kind;
            meta.web = (s.kind == SessionKind::Chat).then_some(s.web);
            meta.mode = mode;
            meta.updated_ms = now_ms();
            let _ = parallel_trace::measure("meta_save", || store.save_meta(meta));
        }
    }

    /// 第 `idx` 个会话这一轮结束了：不在眼前就标成待查看（侧栏标点，切过去时清掉，见 `sync_sidebar`）。
    fn mark_unread(&mut self, idx: usize) {
        if idx != self.active || self.settings_open {
            self.sessions[idx].unread = true;
        }
    }

    pub(crate) fn start_demo(&mut self, idx: usize, token: u64, cx: &mut Context<Self>) {
        let script = build_demo_script();
        // 按会话令牌找（中途删了别的会话，下标会变）
        let session = self.sessions[idx].token;
        cx.spawn(async move |this, cx| {
            for step in script {
                cx.background_executor().timer(Duration::from_millis(step.0)).await;
                let mut cancelled = false;
                let _ = this.update(cx, |app, cx| {
                    match app.sessions.iter_mut().find(|s| s.token == session) {
                        Some(s) if s.cancel_token == token => s.apply_mock(&step.1),
                        _ => {
                            cancelled = true;
                            return;
                        }
                    }
                    cx.notify();
                });
                if cancelled {
                    return;
                }
            }
            let _ = this.update(cx, |app, cx| {
                if let Some(idx) = app.sessions.iter().position(|s| s.token == session) {
                    let s = &mut app.sessions[idx];
                    s.busy = false;
                    s.close_turn();
                    app.mark_unread(idx);
                    app.dispatch_queued(idx, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for ChatApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _trace = parallel_trace::span("root_render", "");
        static FIRST_FRAME: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        if !FIRST_FRAME.swap(true, std::sync::atomic::Ordering::Relaxed)
            && let Some(t0) = crate::STARTUP_T0.get()
            && std::env::var("CLAUDESKTOP_BENCH_STARTUP").is_ok()
        {
            let elapsed = t0.elapsed();
            eprintln!(
                "[startup_bench] main -> first_frame:     {:>6.2} ms",
                elapsed.as_secs_f64() * 1000.0
            );
            if std::env::var("CLAUDESKTOP_BENCH_EXIT").is_ok() {
                std::process::exit(0);
            }
        }
        // 压测：记帧时刻，并在根上最后画一个 canvas，量这一帧 render → paint 的工作量
        let frame_probe = self.frame_log.as_mut().map(|log| {
            let t0 = std::time::Instant::now();
            log.push(t0);
            let work = self.frame_work.clone();
            canvas(
                |_, _, _| {},
                move |_, _, _, _| work.borrow_mut().push(t0.elapsed().as_secs_f64() * 1000.),
            )
            .absolute()
            .size_0()
        });

        // 顶栏高度跟字号缩放，系统红绿灯要跟着挪（字号没变就不动）
        #[cfg(target_os = "macos")]
        {
            let rem = window.rem_size();
            if self.traffic_lights_rem != Some(rem) {
                self.traffic_lights_rem = Some(rem);
                window.set_traffic_light_position(chrome::traffic_light_origin(rem));
            }
        }

        // 侧栏 / 命令面板切了会话：让聚焦的那块对话 Pane 跟上（多开时尤其要）
        self.sync_focus_to_active(window, cx);
        // 侧栏是缓存 view：它用到的状态变了才让它重画（每帧比一次指纹，很便宜）
        self.sync_sidebar(cx);
        // 共享态的投影同理：没变就不发事件（见 hub.rs）
        self.sync_hub(window, cx);
        self.sync_placeholder(window, cx);

        // 顶栏是主窗的固定一条（见 chrome.rs）：侧栏、工作区、弹出面板都在它下面
        let chrome_bar = self.render_header(window, cx);
        let workspace = self.render_workspace(window, cx);

        let mut root = div();
        // 中文回退字体：根上设一次，子元素换 font_family 时继承
        root.text_style().font_fallbacks = Some(cjk_fallbacks());
        // 不用系统标题栏：顶上一条全局薄顶栏兼做标题栏，下面整片交给侧栏 + 工作区
        let root = root
            .v_flex()
            .size_full()
            .font_family(sans())
            .text_size(TEXT_BODY)
            .bg(rgb(PAPER))
            .text_color(rgb(INK))
            .relative()
            .child(chrome_bar)
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(!self.settings_navigation_only(), |d| {
                        d.children(self.render_sidebar_slot(window, cx))
                            .child(self.render_sidebar_handle(cx))
                    })
                    .child(workspace)
                    .when(!self.settings_navigation_only(), |d| {
                        d.child(self.sidebar_spinners_view.clone())
                    }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                // 棱镜描边跟随指针：这里只通知描边自己，不让 ChatApp 变脏（见 prism_rim.rs）
                this.track_rim_pointer(event.position, window, cx);
                // 首页背景的指针扰动同理（见 home_backdrop.rs）
                this.track_home_pointer(event.position, cx);
                let Some(drag) = this.panel_resizing else { return };
                let rem = window.rem_size();
                let dx = (event.position.x - drag.start_x) / rem;
                // 只有左侧栏还能拖宽度：右侧那一列现在是 dock 的右区域，拖拽由 base 管
                this.sidebar_width_delta = drag.start_width - SIDEBAR_W.0 + dx;
                let _ = drag.right;
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    // 首页空白处点一下：给字阵丢一个波包
                    this.home_splash(event.position, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.panel_resizing.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .children(frame_probe);
        // 无头截图：CLAUDESKTOP_OPEN=context-card:* 时把用量卡直接摆在左下角
        #[cfg(feature = "headless-screenshot")]
        let root = match self.context_card_preview(cx) {
            Some(card) => root.child(card),
            None => root,
        };
        // 快捷键（见 keys.rs）
        self.with_key_actions(root, cx)
    }
}

/// 工作目录的显示名：取目录名，没有（如盘符根目录）就用整个路径。
pub(crate) fn project_label(dir: &Path) -> SharedString {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.display().to_string())
        .into()
}

/// 菜单里显示的完整路径：用户目录缩写成 `~`，免得长路径撑出面板。
pub(crate) fn short_path(dir: &Path) -> String {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    match home.and_then(|h| dir.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => dir.display().to_string(),
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// MIME 类型 → 存盘扩展名。
fn ext_of(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        _ => "png",
    }
}

/// 扩展名 → MIME 类型。
pub(crate) fn mime_of(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        _ => "image/png",
    }
}

/// 从磁盘读一张附件图片 → 发给内核的 base64（文件丢了返回 None，跳过）。
fn load_prompt_image(path: &std::path::Path) -> Option<PromptImage> {
    use base64::Engine as _;
    let bytes = std::fs::read(path).ok()?;
    Some(PromptImage {
        media_type: mime_of(path).to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    /// 复制到 Code 会话的只有对话本身：文件改动 / 检查点 / 回退不抄。
    #[core::prelude::v1::test]
    fn only_the_conversation_is_copied() {
        assert!(copyable(&Record::user("你好")));
        assert!(copyable(&Record::Event {
            event: KernelEvent::AgentMessageChunk { text: "在".into() }
        }));
        assert!(copyable(&Record::PermissionResolved { id: 1, label: "Yes".into() }));
        assert!(copyable(&Record::Thought { elapsed_ms: 1200 }));
        // 文件改动、检查点、回退不抄
        assert!(!copyable(&Record::FileChanged {
            path: "a.rs".into(),
            before: None,
            after: None,
            reverted: None,
        }));
        assert!(!copyable(&Record::Rewind {
            turn: 0,
            conversation: true,
            files: 0,
            prompt: "x".into(),
        }));
    }
}

#[cfg(test)]
mod fork_tests {
    use super::*;

    fn meta(id: &str) -> SessionMeta {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "title": "原会话",
            "cwd": ".",
            "agent": "builtin:http://x/v1#sonnet",
            "created_ms": 1,
            "updated_ms": 1,
            "kind": "code",
        }))
        .unwrap()
    }

    #[core::prelude::v1::test]
    fn fork_title_avoids_stacking_suffix() {
        assert_eq!(fork_title("修 bug"), "修 bug（分支）");
        assert_eq!(fork_title("修 bug（分支）"), "修 bug（分支）");
    }

    #[core::prelude::v1::test]
    fn fork_copyable_drops_checkpoints_rewinds_and_goals() {
        assert!(fork_copyable(&Record::user("你好")));
        assert!(fork_copyable(&Record::ToolLoadout { names: vec!["bash".into()] }));
        assert!(fork_copyable(&Record::Turn {
            at_ms: 10,
            model: Some("sonnet".into()),
            input_tokens: 100,
            output_tokens: 20,
            elapsed_ms: Some(2000),
            context_tokens: Some(120),
            forked: false,
        }));
        assert!(!fork_copyable(&Record::FileChanged {
            path: "a.rs".into(),
            before: None,
            after: None,
            reverted: None,
        }));
        assert!(!fork_copyable(&Record::RewindMessage {
            turn: 0,
            conversation: true,
            files: 0,
            prompt: "x".into(),
        }));
        assert!(!fork_copyable(&Record::Event { event: KernelEvent::GoalChanged { goal: None } }));
        assert!(!fork_copyable(&Record::Event {
            event: KernelEvent::GoalEvidenceUpdated {
                goal_id: "g".into(),
                evidence: serde_json::json!({}),
            },
        }));
    }

    #[core::prelude::v1::test]
    fn fork_prefix_preserves_selected_turn_for_ui_and_llm_history() {
        let records = vec![
            Record::user("第一问"),
            Record::Event { event: KernelEvent::AgentMessageChunk { text: "第一答".into() } },
            Record::Event { event: KernelEvent::TurnEnded { stop_reason: "end_turn".into() } },
            Record::Turn {
                at_ms: 10,
                model: Some("sonnet".into()),
                input_tokens: 100,
                output_tokens: 20,
                elapsed_ms: Some(1500),
                context_tokens: Some(120),
                forked: false,
            },
            Record::user("第二问"),
            Record::Event { event: KernelEvent::AgentMessageChunk { text: "第二答".into() } },
            Record::Event { event: KernelEvent::TurnEnded { stop_reason: "end_turn".into() } },
            Record::Turn {
                at_ms: 20,
                model: Some("opus".into()),
                input_tokens: 200,
                output_tokens: 40,
                elapsed_ms: Some(2500),
                context_tokens: Some(360),
                forked: false,
            },
        ];
        let prefix = claudesktop_core::prefix_turns(&records, 1);
        let forked_records: Vec<Record> = prefix
            .iter()
            .filter(|r| fork_copyable(r))
            .cloned()
            .map(|r| transform_fork_record(r, |p| Some(p.to_string())))
            .collect();

        let session =
            Session::from_records(1, meta("forked"), forked_records.clone(), &Default::default());
        assert_eq!(session.transcript.len(), 2);
        assert_eq!(session.turn_text(1), "第一答");
        assert_eq!(session.model_label.as_ref(), "sonnet");
        assert_eq!(session.context_tokens, 120);
        let summary = session.turn_summary(1).expect("第一轮应保留统计");
        assert_eq!(summary.elapsed_ms, Some(1500));
        assert!(matches!(forked_records.last(), Some(Record::Turn { forked: true, .. })));
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    fn meta(id: &str, kind: SessionKind) -> SessionMeta {
        serde_json::from_value(serde_json::json!({
            "id": id, "title": id, "cwd": ".", "agent": "",
            "created_ms": 1, "updated_ms": 1, "kind": kind,
        }))
        .unwrap()
    }

    #[core::prelude::v1::test]
    fn startup_prefers_saved_session_then_latest_eligible_in_the_same_space() {
        let mut archived = meta("archived", SessionKind::Code);
        archived.archived = true;
        let mut child = meta("child", SessionKind::Code);
        child.origin = Some(SessionOrigin {
            parent_id: "recent".into(),
            role: String::new(),
            call_id: "call".into(),
            managed: true,
        });
        let metas = [
            archived,
            child,
            meta("chat", SessionKind::Chat),
            meta("recent", SessionKind::Code),
            meta("saved", SessionKind::Code),
        ];
        assert_eq!(startup_session(&metas, SessionKind::Code, Some("saved")), Some(4));
        for saved in [None, Some("deleted"), Some("archived"), Some("child"), Some("chat")] {
            assert_eq!(startup_session(&metas, SessionKind::Code, saved), Some(3));
        }
        assert_eq!(startup_session(&metas, SessionKind::Chat, None), Some(2));
        assert_eq!(startup_session(&metas[..2], SessionKind::Code, None), None);
    }
}
