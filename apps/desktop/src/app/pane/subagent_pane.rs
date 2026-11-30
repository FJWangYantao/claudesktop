//! 当前会话的活跃子代理。历史结果从对话里的子任务卡片回看。

use super::{ClaudesktopPane, PaneKind};
use crate::app::subagent_view::{TaskStatus, task_token_meta};
use crate::app::{ChatApp, motion};
use crate::model::{ChatItem, ToolCard};
use crate::session::{Session, SubagentRun};
use crate::theme::rgb;
use crate::theme::*;
use gpui_base::dock::{Panel, PanelEvent, PanelState};
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::HashSet;
use std::time::Instant;

pub(super) struct SidebarSubagent<'a> {
    pub id: &'a str,
    pub card: &'a ToolCard,
    pub run: &'a SubagentRun,
    pub status: TaskStatus,
    pub opacity: f32,
}

pub(super) fn sidebar_subagents<'a>(
    session: &'a Session,
    window: &mut Window,
    cx: &App,
) -> Vec<SidebarSubagent<'a>> {
    let now = Instant::now();
    let exit_opacity = |run: &SubagentRun| {
        run.finished_at.and_then(|at| motion::exit_opacity(now.saturating_duration_since(at), cx))
    };
    if session.subagents.values().all(|run| run.outcome.is_some() && exit_opacity(run).is_none()) {
        return Vec::new();
    }
    let mut waiting = HashSet::new();
    let mut rows = Vec::new();
    let mut animating = false;
    for item in session.transcript.iter().rev() {
        match item {
            ChatItem::Permission { tool: Some(tool), resolved: None, .. } => {
                if let Some((id, _)) = tool.split_once('/') {
                    waiting.insert(id);
                }
            }
            ChatItem::Question { subagent: Some(id), answer: None, .. } => {
                waiting.insert(id.as_str());
            }
            ChatItem::Tool(card) if card.task => {
                let Some(id) = card.id.as_deref() else { continue };
                let Some(run) = session.subagents.get(id) else { continue };
                let mut status = TaskStatus::new(card, Some(run));
                if status == TaskStatus::Running && waiting.contains(id) {
                    status = TaskStatus::Waiting;
                }
                let opacity = if status.is_active() {
                    1.
                } else if let Some(opacity) = exit_opacity(run) {
                    animating = true;
                    opacity
                } else {
                    continue;
                };
                rows.push(SidebarSubagent { id, card, run, status, opacity });
            }
            _ => {}
        }
    }
    if animating {
        window.request_animation_frame();
    }
    rows
}

pub(super) fn sidebar_task_status(status: TaskStatus) -> Div {
    let icon = match status {
        TaskStatus::Running => motion::subagent_spinner().into_any_element(),
        TaskStatus::Waiting => motion::waiting_dot().into_any_element(),
        _ => {
            let (icon, color) = match status {
                TaskStatus::Completed => (IconAll::CircleCheck, GREEN),
                TaskStatus::Failed => (IconAll::CircleX, RED),
                TaskStatus::Cancelled => (IconAll::Square, INK_SOFT),
                _ => (IconAll::Circle, INK_FAINT),
            };
            Icon::new(icon).size_3().text_color(rgb(color)).into_any_element()
        }
    };
    div()
        .h_flex()
        .items_center()
        .gap_1()
        .flex_shrink_0()
        .text_size(TEXT_META)
        .text_color(rgb(if status == TaskStatus::Failed { RED } else { INK_SOFT }))
        .child(icon)
        .child(status.label())
}

pub(crate) struct SubagentPane {
    app: WeakEntity<ChatApp>,
    focus_handle: FocusHandle,
}

impl SubagentPane {
    pub(crate) fn new(app: WeakEntity<ChatApp>, cx: &mut Context<Self>) -> Self {
        super::follow_hub(app.clone(), cx);
        Self { app, focus_handle: cx.focus_handle() }
    }
}

impl ClaudesktopPane for SubagentPane {
    fn pane_kind(&self) -> PaneKind {
        PaneKind::Subagent
    }

    fn icon(&self, _cx: &App) -> IconAll {
        IconAll::GitBranch
    }

    fn session_token(&self, cx: &App) -> Option<u64> {
        self.app.upgrade().map(|app| app.read(cx).session().token)
    }

    /// Tab 上的 badge 只数活跃子代理。
    fn badge(&self, cx: &App) -> Option<SharedString> {
        let app = self.app.upgrade()?;
        let app = app.read(cx);
        let session = app.session();
        if session.subagents.values().all(|run| run.outcome.is_some()) {
            return None;
        }
        let count = session
            .transcript
            .iter()
            .filter(|item| {
                let ChatItem::Tool(card) = item else { return false };
                card.task
                    && card
                        .id
                        .as_deref()
                        .and_then(|id| session.subagents.get(id))
                        .is_some_and(|run| TaskStatus::new(card, Some(run)).is_active())
            })
            .count();
        (count > 0).then(|| SharedString::from(count.to_string()))
    }
}

impl Panel for SubagentPane {
    fn panel_name(&self) -> &'static str {
        PaneKind::Subagent.panel_name()
    }

    fn dump(&self, _cx: &App) -> PanelState {
        super::pane_state(PaneKind::Subagent, serde_json::json!({ "kind": "subagent" }))
    }
}

impl EventEmitter<PanelEvent> for SubagentPane {}

impl Focusable for SubagentPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SubagentPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(app) = self.app.upgrade() else {
            return div().size_full().into_any_element();
        };
        app.update(cx, |app, cx| app.render_subagent_tab(window, cx))
    }
}

impl ChatApp {
    /// 子代理 Pane 的正文：点一条在对话区打开它的过程。
    ///
    /// 详情页**不在这里画**：`content.rs` 已经在 `viewing_task` 有值时接管内容区了，
    /// 两处各画一份会共用 `task_view`、元素 id 也撞车（和审查页同一个坑）。
    pub(crate) fn render_subagent_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = self.session();
        let rows = sidebar_subagents(session, window, cx);
        if rows.is_empty() {
            return div()
                .size_full()
                .p_4()
                .text_size(TEXT_SMALL)
                .text_color(rgb(INK_SOFT))
                .child("当前没有活跃子代理")
                .into_any_element();
        }
        let rows = rows.into_iter().map(|SidebarSubagent { id, card, run, status, opacity }| {
            let task = id.to_owned();
            let id = ElementId::Name(format!("subagent-row-{}-{id}", session.token).into());
            let title = if card.arg.is_empty() { "子代理".into() } else { card.arg.clone() };
            let tokens = task_token_meta(run, status.is_active());
            div()
                .id(id)
                .h_flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_2()
                .opacity(opacity)
                .rounded_md()
                .cursor_pointer()
                .hover(|d| d.bg(rgb(HOVER)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(TEXT_SMALL)
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .child(sidebar_task_status(status))
                .when_some(tokens, |d, (label, _)| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .text_size(TEXT_SMALL)
                            .text_color(rgb(INK_SOFT))
                            .font_features(tabular_nums())
                            .child(label),
                    )
                })
                .child(Icon::new(IconAll::ChevronRight).size_3().text_color(rgb(INK_FAINT)))
                .on_click(cx.listener(move |this, _, _, cx| this.open_task(task.clone(), cx)))
        });
        div()
            .id("subagent-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(div().v_flex().p_2().children(rows))
            .into_any_element()
    }
}
