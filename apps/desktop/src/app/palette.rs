//! 命令面板（Ctrl+K）：对话框里放 gpui-kit `Command`，搜操作、会话、视图、权限模式和模型；
//! 打字时还按正文搜已载入会话里的消息（「消息」组，见 search.rs）。
//!
//! 条目不挂 `.action()`：对话框在 gpui-kit Root 的浮层里、不在 `ChatApp` 的键上下文下，
//! 派发出去的动作到不了 `keys.rs` 的处理函数。确认统一走 `on_confirm`，按下标找回 `PaletteCmd`。
//! 行内容用 `.child()` 自绘（图标、名称、灰色说明、快捷键 / 对勾），`.label()` / `.keywords()` 只管搜索。

use super::ChatApp;
use super::keys::{
    BROWSER_KEY, CHANGES_KEY, FILES_KEY, NEW_SESSION_KEY, SHORTCUTS_KEY, SIDE_CHAT_KEY,
    TERMINAL_KEY, TOGGLE_SIDEBAR_KEY,
};
use super::project_label;
use super::right_panel::RightTab;
use crate::model::ViewMode;
use crate::settings::{CodeThemeChoice, KernelChoice, Space, ThemeChoice};
use crate::theme::rgb;
use crate::theme::*;
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;

/// 面板宽度（rem：跟着界面缩放）
const PALETTE_W: Rems = rems(36.);

/// 一条命令确认后做的事。
#[derive(Clone, Debug, PartialEq)]
enum PaletteCmd {
    NewSession,
    /// 在聊天空间新建一个聊天（当前空间不是聊天时先切过去）
    NewChat,
    /// 在代码空间新建一个会话
    NewCode,
    /// 切到某个空间（聊天的会话本来就在当前空间时不新建）
    SwitchSpace(Space),
    ToggleSidebar,
    PickWorkspace,
    /// 选一个目录登记成侧栏项目（空项目也常驻）
    AddProject,
    /// 在当前目录的 git 仓库里建一个 worktree，新对话在那里开始
    Worktree,
    OpenSettings,
    /// 文件树与源码预览
    Files,
    /// 逐文件改动
    Changes,
    /// 会话计划 / 待办
    Plan,
    /// 子代理一览
    Subagent,
    /// 侧问（围绕主会话提问，不写入主线）
    SideChat,
    /// 终端（ConPTY）
    Terminal,
    /// 浏览器（WebView2 原生子窗口）
    Browser,
    /// 工作区布局回到默认（对话居中，文件 / 改动在右侧）
    ResetLayout,
    /// 用量页
    Usage,
    /// 在资源管理器里打开用量网关的日志目录
    GatewayLogs,
    Shortcuts,
    Export,
    Compact,
    /// 聊天接到某个项目的 Code 会话里继续（复制日志，见设计说明第八章）
    ContinueInProject,
    Session(usize),
    /// 跳到某会话的某条消息（会话下标, 行号）
    Message(usize, usize),
    /// 跳到磁盘上某个更早的会话的第几条用户消息（会话 ID, 轮次）
    History(String, usize),
    View(ViewMode),
    /// 配色
    Theme(ThemeChoice),
    /// 代码配色
    CodeTheme(CodeThemeChoice),
    Mode(usize),
    /// 挑模型（供应商档案下标, 模型 ID；挑别家的会切到那家，见 `choose_model_from`）
    Model(usize, String),
}

/// 一条命令的显示内容。
struct Entry {
    icon: IconAll,
    label: SharedString,
    desc: SharedString,
    key: Option<&'static str>,
    checked: bool,
    mono: bool,
    /// 说明另起一行（消息摘要很长，和会话名挤一行会把会话名挤没）
    stacked: bool,
    cmd: PaletteCmd,
}

impl Entry {
    fn new(icon: IconAll, label: impl Into<SharedString>, cmd: PaletteCmd) -> Self {
        Self {
            icon,
            label: label.into(),
            desc: SharedString::default(),
            key: None,
            checked: false,
            mono: false,
            stacked: false,
            cmd,
        }
    }

    fn desc(mut self, desc: impl Into<SharedString>) -> Self {
        self.desc = desc.into();
        self
    }

    fn key(mut self, key: &'static str) -> Self {
        self.key = Some(key);
        self
    }

    fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    fn stacked(mut self) -> Self {
        self.stacked = true;
        self
    }

    /// 面板里的一行：图标 + 名称 + 灰色说明，右端快捷键或当前项对勾。
    fn item(&self) -> CommandItem {
        let (icon, label, desc) = (self.icon, self.label.clone(), self.desc.clone());
        let (key, checked, mono, stacked) = (self.key, self.checked, self.mono, self.stacked);
        CommandItem::new().label(label.clone()).keywords([desc.clone()]).child(move |_, _| {
            let name = div()
                .min_w_0()
                .truncate()
                .text_size(TEXT_BODY)
                .text_color(rgb(INK))
                .when(mono, |d| d.font_family(MONO))
                .child(label.clone());
            let note = div().min_w_0().truncate().text_size(TEXT_SMALL).text_color(rgb(INK_SOFT));
            if stacked {
                return div()
                    .h_flex()
                    .items_center()
                    .gap_2p5()
                    .w_full()
                    .min_w_0()
                    .child(Icon::new(icon).size_4().flex_shrink_0().text_color(rgb(INK_SOFT)))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(name)
                            .child(note.child(desc.clone())),
                    );
            }
            div()
                .h_flex()
                .items_center()
                .gap_2p5()
                .w_full()
                .min_w_0()
                .child(Icon::new(icon).size_4().text_color(rgb(INK_SOFT)))
                .child(name)
                .when(!desc.is_empty(), |d| d.child(note.child(desc.clone())))
                .child(div().flex_1())
                .when_some(key, |d, k| d.child(ChatApp::kbd(k)))
                .when(checked, |d| {
                    d.child(Icon::new(IconAll::Check).size_4().text_color(rgb(CORAL)))
                })
        })
    }
}

/// 按当前状态列出面板的各组命令（空组不出现）。
fn palette_groups(app: &ChatApp) -> Vec<(&'static str, Vec<Entry>)> {
    let s = app.session();
    // 子会话由 agent 管理、只读：写入口不给（别的会话还能正常切换 / 新建）
    let managed = s.is_agent_managed();
    let mut actions = vec![
        Entry::new(IconAll::MessageSquarePlus, "新会话", PaletteCmd::NewSession)
            .key(NEW_SESSION_KEY)
            .desc("在当前空间里新建"),
        Entry::new(IconAll::MessageSquare, "新建聊天", PaletteCmd::NewChat)
            .desc("聊天直接连模型：没有工作目录，只带联网和记忆"),
        Entry::new(IconAll::SquareTerminal, "新建代码会话", PaletteCmd::NewCode)
            .desc("有工作目录、全套工具和权限"),
        Entry::new(
            IconAll::PanelLeft,
            if app.sidebar_open { "收起侧栏" } else { "展开侧栏" },
            PaletteCmd::ToggleSidebar,
        )
        .key(TOGGLE_SIDEBAR_KEY),
        Entry::new(IconAll::FolderOpen, "切换工作目录…", PaletteCmd::PickWorkspace),
    ];
    // 「添加项目」只在代码空间按项目分组时出现（按时间分组没有项目组，侧栏也没有这个入口）
    if app.sidebar_by_project() {
        actions.push(
            Entry::new(IconAll::FolderPlus, "添加项目…", PaletteCmd::AddProject)
                .desc("选一个目录登记成项目：没有会话也常驻侧栏"),
        );
    }
    actions.push(
        Entry::new(IconAll::GitBranch, "在新 worktree 中开始", PaletteCmd::Worktree)
            .desc("从当前分支的最新提交开始，未提交的改动不会带过去"),
    );
    actions.extend([
        Entry::new(IconAll::Settings, "打开设置", PaletteCmd::OpenSettings),
        Entry::new(IconAll::FolderTree, "文件树与源码预览", PaletteCmd::Files).key(FILES_KEY),
        Entry::new(IconAll::FileDiff, "逐文件改动", PaletteCmd::Changes).key(CHANGES_KEY),
        Entry::new(IconAll::ListTodo, "查看会话计划", PaletteCmd::Plan)
            .desc("把待办从对话里抽出来单独看"),
        Entry::new(IconAll::GitBranch, "查看子代理", PaletteCmd::Subagent)
            .desc("正在跑的子任务一览"),
        Entry::new(IconAll::MessageSquare, "侧问主会话", PaletteCmd::SideChat)
            .key(SIDE_CHAT_KEY)
            .desc("不写入主线，关闭即清除"),
        Entry::new(IconAll::Globe, "打开浏览器", PaletteCmd::Browser)
            .key(BROWSER_KEY)
            .desc("WebView2 内嵌在面板里"),
        Entry::new(IconAll::Terminal, "打开终端", PaletteCmd::Terminal)
            .key(TERMINAL_KEY)
            .desc("落在当前会话的目录里"),
        Entry::new(IconAll::LayoutDashboard, "重置工作区布局", PaletteCmd::ResetLayout)
            .desc("对话回到中间，文件 / 改动回到右侧"),
        Entry::new(IconAll::ChartColumn, "查看用量", PaletteCmd::Usage),
        Entry::new(IconAll::FolderOpen, "打开用量网关日志", PaletteCmd::GatewayLogs)
            .desc("每个请求一行的 JSONL"),
        Entry::new(IconAll::Keyboard, "键盘快捷键", PaletteCmd::Shortcuts).key(SHORTCUTS_KEY),
    ]);
    if managed {
        actions.retain(|e| {
            !matches!(
                e.cmd,
                PaletteCmd::PickWorkspace
                    | PaletteCmd::AddProject
                    | PaletteCmd::Worktree
                    | PaletteCmd::SideChat
            )
        });
    }
    if s.has_user_message() {
        actions.push(Entry::new(IconAll::Share, "导出为 Markdown", PaletteCmd::Export));
        // 聊天没有工作目录：把它接进某个项目的 Code 会话（顶栏 `⋯` 里也有这一项）
        if s.is_chat() {
            actions.push(
                Entry::new(IconAll::FolderOpen, "在项目里继续…", PaletteCmd::ContinueInProject)
                    .desc("复制这段聊天到选定项目的代码会话"),
            );
        }
        if !managed {
            actions.push(
                Entry::new(IconAll::ListCollapse, "压缩上下文", PaletteCmd::Compact)
                    .desc("把较早的对话换成摘要"),
            );
        }
    }

    // 切空间：两个都列出来，当前那个打勾（点了只回去，不新建）
    let space_now = app.space();
    let mut spaces: Vec<Entry> = [Space::Chat, Space::Code]
        .into_iter()
        .map(|space| {
            Entry::new(
                if space == Space::Chat { IconAll::MessageSquare } else { IconAll::SquareTerminal },
                format!("切到{}", space.label()),
                PaletteCmd::SwitchSpace(space),
            )
            .desc(if space == Space::Chat {
                "侧栏顶部「聊天 | 代码」的聊天那一格"
            } else {
                "侧栏顶部「聊天 | 代码」的代码那一格"
            })
            .checked(space == space_now)
        })
        .collect();
    // 会话命令在前，切空间接在后面（同一个「操作」组）
    actions.append(&mut spaces);

    // 会话按侧栏的显示顺序
    let sessions = app
        .session_groups()
        .into_iter()
        .flat_map(|g| g.members)
        .map(|i| {
            let session = &app.sessions[i];
            Entry::new(IconAll::MessageSquare, session.title.clone(), PaletteCmd::Session(i))
                .desc(project_label(&session.cwd))
                .checked(i == app.active && !app.settings_open)
        })
        .collect();

    // 正文命中的消息：摘要做名字（含查询词，面板自己的过滤也留得住），会话名做说明。
    // 结果来自上一次（防抖后）的搜索，会话可能已经不在了、消息可能被回退掉了，跳过对不上的
    let messages = app
        .palette_hits
        .iter()
        .filter_map(|hit| {
            let session = app.sessions.get(hit.session)?;
            if hit.item >= session.transcript.len() {
                return None;
            }
            let icon = if hit.from_user { IconAll::User } else { IconAll::Sparkles };
            Some(
                Entry::new(icon, hit.snippet.clone(), PaletteCmd::Message(hit.session, hit.item))
                    .desc(session.title.clone())
                    .stacked(),
            )
        })
        .collect();

    // 磁盘上更早的会话里命中的消息（内存只恢复最近的一百个）
    let history = app
        .palette_history
        .iter()
        .map(|hit| {
            let icon = if hit.from_user { IconAll::User } else { IconAll::Sparkles };
            Entry::new(
                icon,
                hit.snippet.clone(),
                PaletteCmd::History(hit.session.clone(), hit.turn),
            )
            .desc(format!("历史 · {}", hit.title))
            .stacked()
        })
        .collect();

    let views = ViewMode::ALL
        .into_iter()
        .map(|m| {
            Entry::new(m.icon(), format!("视图：{}", m.label()), PaletteCmd::View(m))
                .desc(m.desc())
                .checked(m == app.settings.view_mode)
        })
        .collect();

    let themes = ThemeChoice::ALL
        .into_iter()
        .map(|t| {
            Entry::new(IconAll::Palette, format!("配色：{}", t.label()), PaletteCmd::Theme(t))
                .desc(t.desc())
                .checked(t == app.settings.theme)
        })
        .collect();

    let code_themes = CodeThemeChoice::ALL
        .into_iter()
        .map(|c| {
            Entry::new(
                IconAll::CodeXml,
                format!("代码配色：{}", c.label()),
                PaletteCmd::CodeTheme(c),
            )
            .desc(c.desc())
            .checked(c == app.settings.code_theme)
        })
        .collect();

    let modes = if managed {
        Vec::new()
    } else {
        s.modes
            .iter()
            .enumerate()
            .map(|(i, m)| {
                Entry::new(m.icon, m.name.clone(), PaletteCmd::Mode(i))
                    .desc(m.desc.clone())
                    .checked(i == s.permission_mode)
            })
            .collect()
    };

    // 只有自研内核能在这里换模型（别的内核由 agent 自己决定）；所有来源的模型都列
    let models = if s.kernel == KernelChoice::Builtin && !managed {
        let (profile, current) = app.composer_model(s);
        app.settings
            .builtin
            .menu_flat()
            .into_iter()
            .map(|(pi, m)| {
                let checked =
                    std::ptr::eq(profile, &app.settings.builtin.profiles[pi]) && current == m;
                Entry::new(IconAll::Cpu, m.clone(), PaletteCmd::Model(pi, m))
                    .mono()
                    .checked(checked)
            })
            .collect()
    } else {
        Vec::new()
    };

    [
        ("操作", actions),
        ("会话", sessions),
        ("消息", messages),
        ("历史", history),
        ("视图", views),
        ("配色", themes),
        ("代码配色", code_themes),
        ("权限模式", modes),
        ("模型", models),
    ]
    .into_iter()
    .filter(|(_, entries)| !entries.is_empty())
    .collect()
}

impl ChatApp {
    /// 打开命令面板（已有对话框开着时不叠第二个）。
    pub(crate) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let state = cx.new(|cx| CommandState::new(window, cx));
        let app = cx.entity();
        self.reset_palette_search();
        let palette = state.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let groups = palette_groups(app.read(cx));
            let mut command = Command::new(&palette)
                .placeholder("搜索命令、会话、消息、模型…")
                .bordered(false)
                .empty(|_, _, _| {
                    div()
                        .py_6()
                        .text_center()
                        .text_size(TEXT_SMALL)
                        .text_color(rgb(INK_SOFT))
                        .child("没有匹配的命令")
                });
            for (title, entries) in &groups {
                command = command.group(
                    CommandGroup::new().label(*title).items(entries.iter().map(Entry::item)),
                );
            }
            // 只有分组时 IndexPath 的 section 就是组序号、row 是组内序号
            let cmds: Rc<Vec<Vec<PaletteCmd>>> = Rc::new(
                groups
                    .into_iter()
                    .map(|(_, entries)| entries.into_iter().map(|e| e.cmd).collect())
                    .collect(),
            );
            // 查询变了才按正文重搜（防抖后搜，结果存在 ChatApp 上，面板重画时读）
            let searcher = app.clone();
            command = command.on_query(move |query, _, cx| {
                searcher.update(cx, |this, cx| this.search_palette(query, cx));
            });
            let app = app.clone();
            command = command.on_confirm(move |ix, window, cx| {
                let Some(cmd) = cmds.get(ix.section).and_then(|g| g.get(ix.row)).cloned() else {
                    return;
                };
                window.close_dialog(cx);
                app.update(cx, |this, cx| this.run_palette(cmd, window, cx));
            });
            dialog.w(PALETTE_W.to_pixels(root_font_size())).close_button(false).p_1().child(command)
        });
        state.update(cx, |state, cx| state.focus(window, cx));
    }

    fn run_palette(&mut self, cmd: PaletteCmd, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            PaletteCmd::NewSession => {
                self.settings_open = false;
                self.add_session(cx);
            }
            PaletteCmd::NewChat => {
                self.settings_open = false;
                self.new_in_space(Space::Chat, cx);
            }
            PaletteCmd::NewCode => {
                self.settings_open = false;
                self.new_in_space(Space::Code, cx);
            }
            PaletteCmd::SwitchSpace(space) => {
                self.settings_open = false;
                self.switch_space(space, cx);
            }
            PaletteCmd::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            PaletteCmd::PickWorkspace => self.pick_workspace(cx),
            PaletteCmd::AddProject => self.pick_and_add_project(window, cx),
            PaletteCmd::Worktree => {
                // 空会话就在当前目录里建；已经有对话的先开一个空会话再建
                self.settings_open = false;
                if self.session().has_user_message() || self.session().busy {
                    self.add_session(cx);
                }
                self.start_in_worktree(cx);
            }
            PaletteCmd::OpenSettings => self.open_settings(window, cx),
            PaletteCmd::Files => self.toggle_right_panel(RightTab::Files, window, cx),
            PaletteCmd::Changes => self.toggle_right_panel(RightTab::Changes, window, cx),
            PaletteCmd::Plan => self.open_pane(crate::app::pane::PaneKind::Plan, window, cx),
            PaletteCmd::Subagent => {
                self.open_pane(crate::app::pane::PaneKind::Subagent, window, cx)
            }
            PaletteCmd::SideChat => self.open_side_chat(window, cx),
            PaletteCmd::Terminal => self.open_terminal(window, cx),
            PaletteCmd::Browser => self.open_browser(window, cx),
            PaletteCmd::ResetLayout => self.reset_workspace_layout(window, cx),
            PaletteCmd::Usage => self.open_usage(window, cx),
            PaletteCmd::GatewayLogs => self.open_gateway_dir(cx),
            // 面板的对话框刚关，同一帧里还算开着：等下一帧再开速查
            PaletteCmd::Shortcuts => {
                cx.defer_in(window, |this, window, cx| this.open_shortcuts(window, cx));
            }
            PaletteCmd::Export => self.share_session(window, cx),
            PaletteCmd::ContinueInProject => self.continue_in_project(window, cx),
            PaletteCmd::Compact => self.compact_session(cx),
            PaletteCmd::Session(i) => {
                self.settings_open = false;
                self.activate_session(i, cx);
            }
            PaletteCmd::Message(i, item) => self.reveal_message(i, item, cx),
            PaletteCmd::History(session, turn) => {
                if let Some(hit) = self
                    .palette_history
                    .iter()
                    .find(|h| h.session == session && h.turn == turn)
                    .cloned()
                {
                    self.reveal_history_hit(&hit, cx);
                }
            }
            PaletteCmd::View(mode) => self.set_view_mode(mode, cx),
            PaletteCmd::Theme(theme) => self.set_theme(theme, cx),
            PaletteCmd::CodeTheme(code_theme) => self.set_code_theme(code_theme, cx),
            PaletteCmd::Mode(i) => self.choose_mode(i, cx),
            PaletteCmd::Model(pi, model) => self.choose_model_from(pi, model, cx),
        }
        self.restore_focus(window, cx);
        cx.notify();
    }
}
