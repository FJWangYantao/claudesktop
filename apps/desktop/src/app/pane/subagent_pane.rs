//! 当前会话的活跃子代理。历史结果从对话里的子任务卡片回看。

use super::{ClaudesktopPane, PaneKind};
use crate::app::subagent_view::{TaskStatus, task_token_meta};
use crate::app::{ChatApp, motion};
use crate::assets::SUBAGENT_SPECIES;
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
use std::time::{Duration, Instant};

const MONSTER_FRAME_INTERVAL: Duration = Duration::from_millis(280);

pub(super) struct SidebarSubagent<'a> {
    pub id: &'a str,
    pub card: &'a ToolCard,
    pub run: &'a SubagentRun,
    pub status: TaskStatus,
    pub opacity: f32,
    pub species: usize,
    pub phase: usize,
}

fn fnv1a_hash(s: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in s.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// 按创建顺序（`ids_newest_first` 从尾到头）为活跃子代理分配互异物种和错峰相位，避免同屏撞脸。
pub(super) fn assign_subagent_monsters(ids_newest_first: &[&str]) -> Vec<(usize, usize)> {
    let mut out = vec![(0usize, 0usize); ids_newest_first.len()];
    let mut used = [false; SUBAGENT_SPECIES];
    for (idx, &id) in ids_newest_first.iter().enumerate().rev() {
        let h = fnv1a_hash(id);
        let preferred = (h as usize) % SUBAGENT_SPECIES;
        let phase = ((h >> 16) as usize) % 6;
        let species = (0..SUBAGENT_SPECIES)
            .map(|step| (preferred + step) % SUBAGENT_SPECIES)
            .find(|&candidate| !used[candidate])
            .unwrap_or(preferred);
        used[species] = true;
        out[idx] = (species, phase);
    }
    out
}

pub(super) fn needs_monster_animation(status: TaskStatus) -> bool {
    matches!(status, TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Completed)
}

pub(super) fn monster_frame(status: TaskStatus, tick: u64, phase: usize, reduced: bool) -> usize {
    if reduced {
        return match status {
            TaskStatus::Running => 0,
            TaskStatus::Waiting => 2,
            TaskStatus::Completed => 3,
            _ => 2,
        };
    }
    let step = tick as usize + phase;
    match status {
        TaskStatus::Running => match step % 6 {
            0 | 2 | 4 => 0,
            1 | 3 => 1,
            _ => 2,
        },
        TaskStatus::Waiting => {
            if step.is_multiple_of(6) {
                0
            } else {
                2
            }
        }
        TaskStatus::Completed => {
            if step.is_multiple_of(2) {
                3
            } else {
                1
            }
        }
        TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Idle | TaskStatus::Unknown => 2,
    }
}

pub(super) fn subagent_monster_avatar(
    species: usize,
    status: TaskStatus,
    tick: u64,
    phase: usize,
) -> Div {
    let frame = monster_frame(status, tick, phase, motion::reduced());
    let image = crate::assets::subagent_sprite_image(species, frame);
    div()
        .size(rems(1.375))
        .flex_shrink_0()
        .when(matches!(status, TaskStatus::Failed | TaskStatus::Cancelled), |d| d.opacity(0.65))
        .child(img(image).size_full().object_fit(ObjectFit::Contain))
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
                rows.push(SidebarSubagent { id, card, run, status, opacity, species: 0, phase: 0 });
            }
            _ => {}
        }
    }
    let ids: Vec<&str> = rows.iter().map(|row| row.id).collect();
    for (row, (species, phase)) in rows.iter_mut().zip(assign_subagent_monsters(&ids)) {
        row.species = species;
        row.phase = phase;
    }
    if animating {
        window.request_animation_frame();
    }
    rows
}

pub(crate) struct SubagentPane {
    app: WeakEntity<ChatApp>,
    focus_handle: FocusHandle,
    monster_tick: u64,
    monster_timer: Option<Task<()>>,
}

impl SubagentPane {
    pub(crate) fn new(app: WeakEntity<ChatApp>, cx: &mut Context<Self>) -> Self {
        super::follow_hub(app.clone(), cx);
        Self { app, focus_handle: cx.focus_handle(), monster_tick: 0, monster_timer: None }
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
            self.sync_monster_timer(false, cx);
            return div().size_full().into_any_element();
        };
        let tick = self.monster_tick;
        let (element, animating) =
            app.update(cx, |app, cx| app.render_subagent_tab(tick, window, cx));
        self.sync_monster_timer(animating, cx);
        element
    }
}

impl ChatApp {
    /// 子代理 Pane 的正文：点一条在对话区打开它的过程。
    ///
    /// 详情页**不在这里画**：`content.rs` 已经在 `viewing_task` 有值时接管内容区了，
    /// 两处各画一份会共用 `task_view`、元素 id 也撞车（和审查页同一个坑）。
    pub(crate) fn render_subagent_tab(
        &mut self,
        monster_tick: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, bool) {
        let session = self.session();
        let rows = sidebar_subagents(session, window, cx);
        if rows.is_empty() {
            return (
                div()
                    .size_full()
                    .p_4()
                    .text_size(TEXT_SMALL)
                    .text_color(rgb(INK_SOFT))
                    .child("当前没有活跃子代理")
                    .into_any_element(),
                false,
            );
        }
        let animating =
            !motion::reduced() && rows.iter().any(|row| needs_monster_animation(row.status));
        let rows = rows.into_iter().map(
            |SidebarSubagent { id, card, run, status, opacity, species, phase }| {
                let task = id.to_owned();
                let id = ElementId::Name(format!("subagent-row-{}-{id}", session.token).into());
                let title = if !run.prompt.is_empty() {
                    run.prompt.clone()
                } else if !card.arg.is_empty() {
                    card.arg.clone()
                } else {
                    "子代理".into()
                };
                let tokens = task_token_meta(run, status.is_active());
                let tip = match &tokens {
                    Some((label, _)) => format!("{title}\n{} · {label}", status.label()),
                    None => format!("{title}\n{}", status.label()),
                };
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
                    .tooltip(move |window, cx| crate::app::chat::text_tip(&tip, window, cx))
                    .child(subagent_monster_avatar(species, status, monster_tick, phase))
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
            },
        );
        (
            div()
                .id("subagent-scroll")
                .size_full()
                .overflow_y_scroll()
                .child(div().v_flex().p_2().children(rows))
                .into_any_element(),
            animating,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[core::prelude::v1::test]
    fn assign_monsters_deduplicates_concurrent_subagents() {
        let ids = ["task-8", "task-7", "task-6", "task-5", "task-4", "task-3", "task-2", "task-1"];
        let assigned = assign_subagent_monsters(&ids);
        assert_eq!(assigned.len(), SUBAGENT_SPECIES);
        let unique: HashSet<usize> = assigned.iter().map(|(s, _)| *s).collect();
        assert_eq!(unique.len(), SUBAGENT_SPECIES, "8 个并行子代理物种应互异");

        // 新插入一条在最前面时，旧子代理保持各自原来的物种不变
        let with_new = [
            "task-9", "task-8", "task-7", "task-6", "task-5", "task-4", "task-3", "task-2",
            "task-1",
        ];
        let assigned_new = assign_subagent_monsters(&with_new);
        assert_eq!(assigned_new[1..], assigned[..]);
    }

    #[core::prelude::v1::test]
    fn monster_frame_respects_status_and_reduced_motion() {
        assert_eq!(monster_frame(TaskStatus::Running, 3, 2, true), 0);
        assert_eq!(monster_frame(TaskStatus::Waiting, 3, 2, true), 2);
        assert_eq!(monster_frame(TaskStatus::Completed, 3, 2, true), 3);
        assert_eq!(monster_frame(TaskStatus::Failed, 3, 2, true), 2);

        let running_seq: Vec<usize> =
            (0..6).map(|t| monster_frame(TaskStatus::Running, t, 0, false)).collect();
        assert_eq!(running_seq, vec![0, 1, 0, 1, 0, 2]);
        assert_eq!(monster_frame(TaskStatus::Waiting, 1, 0, false), 2);
        assert_eq!(monster_frame(TaskStatus::Waiting, 6, 0, false), 0);
        assert_eq!(monster_frame(TaskStatus::Completed, 0, 0, false), 3);
        assert_eq!(monster_frame(TaskStatus::Completed, 1, 0, false), 1);
    }
}
