//! 概览 Pane：右侧检视区默认首页，由一组按需生长的独立圆角矩形卡片组成：
//!
//! 1. **常驻概览卡**：当前分支 + 文件改动汇总（点进 `改动`）+ 上下文用量（点进 `用量`）；
//! 2. **计划卡**（仅本会话有计划时出现）：步骤清单，点标题进独立 `计划` Pane；
//! 3. **Outputs 卡**（仅本会话有改动文件时出现）：改过的文件清单，点任一行直达该文件 Diff；
//! 4. **子代理卡**（有活跃子代理时出现）：点任一行看详情；
//! 5. **MCP 连接卡**：已配置的 MCP 服务器与实时连接状态，点进设置页「MCP」管理；
//! 6. **Skills 卡**：已启用插件与当前内核提供的 Skills / 斜杠指令，点开预览或填入输入框。

use super::subagent_pane::{needs_monster_animation, sidebar_subagents, subagent_monster_avatar};
use super::{ClaudesktopPane, PaneKind};
use crate::app::hub::HubEvent;
use crate::app::menu::diff_stat;
use crate::app::{ChatApp, motion, sidebar_cards};
use crate::theme::rgb;
use crate::theme::*;
use gpui_base::dock::{Panel, PanelEvent, PanelState};
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

const OVERVIEW_SCOPE: &str = "overview";
const MONSTER_FRAME_INTERVAL: Duration = Duration::from_millis(280);

pub(crate) struct OverviewPane {
    app: WeakEntity<ChatApp>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    monster_tick: u64,
    monster_timer: Option<Task<()>>,
}

impl OverviewPane {
    pub(crate) fn new(app: WeakEntity<ChatApp>, cx: &mut Context<Self>) -> Self {
        super::follow_hub(app.clone(), cx);
        Self {
            app,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            monster_tick: 0,
            monster_timer: None,
        }
    }

    fn sync_monster_timer(&mut self, animating: bool, cx: &mut Context<Self>) {
        if !animating {
            self.monster_timer = None;
            return;
        }
        if self.monster_timer.is_some() {
            return;
        }
        self.monster_timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MONSTER_FRAME_INTERVAL).await;
                let ok = this
                    .update(cx, |pane, cx| {
                        pane.monster_tick = pane.monster_tick.wrapping_add(1);
                        cx.notify();
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        }));
    }
}

impl ClaudesktopPane for OverviewPane {
    fn pane_kind(&self) -> PaneKind {
        PaneKind::Overview
    }

    fn icon(&self, _cx: &App) -> IconAll {
        IconAll::LayoutDashboard
    }

    fn session_token(&self, cx: &App) -> Option<u64> {
        self.app.upgrade().map(|app| app.read(cx).session().token)
    }

    fn badge(&self, cx: &App) -> Option<SharedString> {
        let app = self.app.upgrade()?;
        let count = app.read(cx).right_panel.changed_count;
        (count > 0).then(|| SharedString::from(count.to_string()))
    }
}

impl Panel for OverviewPane {
    fn panel_name(&self) -> &'static str {
        PaneKind::Overview.panel_name()
    }

    fn dump(&self, _cx: &App) -> PanelState {
        super::pane_state(PaneKind::Overview, serde_json::json!({ "kind": "overview" }))
    }
}

impl EventEmitter<PanelEvent> for OverviewPane {}

impl Focusable for OverviewPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for OverviewPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(app) = self.app.upgrade() else {
            self.sync_monster_timer(false, cx);
            return div().size_full().into_any_element();
        };
        let tick = self.monster_tick;
        let (element, animating) =
            app.update(cx, |app, cx| app.render_overview_tab(&self.scroll, tick, window, cx));
        self.sync_monster_timer(animating, cx);
        element
    }
}

/// 一张独立圆角矩形卡片的外壳：纸卡底 + 1px 细边 + 贴地阴影，浮在工作区画布上。
fn card_box() -> Stateful<Div> {
    sidebar_cards::card().v_flex().shadow(raised_shadow()).p_3().gap_2()
}

fn sidebar_icon(id: &str) -> Icon {
    crate::assets::sidebar_icon_path(id)
        .map(|path| Icon::empty().path(path))
        .unwrap_or_else(|| Icon::new(IconAll::Square))
}

/// 卡片内可点行：悬停高亮 + 右侧 chevron。
fn card_action_row(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .h_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .mx(px(-8.))
        .rounded_md()
        .cursor_pointer()
        .hover(|d| d.bg(rgb(HOVER)))
}

impl ChatApp {
    fn notify_overview_layout(&self, cx: &mut Context<Self>) {
        self.hub.update(cx, |_, cx| cx.emit(HubEvent::OverviewLayoutChanged));
    }

    fn move_overview_card(
        &mut self,
        visible: &[&str],
        source: &str,
        target: &str,
        cx: &mut Context<Self>,
    ) {
        let mut keys: Vec<_> = visible.iter().map(|key| key.to_string()).collect();
        if !sidebar_cards::move_card(&mut keys, source, target) {
            return;
        }
        self.save_ui_pref(
            |settings| {
                let order = settings.sidebar_group_order.entry(OVERVIEW_SCOPE.into()).or_default();
                *order = sidebar_cards::merge_order(order, &keys);
            },
            cx,
        );
        self.overview_order_revision = self.overview_order_revision.wrapping_add(1);
        self.notify_overview_layout(cx);
    }

    fn overview_rows(
        &self,
        key: &'static str,
        count: usize,
        rows: impl Fn(Range<usize>, &Context<Self>) -> Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let preview = count.min(sidebar_cards::PREVIEW_ROWS);
        let list = v_flex().child(rows(0..preview, cx));
        if preview == count {
            return list;
        }
        let expanded = self.overview_expanded.contains(key);
        let id = ElementId::from((ElementId::from("overview-overflow"), key));
        let progress = motion::reveal_progress(id.clone(), expanded, window, cx);
        list.when(progress > 0., |list| {
            list.child(motion::Reveal::new(id, progress, rows(preview..count, cx)))
        })
        .child(
            sidebar_cards::more_button(count - preview, expanded).mx(px(-8.)).on_click(
                cx.listener(move |this, _, _, cx| {
                    if !this.overview_expanded.remove(key) {
                        this.overview_expanded.insert(key);
                    }
                    this.notify_overview_layout(cx);
                }),
            ),
        )
    }

    /// 概览 Pane 正文：按条件纵向堆叠多张独立圆角矩形卡片。
    pub(crate) fn render_overview_tab(
        &mut self,
        scroll: &ScrollHandle,
        monster_tick: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, bool) {
        let s = self.session();
        let origin = (s.token, s.diff_epoch);
        let cwd = s.cwd.clone();
        let head_icon = if s.worktree.is_some() || s.git_branch.is_some() || s.git_detached {
            "branch"
        } else if s.task {
            "task"
        } else {
            "workspace"
        };
        let branch: SharedString = if let Some(wt) = s.worktree.as_ref() {
            wt.branch.clone().into()
        } else if let Some(b) = s.git_branch.as_ref() {
            b.clone()
        } else if s.git_detached {
            "HEAD".into()
        } else if s.task {
            "任务".into()
        } else {
            crate::app::project_label(s.group_dir())
        };

        let changed_count = self.right_panel.changed_count;
        let turn_changes = self.right_panel.turn_changes.clone();
        let (total_added, total_removed) =
            turn_changes.iter().fold((0u32, 0u32), |(a, r), f| (a + f.added, r + f.removed));
        let gauge = self.context_gauge();
        let cost = s.context_cost.clone();

        // ---------- 卡 1：分支 + 文件改动汇总 + 上下文用量 ----------
        let branch_row = div()
            .h_flex()
            .items_center()
            .gap_2()
            .pb_1()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(sidebar_icon(head_icon).size_4().flex_shrink_0().text_color(rgb(INK_SOFT)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_family(MONO)
                    .text_size(TEXT_SMALL)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(INK))
                    .child(branch),
            );

        let diff_summary_label: SharedString = if changed_count > 0 {
            format!("{changed_count} 个文件改动").into()
        } else {
            "暂无文件改动".into()
        };
        let diff_row = card_action_row("overview-diff-summary")
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        sidebar_icon("outputs")
                            .size_3p5()
                            .flex_shrink_0()
                            .text_color(rgb(INK_SOFT)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(TEXT_SMALL)
                            .text_color(rgb(if changed_count > 0 { INK } else { INK_SOFT }))
                            .child(diff_summary_label),
                    ),
            )
            .when(changed_count > 0, |d| d.child(diff_stat(total_added, total_removed)))
            .child(Icon::new(IconAll::ChevronRight).size_3().text_color(rgb(INK_FAINT)))
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_pane(PaneKind::Diff, window, cx);
            }));

        let fill_pct = gauge.as_ref().and_then(|g| g.percent).map(|p| p.min(100) as f32 / 100.);
        let fill_color = match gauge.as_ref().and_then(|g| g.percent) {
            Some(p) if p >= 90 => RED,
            Some(p) if p >= 70 => CORAL_DEEP,
            _ => CORAL,
        };
        let usage_text: SharedString = match &gauge {
            Some(g) => match g.window {
                Some(w) => format!(
                    "{} · {}/{}",
                    g.label,
                    crate::usage::short_tokens(g.used),
                    crate::usage::short_tokens(w),
                )
                .into(),
                None => format!("{} token", crate::usage::short_tokens(g.used)).into(),
            },
            None => "尚无用量".into(),
        };
        let usage_row = card_action_row("overview-usage-row")
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .when_some(fill_pct, |d, pct| {
                        d.child(
                            div()
                                .w(rems(3.75))
                                .h(px(4.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(rgb(LINE))
                                .overflow_hidden()
                                .child(div().h_full().w(rems(3.75 * pct)).bg(rgb(fill_color))),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(TEXT_SMALL)
                            .text_color(rgb(if gauge.is_some() { INK } else { INK_FAINT }))
                            .font_features(tabular_nums())
                            .child(usage_text),
                    ),
            )
            .when_some(cost, |d, cost| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_size(TEXT_META)
                        .text_color(rgb(INK_SOFT))
                        .font_features(tabular_nums())
                        .child(format!("{:.3} {}", cost.amount, cost.currency)),
                )
            })
            .child(Icon::new(IconAll::ChevronRight).size_3().text_color(rgb(INK_FAINT)))
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_usage(window, cx);
            }));

        let summary_card = card_box().child(branch_row).child(diff_row).child(usage_row);

        // ---------- 卡 2：计划卡（有计划才长出来） ----------
        let plan_rows = self.plan_rows();
        let plan_card = (!plan_rows.is_empty()).then(|| {
            let (done, total, _) = crate::model::plan_progress(&plan_rows);
            let head = card_action_row("overview-plan-card")
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(TEXT_SMALL)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(INK))
                        .child(
                            sidebar_icon("plan").size_4().flex_shrink_0().text_color(rgb(INK_SOFT)),
                        )
                        .child("计划"),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .text_size(TEXT_META)
                        .text_color(rgb(INK_SOFT))
                        .font_features(tabular_nums())
                        .child(format!("{done}/{total}"))
                        .child(
                            Icon::new(IconAll::ChevronRight).size_3().text_color(rgb(INK_FAINT)),
                        ),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_pane(PaneKind::Plan, window, cx);
                }));
            card_box().child(head).child(self.overview_rows(
                "plan",
                plan_rows.len(),
                |range, _| Self::render_plan_rows(&plan_rows[range]),
                window,
                cx,
            ))
        });

        // ---------- 卡 3：Outputs / 本轮已改文件卡（改过文件才长出来，点哪行跳哪个 Diff） ----------
        let outputs_card = (!turn_changes.is_empty()).then(|| {
            let head = card_action_row("overview-outputs-card")
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(TEXT_SMALL)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(INK))
                        .child(
                            sidebar_icon("outputs")
                                .size_4()
                                .flex_shrink_0()
                                .text_color(rgb(INK_SOFT)),
                        )
                        .child("Outputs"),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .text_size(TEXT_META)
                        .text_color(rgb(INK_SOFT))
                        .font_features(tabular_nums())
                        .child(turn_changes.len().to_string())
                        .child(
                            Icon::new(IconAll::ChevronRight).size_3().text_color(rgb(INK_FAINT)),
                        ),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_pane(PaneKind::Diff, window, cx);
                }));
            let list = self.overview_rows(
                "outputs",
                turn_changes.len(),
                |range, cx| {
                    let mut list = div().v_flex().gap_0p5();
                    for ix in range {
                        let file = &turn_changes[ix];
                        let path = claudesktop_core::review::display_path(&file.path, Some(&cwd));
                        let location = file.location;
                        let row = card_action_row(("overview-output-file", ix))
                            .child(
                                div()
                                    .h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Icon::new(if file.created {
                                            IconAll::FilePlus
                                        } else {
                                            IconAll::FileText
                                        })
                                        .size_3p5()
                                        .text_color(rgb(INK_SOFT)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .font_family(MONO)
                                            .text_size(TEXT_META)
                                            .text_color(rgb(INK))
                                            .child(path),
                                    ),
                            )
                            .child(diff_stat(file.added, file.removed))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let s = this.session();
                                if (s.token, s.diff_epoch) == origin {
                                    this.open_right_diff(location, window, cx);
                                }
                            }));
                        list = list.child(row);
                    }
                    list
                },
                window,
                cx,
            );
            card_box().child(head).child(list)
        });

        // ---------- 卡 4：子代理 ----------
        let subagents = sidebar_subagents(s, window, cx);
        let monster_animating =
            !motion::reduced() && subagents.iter().any(|row| needs_monster_animation(row.status));
        let agent_commands: Vec<String> =
            s.available_commands.iter().map(|c| c.name.clone()).collect();
        let subagent_card = (!subagents.is_empty()).then(|| {
            let active = subagents.iter().filter(|row| row.status.is_active()).count();
            let head = card_action_row("overview-subagent-card")
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(TEXT_SMALL)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(INK))
                        .child(
                            sidebar_icon("subagent")
                                .size_4()
                                .flex_shrink_0()
                                .text_color(rgb(INK_SOFT)),
                        )
                        .child("子代理"),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .text_size(TEXT_META)
                        .text_color(rgb(INK_SOFT))
                        .font_features(tabular_nums())
                        .when(active > 0, |d| d.child(active.to_string()))
                        .child(
                            Icon::new(IconAll::ChevronRight).size_3().text_color(rgb(INK_FAINT)),
                        ),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_pane(PaneKind::Subagent, window, cx);
                }));
            let list = self.overview_rows(
                "subagent",
                subagents.len(),
                |range, cx| {
                    let mut list = div().v_flex().gap_0p5();
                    for ix in range {
                        let entry = &subagents[ix];
                        let task = entry.id.to_owned();
                        let id = ElementId::Name(
                            format!("overview-subagent-row-{}-{task}", s.token).into(),
                        );
                        let title = if !entry.run.prompt.is_empty() {
                            entry.run.prompt.clone()
                        } else if !entry.card.arg.is_empty() {
                            entry.card.arg.clone()
                        } else {
                            "子代理".into()
                        };
                        let tokens = crate::app::subagent_view::task_token_meta(
                            entry.run,
                            entry.status.is_active(),
                        );
                        let tip = match tokens {
                            Some((label, _)) => {
                                format!("{title}\n{} · {label}", entry.status.label())
                            }
                            None => format!("{title}\n{}", entry.status.label()),
                        };
                        let row = card_action_row(id)
                            .opacity(entry.opacity)
                            .tooltip(move |window, cx| {
                                super::super::chat::text_tip(&tip, window, cx)
                            })
                            .child(
                                div()
                                    .h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_2()
                                    .child(subagent_monster_avatar(
                                        entry.species,
                                        entry.status,
                                        monster_tick,
                                        entry.phase,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_size(TEXT_META)
                                            .child(title),
                                    ),
                            )
                            .child(
                                Icon::new(IconAll::ChevronRight)
                                    .size_3()
                                    .text_color(rgb(INK_FAINT)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_task(task.clone(), cx);
                            }));
                        list = list.child(row);
                    }
                    list
                },
                window,
                cx,
            );
            card_box().child(head).child(list)
        });

        // ---------- 卡 5：MCP 连接卡 ----------
        let (mcp_running, mcp_servers) = self.mcp_servers_snapshot();
        let mcp_badge: (SharedString, crate::theme::Color) = if mcp_servers.is_empty() {
            ("未配置".into(), INK_FAINT)
        } else if mcp_running {
            let ready = mcp_servers
                .iter()
                .filter(|srv| matches!(srv.state, claudesktop_core::McpState::Ready))
                .count();
            let enabled = mcp_servers
                .iter()
                .filter(|srv| !matches!(srv.state, claudesktop_core::McpState::Disabled))
                .count();
            let text = if enabled == 0 {
                mcp_servers.len().to_string()
            } else {
                format!("{ready}/{enabled}")
            };
            (text.into(), INK_SOFT)
        } else {
            (mcp_servers.len().to_string().into(), INK_SOFT)
        };
        let mcp_head = card_action_row("overview-mcp-card")
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(TEXT_SMALL)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(INK))
                    .child(sidebar_icon("mcp").size_4().flex_shrink_0().text_color(rgb(INK_SOFT)))
                    .child("MCP"),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .text_size(TEXT_META)
                    .text_color(rgb(mcp_badge.1))
                    .font_features(tabular_nums())
                    .child(mcp_badge.0)
                    .child(Icon::new(IconAll::ChevronRight).size_3().text_color(rgb(INK_FAINT))),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_settings_at(crate::app::settings_view::MCP_TAB, window, cx);
            }));
        let mcp_card = if mcp_servers.is_empty() {
            card_box().child(mcp_head)
        } else {
            let list = self.overview_rows(
                "mcp",
                mcp_servers.len(),
                |range, cx| {
                    let mut list = div().v_flex().gap_0p5();
                    for ix in range {
                        let srv = &mcp_servers[ix];
                        let disabled = matches!(srv.state, claudesktop_core::McpState::Disabled);
                        let failed = matches!(srv.state, claudesktop_core::McpState::Failed(_));
                        let dot = match &srv.state {
                            claudesktop_core::McpState::Ready => GREEN,
                            claudesktop_core::McpState::Failed(_) => RED,
                            claudesktop_core::McpState::Reconnecting(_)
                            | claudesktop_core::McpState::NeedsAuth { .. } => CORAL,
                            claudesktop_core::McpState::Idle
                            | claudesktop_core::McpState::Connecting
                            | claudesktop_core::McpState::Disabled => INK_FAINT,
                        };
                        let state_text: SharedString = match &srv.state {
                            claudesktop_core::McpState::Ready => {
                                format!("{} 工具", srv.tools).into()
                            }
                            claudesktop_core::McpState::Idle => "按需".into(),
                            claudesktop_core::McpState::Connecting if !mcp_running => {
                                "未连接".into()
                            }
                            claudesktop_core::McpState::Connecting => "连接中".into(),
                            claudesktop_core::McpState::Reconnecting(_) => "重连中".into(),
                            claudesktop_core::McpState::NeedsAuth { .. } => "需登录".into(),
                            claudesktop_core::McpState::Failed(_) => "未连上".into(),
                            claudesktop_core::McpState::Disabled => "已停用".into(),
                        };
                        let row = card_action_row(("overview-mcp-row", ix))
                            .child(
                                div()
                                    .h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(rgb(dot)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .font_family(MONO)
                                            .text_size(TEXT_META)
                                            .text_color(rgb(if disabled { INK_FAINT } else { INK }))
                                            .child(srv.name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(TEXT_META)
                                    .text_color(rgb(if failed { RED } else { INK_SOFT }))
                                    .font_features(tabular_nums())
                                    .child(state_text),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings_at(
                                    crate::app::settings_view::MCP_TAB,
                                    window,
                                    cx,
                                );
                            }));
                        list = list.child(row);
                    }
                    list
                },
                window,
                cx,
            );
            card_box().child(mcp_head).child(list)
        };

        // ---------- 卡 6：Skills 卡 ----------
        #[derive(Clone)]
        enum SkillEntry {
            Plugin { name: String, plugin: String, path: std::path::PathBuf },
            Agent { name: String },
        }
        let mut skills = Vec::new();
        for plugin in self.enabled_plugins() {
            for skill in plugin.skills {
                skills.push(SkillEntry::Plugin {
                    name: skill.name,
                    plugin: plugin.name.clone(),
                    path: skill.path,
                });
            }
        }
        for name in agent_commands {
            skills.push(SkillEntry::Agent { name });
        }
        let skills_badge: (SharedString, crate::theme::Color) = if skills.is_empty() {
            ("未启用".into(), INK_FAINT)
        } else {
            (skills.len().to_string().into(), INK_SOFT)
        };
        let skills_head = card_action_row("overview-skills-card")
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(TEXT_SMALL)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(INK))
                    .child(
                        sidebar_icon("skills").size_4().flex_shrink_0().text_color(rgb(INK_SOFT)),
                    )
                    .child("Skills"),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .text_size(TEXT_META)
                    .text_color(rgb(skills_badge.1))
                    .font_features(tabular_nums())
                    .child(skills_badge.0)
                    .child(Icon::new(IconAll::ChevronRight).size_3().text_color(rgb(INK_FAINT))),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_settings_at(crate::app::settings_view::PLUGINS_TAB, window, cx);
            }));
        let skills_card = if skills.is_empty() {
            card_box().child(skills_head)
        } else {
            let list = self.overview_rows(
                "skills",
                skills.len(),
                |range, cx| {
                    let mut list = div().v_flex().gap_0p5();
                    for ix in range {
                        let entry = skills[ix].clone();
                        let row = match entry {
                            SkillEntry::Plugin { name, plugin, path } => {
                                card_action_row(("overview-skill-row", ix))
                                    .child(
                                        div()
                                            .h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                sidebar_icon("skill-item")
                                                    .size_3()
                                                    .flex_shrink_0()
                                                    .text_color(rgb(INK_SOFT)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .font_family(MONO)
                                                    .text_size(TEXT_META)
                                                    .text_color(rgb(INK))
                                                    .child(name),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .max_w(rems(6.))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_size(TEXT_META)
                                            .text_color(rgb(INK_FAINT))
                                            .child(plugin),
                                    )
                                    .child(
                                        Icon::new(IconAll::ChevronRight)
                                            .size_3()
                                            .text_color(rgb(INK_FAINT)),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_right_file(path.clone(), window, cx);
                                    }))
                            }
                            SkillEntry::Agent { name } => {
                                card_action_row(("overview-skill-row", ix))
                                    .child(
                                        div()
                                            .h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                sidebar_icon("skill-cmd")
                                                    .size_3p5()
                                                    .flex_shrink_0()
                                                    .text_color(rgb(INK_SOFT)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .font_family(MONO)
                                                    .text_size(TEXT_META)
                                                    .text_color(rgb(INK))
                                                    .child(format!("/{name}")),
                                            ),
                                    )
                                    .child(
                                        Icon::new(IconAll::ChevronRight)
                                            .size_3()
                                            .text_color(rgb(INK_FAINT)),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.settings_open = false;
                                        let text = format!("/{name} ");
                                        let col = text.chars().count() as u32;
                                        this.input.update(cx, |state, cx| {
                                            state.set_value(text, window, cx);
                                            state.set_cursor_position(
                                                gpui_kit::component::input::Position::new(0, col),
                                                window,
                                                cx,
                                            );
                                        });
                                        this.focus_input(window, cx);
                                        cx.notify();
                                    }))
                            }
                        };
                        list = list.child(row);
                    }
                    list
                },
                window,
                cx,
            );
            card_box().child(skills_head).child(list)
        };

        let tool_chip = |kind: PaneKind| {
            div()
                .id(ElementId::Name(format!("overview-quick-{}", kind.panel_name()).into()))
                .h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded_lg()
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(CARD))
                .cursor_pointer()
                .text_size(TEXT_META)
                .text_color(rgb(INK_SOFT))
                .hover(|d| d.bg(rgb(HOVER)).text_color(rgb(INK)))
                .child(Icon::new(kind.icon()).size_3p5())
                .child(kind.title())
        };
        let quick_row = div()
            .h_flex()
            .flex_wrap()
            .gap_1p5()
            .child(tool_chip(PaneKind::Files).on_click(cx.listener(|this, _, window, cx| {
                this.open_pane(PaneKind::Files, window, cx);
            })))
            .child(tool_chip(PaneKind::Browser).on_click(cx.listener(|this, _, window, cx| {
                this.open_browser(window, cx);
            })))
            .child(tool_chip(PaneKind::Terminal).on_click(cx.listener(|this, _, window, cx| {
                this.open_terminal(window, cx);
            })))
            .child(tool_chip(PaneKind::SideChat).on_click(cx.listener(|this, _, window, cx| {
                this.open_side_chat(window, cx);
            })));

        let mut cards: Vec<_> = [
            ("summary", "会话概览", Some(summary_card)),
            ("plan", "计划", plan_card),
            ("outputs", "Outputs", outputs_card),
            ("subagent", "子代理", subagent_card),
            ("mcp", "MCP", Some(mcp_card)),
            ("skills", "Skills", Some(skills_card)),
        ]
        .into_iter()
        .filter_map(|(key, name, card)| card.map(|card| (key, name, card)))
        .collect();
        if let Some(order) = self.settings.sidebar_group_order.get(OVERVIEW_SCOPE) {
            cards.sort_by_key(|(key, _, _)| {
                order.iter().position(|saved| saved == key).unwrap_or(usize::MAX)
            });
        }
        let visible: Rc<[&str]> = cards.iter().map(|(key, _, _)| *key).collect();
        let mut stack = v_flex().gap_2p5().pb_3();
        for (index, (key, name, card)) in cards.into_iter().enumerate() {
            // 只有一张卡时排不出顺序，抓手和落点反馈都不挂
            let card = if visible.len() > 1 {
                let drag = sidebar_cards::CardDrag {
                    scope: OVERVIEW_SCOPE,
                    key: key.into(),
                    name: name.into(),
                };
                let order = visible.clone();
                let step_order = visible.clone();
                let drop_key = drag.key.clone();
                sidebar_cards::drop_target(
                    card,
                    &drag,
                    cx.listener(move |this, source: &sidebar_cards::CardDrag, _, cx| {
                        this.move_overview_card(&order, &source.key, &drop_key, cx);
                    }),
                )
                .child(sidebar_cards::grip(
                    drag,
                    cx.listener(move |this, direction: &isize, _, cx| {
                        if let Some(target) =
                            index.checked_add_signed(*direction).and_then(|i| step_order.get(i))
                        {
                            this.move_overview_card(&step_order, key, target, cx);
                            cx.stop_propagation();
                        }
                    }),
                ))
            } else {
                card
            };
            stack = stack.child(motion::ReorderSlide::new(
                (ElementId::from("overview-card"), key),
                self.overview_order_revision,
                scroll.clone(),
                card,
            ));
        }

        (
            div()
                .id("overview-scroll")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .when(self.session().has_user_message(), |d| d.bg(rgb(PAPER)))
                .p_3()
                .v_flex()
                .child(stack)
                .child(quick_row)
                .into_any_element(),
            monster_animating,
        )
    }
}
