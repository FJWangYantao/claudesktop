//! 子任务（自研内核的 `task` 调用）：对话里的子任务卡片，和点开后的详情页。
//!
//! 子 agent 的思考、回复和工具调用不进对话记录，按 task 调用 ID 收在 `Session::subagents` 里
//! （见 `session.rs` 的 `SubagentRun`）。卡片固定两行（标题 / 现在在做什么），内容变了行高不变，
//! 所以不用并进 `Session::row_key`。详情页占内容区（输入框照常在下面），顶部固定返回与状态栏，
//! 滚动区使用与主对话一致的虚拟列表、阻尼滚轮、渐隐和「回到底部」浮动按钮，Esc 或「返回」回到对话。

use super::ChatApp;
use super::chat::{
    STEP_INDENT, WheelMotion, ellipsis, icon_cell, markdown_style, push_wheel_list,
    reading_markdown, render_jump_button, start_jump_list, step_jump_list, step_line,
    step_wheel_list, text_tip, wheel_motion_for,
};
use super::motion::{self, Reveal};
use super::widgets::{Surface, edge_fade};
use crate::model::*;
use crate::session::{
    ListMetrics, RowPin, ScrollFollow, SubagentRun, WheelInput, list_scroll_fades, pin_list_row,
    step_pin_list,
};
use crate::settings::KernelChoice;
use crate::theme::rgb;
use crate::theme::*;
use claudesktop_core::{
    Record, SubagentActivity, SubagentDispatch, SubagentOutcome, SubagentRequest,
};
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::text::TextView;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// 内置角色的名字（`crates/builtin` 的 `subagent::GENERAL` / `EXPLORE`），界面上叫「通用」「调研」
const GENERAL: &str = "general-purpose";
const EXPLORE: &str = "explore";

pub(super) struct TaskInput {
    token: u64,
    task: String,
    state: Entity<InputState>,
}

/// 子任务详情页里虚拟列表的一行（与主对话共用 `ListState` + `ScrollFollow` + `WheelInput`）。
#[derive(Clone, Debug, PartialEq, Eq)]
enum TaskRow {
    Permission(usize),
    Prompt,
    ProcessHeader,
    Item(usize),
    ProcessIdle,
    ProcessEmpty,
    Report(usize),
}

/// 子任务详情页状态（保存在 `ChatApp::task_view` 中）。
pub(super) struct TaskViewState {
    bound: Option<(u64, String)>,
    pub(super) list: ListState,
    rows: Vec<TaskRow>,
    measured: Vec<u64>,
    metrics: Option<ListMetrics>,
    pub(super) wheel: Option<WheelInput>,
    pub(super) follow: ScrollFollow,
    pub(super) jump: Option<motion::JumpAnim>,
    seen_seq: u64,
    pin: Option<RowPin>,
    pub(super) input: Option<TaskInput>,
    #[cfg(feature = "headless-screenshot")]
    debug_scroll_top_unseen: bool,
}

fn new_task_list_state() -> ListState {
    let state = ListState::new(0, ListAlignment::Top, px(360.));
    state.set_auto_reengage(false);
    state.set_follow_mode(FollowMode::Tail);
    state
}

impl Default for TaskViewState {
    fn default() -> Self {
        Self {
            bound: None,
            list: new_task_list_state(),
            rows: Vec::new(),
            measured: Vec::new(),
            metrics: None,
            wheel: None,
            follow: ScrollFollow::default(),
            jump: None,
            seen_seq: 0,
            pin: None,
            input: None,
            #[cfg(feature = "headless-screenshot")]
            debug_scroll_top_unseen: false,
        }
    }
}

impl TaskViewState {
    pub(super) fn reset_for(&mut self, token: u64, task: &str, content_seq: u64) {
        self.bound = Some((token, task.to_owned()));
        self.list = new_task_list_state();
        self.rows.clear();
        self.measured.clear();
        self.metrics = None;
        self.wheel = None;
        self.follow = ScrollFollow::default();
        self.jump = None;
        self.seen_seq = content_seq;
        self.pin = None;
        #[cfg(feature = "headless-screenshot")]
        {
            self.debug_scroll_top_unseen = false;
        }
    }

    pub(super) fn clear_motion(&mut self) {
        self.wheel = None;
        self.jump = None;
        self.pin = None;
    }

    pub(super) fn pin_row(&mut self, row: usize) {
        pin_list_row(&mut self.pin, &mut self.follow, &self.list, row);
    }

    pub(super) fn step_pin(&mut self, now: Instant) -> bool {
        step_pin_list(&mut self.pin, &self.list, self.wheel.is_some(), now)
    }

    pub(super) fn scrolled_away(&self) -> bool {
        self.follow.scrolled_away(&self.list)
    }

    pub(super) fn has_unseen(&self, content_seq: u64) -> bool {
        content_seq > self.seen_seq
    }

    fn sync_rows(
        &mut self,
        s: &crate::session::Session,
        task: &str,
        card: &ToolCard,
        run: &SubagentRun,
        metrics: ListMetrics,
    ) {
        if self.list.is_following_tail() || self.follow.is_armed() {
            self.seen_seq = run.content_seq;
        }
        let running = card.phase == ToolPhase::Running;
        let failed = card.phase == ToolPhase::Failed;
        let report = if run.outcome.is_some() {
            run.report_index
        } else if card.phase == ToolPhase::Done {
            run.report().map(|_| run.items.len() - 1)
        } else {
            None
        };

        let mut planned: Vec<(TaskRow, u64)> = Vec::new();
        for (ix, item) in s.transcript.iter().enumerate() {
            let ChatItem::Permission {
                title,
                options,
                resolved,
                tool: Some(tool),
                hunks,
                keep,
                ..
            } = item
            else {
                continue;
            };
            if resolved.is_some() || tool.split_once('/').is_none_or(|(owner, _)| owner != task) {
                continue;
            }
            let mut h = DefaultHasher::new();
            (0u8, ix, title.as_ref(), options.len(), hunks.is_some(), keep).hash(&mut h);
            planned.push((TaskRow::Permission(ix), h.finish()));
        }

        if !run.prompt.is_empty() {
            let mut h = DefaultHasher::new();
            (1u8, run.prompt.len()).hash(&mut h);
            planned.push((TaskRow::Prompt, h.finish()));
        }

        planned.push((TaskRow::ProcessHeader, hash_val((2u8,))));

        let mut shown = 0usize;
        for (k, item) in run.items.iter().enumerate() {
            if Some(k) == report {
                continue;
            }
            let mut h = DefaultHasher::new();
            match item {
                ChatItem::Thinking { text, streaming, open, .. } => {
                    (3u8, 0u8, k, text.len(), *streaming, *open).hash(&mut h);
                }
                ChatItem::Tool(c) => {
                    let out_len = if c.expanded { c.output.len() } else { 0 };
                    (3u8, 1u8, k, item.fingerprint(), out_len).hash(&mut h);
                }
                ChatItem::User { text, .. } if !text.is_empty() => {
                    (3u8, 2u8, k, text.len()).hash(&mut h);
                }
                ChatItem::Agent(text) => {
                    let streaming = running && k + 1 == run.items.len();
                    (3u8, 3u8, k, text.len(), streaming).hash(&mut h);
                    if text.contains("http://") || text.contains("https://") {
                        crate::app::remote_image::revision().hash(&mut h);
                    }
                }
                _ => continue,
            }
            planned.push((TaskRow::Item(k), h.finish()));
            shown += 1;
        }

        let idle = match run.items.last() {
            None => true,
            Some(ChatItem::Tool(c)) => c.phase != ToolPhase::Running,
            Some(_) => false,
        };
        if running && idle {
            planned.push((TaskRow::ProcessIdle, hash_val((4u8, run.items.is_empty()))));
        } else if !running && shown == 0 {
            planned.push((TaskRow::ProcessEmpty, hash_val((5u8,))));
        }

        if let Some(k) = report
            && let Some(ChatItem::Agent(text)) = run.items.get(k)
        {
            let mut h = DefaultHasher::new();
            (6u8, k, failed, text.len()).hash(&mut h);
            if text.contains("http://") || text.contains("https://") {
                crate::app::remote_image::revision().hash(&mut h);
            }
            planned.push((TaskRow::Report(k), h.finish()));
        }

        let total = planned.len();
        for (idx, (_, fp)) in planned.iter_mut().enumerate() {
            *fp = hash_val((*fp, idx == 0, idx + 1 == total));
        }

        if let Some(prev) = self.metrics
            && prev != metrics
        {
            let layout_changed = prev.column_w != metrics.column_w
                || prev.rem != metrics.rem
                || prev.font_rev != metrics.font_rev;
            if layout_changed && !self.rows.is_empty() {
                let len = self.rows.len();
                let hints: Vec<Pixels> = (0..len)
                    .map(|i| {
                        estimate_task_row_height(
                            &self.rows[i],
                            i == 0,
                            i + 1 == len,
                            s,
                            run,
                            metrics,
                        )
                    })
                    .collect();
                self.list.remeasure_with_hints(0..len, hints);
                let real_width_change =
                    prev.measured && metrics.measured && prev.column_w != metrics.column_w;
                let type_change = prev.rem != metrics.rem || prev.font_rev != metrics.font_rev;
                if real_width_change || type_change {
                    self.wheel = None;
                }
            }
        }
        self.metrics = Some(metrics);

        let prefix = self
            .rows
            .iter()
            .zip(planned.iter())
            .take_while(|(existing, (next, _))| *existing == next)
            .count();
        for (i, (_, fp)) in planned.iter().take(prefix).enumerate() {
            if self.measured[i] != *fp {
                self.measured[i] = *fp;
                self.list.remeasure_items(i..i + 1);
            }
        }
        if prefix < self.rows.len() || prefix < planned.len() {
            let total = planned.len();
            let hints: Vec<Pixels> = (prefix..total)
                .map(|i| {
                    estimate_task_row_height(&planned[i].0, i == 0, i + 1 == total, s, run, metrics)
                })
                .collect();
            self.list.splice_with_hints(prefix..self.rows.len(), hints);
        }
        self.rows = planned.iter().map(|(row, _)| row.clone()).collect();
        self.measured = planned.into_iter().map(|(_, fp)| fp).collect();

        #[cfg(feature = "headless-screenshot")]
        if self.debug_scroll_top_unseen && !self.rows.is_empty() {
            self.debug_scroll_top_unseen = false;
            self.follow.note_input(false);
            self.list.pause_following_tail();
            self.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
            self.follow.away = true;
            self.follow.quiet(Duration::from_secs(10));
            self.seen_seq = run.content_seq.saturating_sub(1);
        }
    }
}

fn estimate_task_row_height(
    row: &TaskRow,
    first: bool,
    last: bool,
    s: &crate::session::Session,
    run: &SubagentRun,
    m: ListMetrics,
) -> Pixels {
    use crate::session::layout::estimate_text_height;
    let body_font = crate::theme::TEXT_BODY.to_pixels(m.rem);
    let small_font = crate::theme::TEXT_SMALL.to_pixels(m.rem);
    let inner = m.inner_w();
    let mut h = match row {
        TaskRow::Permission(perm_ix) => match s.transcript.get(*perm_ix) {
            Some(ChatItem::Permission { options, hunks, .. }) => {
                let hunk_lines: usize = hunks
                    .as_ref()
                    .map(|h| h.files.iter().flat_map(|f| &f.hunks).map(|x| x.lines.len()).sum())
                    .unwrap_or(0);
                m.line_row()
                    + m.small_line() * options.len() as f32 * 1.6
                    + m.small_line() * hunk_lines.min(12) as f32
                    + rems(1.).to_pixels(m.rem)
            }
            _ => rems(8.).to_pixels(m.rem),
        },
        TaskRow::Prompt => {
            m.small_line()
                + estimate_text_height(&run.prompt, body_font, 1.48, inner)
                + rems(3.25).to_pixels(m.rem)
        }
        TaskRow::ProcessHeader | TaskRow::ProcessIdle | TaskRow::ProcessEmpty => {
            m.line_row() + rems(0.75).to_pixels(m.rem)
        }
        TaskRow::Item(k) => match run.items.get(*k) {
            Some(ChatItem::Thinking { text, open, .. }) => {
                let mut row_h = m.line_row() + rems(0.75).to_pixels(m.rem);
                if *open && !text.trim().is_empty() {
                    row_h += estimate_text_height(text, small_font, 1.48, inner)
                        + rems(0.25).to_pixels(m.rem);
                }
                row_h
            }
            Some(ChatItem::Tool(card)) => {
                let mut row_h = m.line_row() + rems(0.75).to_pixels(m.rem);
                if !card.diffs.is_empty() {
                    let rows: usize = card.diffs.iter().map(|d| d.lines.len()).sum();
                    row_h += m.small_line()
                        * rows.min(DIFF_PREVIEW_ROWS * card.diffs.len()) as f32
                        * 0.5
                        + m.small_line() * card.diffs.len() as f32 * 1.6;
                }
                if card.expanded {
                    let text =
                        if card.content.trim().is_empty() { &card.output } else { &card.content };
                    row_h += estimate_text_height(text, small_font, 1.48, inner)
                        .min(rems(18.).to_pixels(m.rem))
                        + rems(1.25).to_pixels(m.rem);
                }
                row_h
            }
            Some(ChatItem::User { text, .. }) => {
                estimate_text_height(text, body_font, 1.48, inner) + rems(0.75).to_pixels(m.rem)
            }
            Some(ChatItem::Agent(text)) => {
                estimate_text_height(text, body_font, 1.48, inner) + rems(0.75).to_pixels(m.rem)
            }
            _ => m.line_row(),
        },
        TaskRow::Report(k) => match run.items.get(*k) {
            Some(ChatItem::Agent(text)) => {
                m.small_line()
                    + estimate_text_height(text, body_font, 1.48, inner)
                    + rems(1.5).to_pixels(m.rem)
            }
            _ => m.line_row(),
        },
    };
    if first {
        h += rems(1.).to_pixels(m.rem);
    }
    if last {
        h += rems(3.).to_pixels(m.rem);
    }
    h.max(px(1.))
}

fn hash_val<T: Hash>(value: T) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// 卡片 / 详情页标题：task 的说明（标题里带的「（角色）」去掉，角色另画成标签）。
pub(super) fn task_title(card: &ToolCard, agent: &str) -> SharedString {
    let arg = card.arg.trim();
    let arg = (!agent.is_empty())
        .then(|| arg.strip_suffix(&format!("（{agent}）")))
        .flatten()
        .unwrap_or(arg);
    if arg.is_empty() { "子任务".into() } else { arg.to_string().into() }
}

/// 角色标签上的字；不知道角色（旧日志）时为 None。
fn agent_label(agent: &str) -> Option<SharedString> {
    match agent {
        "" => None,
        GENERAL => Some("通用".into()),
        EXPLORE => Some("调研".into()),
        name => Some(name.to_string().into()),
    }
}

/// 子任务的 token 消耗文案与悬停明细（无消耗时返回 None）。
pub(crate) fn task_token_meta(
    run: &SubagentRun,
    running: bool,
) -> Option<(String, Option<String>)> {
    let (total, reported) = run.live_total_tokens(running);
    if total == 0 {
        return None;
    }
    let compact = crate::usage::compact(total);
    let label = if reported { format!("{compact} token") } else { format!("≈ {compact} token") };
    let tip = if reported {
        let u = &run.usage;
        if u.reasoning > 0 {
            Some(format!(
                "输入 {} · 输出 {} · 含思考 {} token",
                crate::usage::compact(u.input),
                crate::usage::compact(u.output),
                crate::usage::compact(u.reasoning)
            ))
        } else {
            Some(format!(
                "输入 {} · 输出 {} token",
                crate::usage::compact(u.input),
                crate::usage::compact(u.output)
            ))
        }
    } else {
        Some("输出估算（等待端点上报用量）".to_string())
    };
    Some((label, tip))
}

/// 卡片第二行：跑着时是现在在做什么，完了是结果摘要；后面带上调用了几次工具。
fn task_progress(card: &ToolCard, run: Option<&SubagentRun>) -> String {
    let steps = run.map_or(0, SubagentRun::steps);
    let doing = match card.phase {
        _ if run.and_then(|run| run.outcome) == Some(SubagentOutcome::Cancelled) => "已停止".into(),
        ToolPhase::Running
            if run.and_then(|run| run.activity) == Some(SubagentActivity::RequiresAction) =>
        {
            "等待用户操作".into()
        }
        ToolPhase::Running => match run.and_then(|r| r.items.last()) {
            Some(ChatItem::Thinking { streaming: true, .. }) => "思考中…".to_string(),
            Some(ChatItem::Agent(_)) => "正在写报告…".to_string(),
            Some(ChatItem::Tool(c)) if c.arg.is_empty() => c.name.to_string(),
            Some(ChatItem::Tool(c)) => format!("{} {}", c.name, c.arg),
            _ => "准备中…".to_string(),
        },
        ToolPhase::Done if card.result.is_empty() => task_status(card, run).to_owned(),
        ToolPhase::Failed if card.result.is_empty() => "失败".to_string(),
        _ => card.result.to_string(),
    };
    if steps == 0 { doing } else { format!("{doing} · {steps} 次工具调用") }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskStatus {
    Running,
    Waiting,
    Completed,
    Failed,
    Cancelled,
    Idle,
    Unknown,
}

impl TaskStatus {
    pub(super) fn new(card: &ToolCard, run: Option<&SubagentRun>) -> Self {
        match (card.phase, run.and_then(|run| run.outcome), run.and_then(|run| run.activity)) {
            (_, Some(SubagentOutcome::Completed), _) => Self::Completed,
            (_, Some(SubagentOutcome::Failed), _) => Self::Failed,
            (_, Some(SubagentOutcome::Cancelled), _) => Self::Cancelled,
            (ToolPhase::Running, _, Some(SubagentActivity::RequiresAction)) => Self::Waiting,
            (ToolPhase::Running, _, _) => Self::Running,
            (ToolPhase::Failed, _, _) => Self::Failed,
            (ToolPhase::Done, _, Some(SubagentActivity::Idle)) => Self::Idle,
            (ToolPhase::Done, _, Some(SubagentActivity::Unknown)) => Self::Unknown,
            (ToolPhase::Done, _, _) => Self::Completed,
        }
    }

    pub(super) fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Running => "进行中",
            Self::Waiting => "等待用户操作",
            Self::Completed => "已完成",
            Self::Failed => "失败",
            Self::Cancelled => "已停止",
            Self::Idle => "空闲",
            Self::Unknown => "状态未知",
        }
    }
}

fn task_status(card: &ToolCard, run: Option<&SubagentRun>) -> &'static str {
    TaskStatus::new(card, run).label()
}

/// 状态图标：运行中是双块，失败是红叉，完成是叠层。
fn task_icon(card: &ToolCard, settle: f32) -> AnyElement {
    let icon = match card.phase {
        ToolPhase::Running => return motion::subagent_spinner().into_any_element(),
        ToolPhase::Failed => Icon::new(IconAll::CircleX).size_3p5().text_color(rgb(RED)),
        ToolPhase::Done => Icon::new(IconAll::Layers).size_3p5().text_color(rgb(INK_SOFT)),
    };
    let scale = 0.6 + 0.4 * settle;
    div()
        .opacity(settle)
        .child(icon.transform(Transformation::scale(size(scale, scale))))
        .into_any_element()
}

/// 角色标签：沙色小底。
fn agent_tag(label: SharedString) -> Div {
    div()
        .flex_shrink_0()
        .px_1p5()
        .rounded_sm()
        .bg(rgb(SAND))
        .text_size(TEXT_META)
        .text_color(rgb(INK_SOFT))
        .child(label)
}

/// 详情页里的小节标题。
fn section_label(text: &'static str) -> Div {
    div()
        .text_size(TEXT_SMALL)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(INK_SOFT))
        .child(text)
}

impl ChatApp {
    /// 对话里的子任务卡片：整块可点，点开详情页；第一行右侧附带该子任务的 token 消耗数。
    pub(super) fn render_task_card(
        &self,
        idx: usize,
        card: &ToolCard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let task = card.id.clone().unwrap_or_default();
        let run = self.session().subagents.get(&task);
        let agent = run.map(|r| r.agent.clone()).unwrap_or_default();
        let settle = motion::settle(("tool", idx), card.phase != ToolPhase::Running, window, cx);
        let failed = card.phase == ToolPhase::Failed;
        let tokens = run.and_then(|r| task_token_meta(r, card.phase == ToolPhase::Running));
        let head = div()
            .h_flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(icon_cell(task_icon(card, settle)))
            .child(
                ellipsis(("task-title", idx), task_title(card, &agent))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(INK)),
            )
            .children(agent_label(&agent).map(agent_tag))
            .child(div().flex_1())
            .when_some(tokens, |d, (label, tip)| {
                let cell = div()
                    .id(("task-tokens", idx))
                    .flex_shrink_0()
                    .text_size(TEXT_SMALL)
                    .text_color(rgb(INK_SOFT))
                    .font_features(tabular_nums())
                    .when_some(tip, |d, tip| {
                        d.tooltip(move |window, cx| text_tip(&tip, window, cx))
                    })
                    .child(label);
                d.child(cell).child(
                    div()
                        .flex_shrink_0()
                        .text_size(TEXT_SMALL)
                        .text_color(rgb(INK_FAINT))
                        .child("·"),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .h_flex()
                    .items_center()
                    .gap_0p5()
                    .text_size(TEXT_SMALL)
                    .text_color(rgb(INK_SOFT))
                    .child("查看过程")
                    .child(Icon::new(IconAll::ChevronRight).size_3()),
            );
        let progress = div()
            .pl(STEP_INDENT)
            .min_w_0()
            .text_size(TEXT_SMALL)
            .text_color(rgb(if failed { RED } else { INK_SOFT }))
            .child(ellipsis(("task-progress", idx), task_progress(card, run).into()));
        div().child(
            div()
                .id(("task-card", idx))
                .v_flex()
                .gap_0p5()
                .px_3()
                .py_2()
                .rounded_lg()
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(CARD))
                .text_size(TEXT_BODY)
                .cursor_pointer()
                .hover(|d| d.border_color(rgb(LINE_STRONG)))
                .on_click(cx.listener(move |this, _, _, cx| this.open_task(task.clone(), cx)))
                .child(head)
                .child(progress),
        )
    }

    /// 打开当前会话里某个子任务的详情页。
    pub(super) fn open_task(&mut self, task: String, cx: &mut Context<Self>) {
        let active = self.active;
        // 托管子会话是独立的一等会话：卡片直接切过去看（只读，输入框换成返回链接）。
        // 运行中按内核会话 ID 认；重启后的磁盘占位没有 acp_id，按 (父会话 ID, 调用 ID) 认
        let child = self.sessions[active].subagents.get(&task).map(|r| r.child_id.clone());
        let parent_id = self.sessions[active].meta.as_ref().map(|m| m.id.clone());
        let child = self.sessions.iter().position(|s| {
            let by_id = child.as_ref().is_some_and(|child| {
                !child.is_empty() && s.acp_id.as_deref() == Some(child.as_ref())
            });
            let by_origin = s.origin.as_ref().is_some_and(|origin| {
                origin.call_id == task
                    && parent_id.as_deref().is_some_and(|id| origin.parent_id == id)
            });
            by_id || by_origin
        });
        if let Some(idx) = child {
            self.sessions[active].next_subagent_view = None;
            self.activate_session(idx, cx);
            return;
        }
        let token = self.sessions[active].token;
        let content_seq = self.sessions[active].subagents.get(&task).map_or(0, |r| r.content_seq);
        self.sessions[active].next_subagent_view = None;
        self.sessions[active].viewing_task = Some(task.clone());
        self.task_view.reset_for(token, &task, content_seq);
        self.task_view.input = None;
        cx.notify();
    }

    /// 从详情页回到对话。
    pub(super) fn close_task(&mut self, cx: &mut Context<Self>) {
        let active = self.active;
        self.sessions[active].viewing_task = None;
        self.sessions[active].next_subagent_view = None;
        self.task_view.clear_motion();
        self.task_view.input = None;
        cx.notify();
    }

    pub(super) fn start_task_jump_to_bottom(&mut self, cx: &mut Context<Self>) {
        let Some((token, _)) = self.task_view.bound.as_ref() else {
            return;
        };
        self.task_view.pin = None;
        start_jump_list(
            &self.task_view.list,
            &mut self.task_view.follow,
            &mut self.task_view.wheel,
            &mut self.task_view.jump,
            *token,
            cx.reduce_motion(),
        );
        self.content_view.update(cx, |_, cx| cx.notify());
    }

    pub(super) fn task_scroll_to_top(&mut self, cx: &mut Context<Self>) {
        self.task_view.jump = None;
        self.task_view.pin = None;
        self.task_view.wheel = None;
        self.task_view.follow.note_input(false);
        self.task_view.list.pause_following_tail();
        self.task_view.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
        self.task_view.follow.quiet(Duration::from_millis(700));
        self.content_view.update(cx, |_, cx| cx.notify());
    }

    pub(super) fn task_wheel_by(&mut self, delta: Pixels, motion: WheelMotion) {
        self.task_view.jump = None;
        self.task_view.pin = None;
        push_wheel_list(
            &self.task_view.list,
            &mut self.task_view.follow,
            &mut self.task_view.wheel,
            delta,
            motion,
            None,
        );
    }

    pub(super) fn request_subagent_action(
        &mut self,
        idx: usize,
        task: String,
        request: SubagentRequest,
        cx: &mut Context<Self>,
    ) -> bool {
        let kind = self.sessions[idx].kernel.clone();
        self.ensure_kernel(&kind);
        let Some(kernel) = self.session_kernel(idx) else {
            self.toast(Notification::warning("子任务内核未就绪"), cx);
            return false;
        };
        let s = &mut self.sessions[idx];
        let Some(id) = s.acp_id.as_deref().filter(|_| s.ready) else {
            s.pending_subagent = Some((task, request));
            if s.restored {
                s.restored = false;
                s.resuming = true;
            }
            self.request_pending_sessions();
            cx.notify();
            return true;
        };
        let text = request.user_message();
        match kernel.request_subagent(id, &task, request) {
            Ok(SubagentDispatch::Queued) => {}
            Ok(SubagentDispatch::Started { task }) => {
                s.transcript.push(ChatItem::User {
                    text: text.clone().into(),
                    images: Vec::new(),
                    files: Default::default(),
                });
                s.begin_turn();
                s.follow_tail();
                if self.active == idx {
                    let content_seq = s.subagents.get(&task).map_or(0, |r| r.content_seq);
                    s.next_subagent_view = Some(task.clone());
                    self.task_view.reset_for(s.token, &task, content_seq);
                }
                if self.persist(idx, Record::user(&text)) {
                    self.touch_meta(idx);
                }
            }
            Err(error) => {
                self.toast(Notification::warning(error.to_string()), cx);
                return false;
            }
        }
        cx.notify();
        true
    }

    fn open_task_input(
        &mut self,
        token: u64,
        task: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = cx.new(|cx| InputState::new(window, cx).placeholder("给子任务追加指令"));
        cx.subscribe_in(&state, window, |this: &mut ChatApp, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.send_task_input(cx);
            }
        })
        .detach();
        state.update(cx, |state, cx| state.focus(window, cx));
        self.task_view.input = Some(TaskInput { token, task, state });
        cx.notify();
    }

    fn send_task_input(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.task_view.input else { return };
        if input.token != self.session().token
            || self.session().viewing_task.as_deref() != Some(input.task.as_str())
        {
            return;
        }
        let text = input.state.read(cx).value().trim().to_owned();
        if !text.is_empty()
            && self.request_subagent_action(
                self.active,
                input.task.clone(),
                SubagentRequest::FollowUp(text),
                cx,
            )
        {
            self.task_view.input = None;
        }
    }

    /// 子任务详情页：顶部固定退出按钮、标题与操作栏，下方虚拟列表滚动区对齐主页面。
    /// 对应的 task 行已经不在了（回退过）时返回 None，调用方改画对话。
    pub(super) fn render_task_page(
        &mut self,
        task: &str,
        content_view: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active = self.active;
        let token = self.sessions[active].token;
        let content_seq = self.sessions[active].subagents.get(task).map(|r| r.content_seq)?;
        if self.task_view.bound.as_ref().is_none_or(|(t, id)| *t != token || id != task) {
            self.task_view.reset_for(token, task, content_seq);
        }

        let settling = window.is_settling_cached_scroll();
        if !settling {
            step_jump_list(
                &self.task_view.list,
                &mut self.task_view.follow,
                &mut self.task_view.jump,
                token,
                window,
            );
        }
        let list_w = self.task_view.list.viewport_bounds().size.width;
        let target = if self.settings.wide_reading { READING_WIDE_W } else { READING_W };
        let column_w = if list_w > px(0.) { list_w.min(target) } else { target };
        let metrics = ListMetrics {
            column_w,
            rem: window.rem_size(),
            font_rev: crate::theme::font_revision(),
            measured: list_w > px(0.),
        };
        {
            let s = &self.sessions[active];
            let card = s.subagent_card(task)?;
            let run = s.subagents.get(task)?;
            self.task_view.sync_rows(s, task, card, run, metrics);
        }
        if !settling {
            step_wheel_list(&self.task_view.list, &mut self.task_view.wheel, window, cx, None);
        }
        if self.task_view.step_pin(Instant::now()) {
            window.request_animation_frame();
        }
        let moving = self.task_view.jump.is_some();
        let wheel_active = self.task_view.wheel.is_some();
        if self.task_view.follow.sync(
            &self.task_view.list,
            Instant::now(),
            moving,
            wheel_active,
            content_seq,
        ) {
            if cx.reduce_motion() {
                self.task_view.follow.follow_tail(&self.task_view.list);
            } else {
                let now = Instant::now();
                self.task_view.jump = Some(motion::JumpAnim { token, started: now, last: now });
                window.request_animation_frame();
            }
        }

        let s = &self.sessions[active];
        let card = s.subagent_card(task)?;
        let run = s.subagents.get(task)?;
        let running = card.phase == ToolPhase::Running;
        let failed = card.phase == ToolPhase::Failed;
        let status = task_status(card, Some(run));
        let status: SharedString = if status == "失败" && !card.result.is_empty() {
            format!("{status}：{}", card.result).into()
        } else {
            status.into()
        };
        let steps = run.steps();
        let tokens = task_token_meta(run, running);

        let mut actions = div().h_flex().gap_1().flex_shrink_0();
        // 托管子会话（新 `task`）由主会话管理，旧详情页不再给停止 / 重试 / 追加指令
        let managed = !run.child_id.is_empty();
        if !managed
            && running
            && self
                .session_kernel(active)
                .zip(s.acp_id.as_deref())
                .is_some_and(|(kernel, id)| kernel.can_cancel_subagent(id, task))
        {
            let task = task.to_owned();
            actions =
                actions.child(Self::text_button("stop-subagent", "停止", false).small().on_click(
                    cx.listener(move |app, _, _, cx| {
                        let Some((kernel, id)) =
                            app.session_kernel(app.active).zip(app.session().acp_id.as_deref())
                        else {
                            return;
                        };
                        if let Err(error) = kernel.cancel_subagent(id, &task) {
                            app.toast(Notification::warning(error.to_string()), cx);
                        }
                        cx.notify();
                    }),
                ));
        }
        let builtin = s.kernel == KernelChoice::Builtin && !run.prompt.is_empty();
        let idle = !s.busy && !s.stopping && !s.kernel_rewinding && s.pending_subagent.is_none();
        if builtin && !managed && !running && idle {
            let task = task.to_owned();
            actions =
                actions.child(Self::text_button("retry-subagent", "重试", false).small().on_click(
                    cx.listener(move |app, _, _, cx| {
                        app.request_subagent_action(
                            app.active,
                            task.clone(),
                            SubagentRequest::Retry,
                            cx,
                        );
                    }),
                ));
        }
        if builtin && !managed && (running || idle) {
            let task = task.to_owned();
            let label = if running { "追加指令" } else { "继续" };
            actions = actions.child(
                Self::text_button("follow-up-subagent", label, false).small().on_click(
                    cx.listener(move |app, _, window, cx| {
                        app.open_task_input(token, task.clone(), window, cx)
                    }),
                ),
            );
        }

        let header = div()
            .flex_none()
            .w_full()
            .bg(rgb(PAPER))
            .border_b_1()
            .border_color(rgb(LINE))
            .px_4()
            .py_2p5()
            .h_flex()
            .items_center()
            .gap_3()
            .child(
                Self::quiet_button("task-back", IconAll::ArrowLeft, Surface::Paper, cx)
                    .small()
                    .label("返回")
                    .tooltip("返回对话 (Esc)")
                    .on_click(cx.listener(|this, _, _, cx| this.close_task(cx))),
            )
            .child(div().flex_shrink_0().w(px(1.)).h_5().bg(rgb(LINE)))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                ellipsis("task-header-title", task_title(card, &run.agent))
                                    .text_size(TEXT_BODY)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(INK)),
                            )
                            .children(agent_label(&run.agent).map(agent_tag)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .text_size(TEXT_SMALL)
                            .text_color(rgb(INK_SOFT))
                            .when(running, |d| d.child(motion::subagent_spinner()))
                            .child(div().when(failed, |d| d.text_color(rgb(RED))).child(status))
                            .when(steps > 0, |d| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_features(tabular_nums())
                                        .child(format!("· {steps} 次工具调用")),
                                )
                            })
                            .when_some(tokens, |d, (label, tip)| {
                                d.child(
                                    div()
                                        .id("task-header-tokens")
                                        .flex_shrink_0()
                                        .font_features(tabular_nums())
                                        .when_some(tip, |d, tip| {
                                            d.tooltip(move |window, cx| text_tip(&tip, window, cx))
                                        })
                                        .child(format!("· {label}")),
                                )
                            }),
                    ),
            )
            .child(actions);

        let input_bar = self
            .task_view
            .input
            .as_ref()
            .filter(|input| input.token == token && input.task == task)
            .map(|input| {
                div()
                    .flex_none()
                    .w_full()
                    .bg(rgb(PAPER))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(
                        self.reading_column(div().py_2p5().h_flex().gap_2().items_center())
                            .child(div().flex_1().min_w_0().child(Input::new(&input.state).small()))
                            .child(
                                Self::text_button("send-subagent-input", "发送", true)
                                    .small()
                                    .on_click(cx.listener(|app, _, _, cx| app.send_task_input(cx))),
                            ),
                    )
            });

        let state = self.task_view.list.clone();
        let scrollbar = self.render_content_scrollbar(&state, false, window);
        let scroll = list(
            state.clone(),
            cx.processor(move |this, ix, window, cx| {
                this.with_active(token, |app| app.render_task_row(ix, window, cx))
            }),
        )
        .flex_1()
        .min_h_0();

        let paper = rgb(PAPER);
        let clear = Rgba { a: 0., ..paper };
        let (fade_top, fade_bottom) = list_scroll_fades(&state, window.rem_size());

        let app = cx.entity().downgrade();
        let line = rems(2.).to_pixels(window.rem_size());
        let wheel = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                let click_area = hitbox.bounds.intersect(&hitbox.content_mask.bounds);
                let on_click = app.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                    if phase.capture() && click_area.contains(&event.position) {
                        let stopped = on_click
                            .update(cx, |this, _| {
                                let wheel = this.task_view.wheel.take().is_some();
                                let jump = this.task_view.jump.take().is_some();
                                wheel || jump
                            })
                            .unwrap_or(false);
                        if stopped {
                            cx.notify(content_view);
                        }
                    }
                });
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                    if !phase.capture() || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    let dy = event.delta.pixel_delta(line).y;
                    if dy == px(0.) {
                        return;
                    }
                    let precise = event.delta.precise()
                        || std::env::var_os("CLAUDESKTOP_WHEEL").is_some_and(|v| v == "direct");
                    let pos = event.position;
                    let handled = app
                        .update(cx, |this, cx| {
                            let motion = wheel_motion_for(
                                this.settings.wheel_motion,
                                precise,
                                cx.reduce_motion(),
                            );
                            let rest = this.scroll_tool_output(pos, dy);
                            let outer = if motion == WheelMotion::Short {
                                rest * (px(64. / 3.) / line)
                            } else {
                                rest
                            };
                            if outer != px(0.) {
                                this.task_wheel_by(-outer, motion);
                            }
                        })
                        .is_ok();
                    if handled {
                        cx.notify(content_view);
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .inset_0();

        let jump_button = render_jump_button(
            "task-jump-to-bottom",
            self.task_view.scrolled_away(),
            self.task_view.has_unseen(content_seq),
            |this, _, _, cx| this.start_task_jump_to_bottom(cx),
            window,
            cx,
        );

        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .v_flex()
            .child(scroll)
            .child(wheel)
            .child(scrollbar)
            .child(edge_fade(fade_top, paper, clear).top_0())
            .child(edge_fade(fade_bottom, clear, paper).bottom_0())
            .children(jump_button);

        Some(
            div()
                .id(("task-page", token))
                .relative()
                .size_full()
                .v_flex()
                .child(header)
                .children(input_bar)
                .child(body)
                .into_any_element(),
        )
    }

    fn render_task_row(
        &self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = self.session();
        let Some(row_kind) = self.task_view.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let Some(task) = s.viewing_task.as_deref() else {
            return div().into_any_element();
        };
        let Some(card) = s.subagent_card(task) else {
            return div().into_any_element();
        };
        let Some(run) = s.subagents.get(task) else {
            return div().into_any_element();
        };
        let running = card.phase == ToolPhase::Running;
        let failed = card.phase == ToolPhase::Failed;
        let child_cwd = (!run.child_id.is_empty())
            .then(|| {
                self.sessions
                    .iter()
                    .find(|session| session.acp_id.as_deref() == Some(run.child_id.as_ref()))
                    .map(|session| session.cwd.clone())
            })
            .flatten();
        let link_handler = |base: Option<std::path::PathBuf>, cx: &Context<Self>| {
            let app = cx.entity().downgrade();
            move |url: &SharedString, event: &ClickEvent, window: &mut Window, cx: &mut App| {
                if !super::right_panel::link_click_activates(event) {
                    return;
                }
                let url = url.to_string();
                let base = base.clone();
                let _ = app.update(cx, |this, cx| {
                    this.open_markdown_link(&url, base.as_deref(), window, cx);
                });
            }
        };
        let first = ix == 0;
        let last = ix + 1 == self.task_view.rows.len();

        let row = self.reading_column(div()).when(first, |d| d.pt_4()).when(last, |d| d.pb_12());
        let content = match row_kind {
            TaskRow::Permission(perm_ix) => match s.transcript.get(perm_ix) {
                Some(ChatItem::Permission { title, options, resolved, hunks, keep, .. }) => {
                    row.pb_4().child(Self::render_permission(
                        perm_ix,
                        title,
                        options,
                        resolved,
                        hunks.as_ref(),
                        keep.as_ref(),
                        true,
                        cx,
                    ))
                }
                _ => row,
            },
            TaskRow::Prompt => row.pb_5().child(
                div().v_flex().gap_2().child(section_label("任务说明")).child(
                    div()
                        .px_4()
                        .py_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(rgb(LINE))
                        .bg(rgb(CARD))
                        .child(
                            TextView::markdown("task-prompt", reading_markdown(&run.prompt, false))
                                .style(markdown_style())
                                .markdown_extensions(crate::app::math::extensions())
                                .text_size(TEXT_BODY)
                                .text_color(rgb(INK))
                                .line_height(LEADING)
                                .on_link_click(link_handler(child_cwd.clone(), cx)),
                        ),
                ),
            ),
            TaskRow::ProcessHeader => row.pb_3().child(section_label("过程")),
            TaskRow::Item(k) => {
                let inner = match run.items.get(k) {
                    Some(ChatItem::Thinking { text, streaming, open, .. }) => {
                        Self::render_task_thought(task, ix, k, text, *streaming, *open, window, cx)
                    }
                    Some(ChatItem::Tool(c)) => {
                        self.render_task_tool(task, ix, k, c, &s.cwd, window, cx)
                    }
                    Some(ChatItem::User { text, .. }) => {
                        div().text_color(rgb(INK_SOFT)).child(text.clone())
                    }
                    Some(ChatItem::Agent(text)) => {
                        let streaming = running && k + 1 == run.items.len();
                        div().child(
                            TextView::markdown(("task-text", k), reading_markdown(text, streaming))
                                .style(markdown_style())
                                .markdown_extensions(crate::app::math::extensions())
                                .text_size(TEXT_BODY)
                                .text_color(rgb(INK))
                                .line_height(LEADING)
                                .on_link_click(link_handler(child_cwd.clone(), cx)),
                        )
                    }
                    _ => div(),
                };
                row.pb_3().child(inner)
            }
            TaskRow::ProcessIdle => {
                let label =
                    if run.items.is_empty() { "准备中…" } else { "等模型下一步…" };
                row.pb_3().child(step_line(motion::subagent_spinner()).child(label))
            }
            TaskRow::ProcessEmpty => row
                .pb_3()
                .child(div().text_size(TEXT_SMALL).text_color(rgb(INK_SOFT)).child("没有中间过程")),
            TaskRow::Report(k) => match run.items.get(k) {
                Some(ChatItem::Agent(text)) => row.pt_2().child(
                    div()
                        .v_flex()
                        .gap_2()
                        .child(section_label(if failed {
                            "部分报告"
                        } else {
                            "交回的报告"
                        }))
                        .child(
                            TextView::markdown("task-report", reading_markdown(text, false))
                                .style(markdown_style())
                                .markdown_extensions(crate::app::math::extensions())
                                .text_size(TEXT_BODY)
                                .text_color(rgb(INK))
                                .line_height(LEADING)
                                .on_link_click(link_handler(child_cwd, cx)),
                        ),
                ),
                _ => row,
            },
        };
        div().w_full().child(content).into_any_element()
    }

    /// 详情页里的一段思考：一行，点开看全文（同对话里的思考块，只是状态记在子任务里）。
    #[allow(clippy::too_many_arguments)]
    fn render_task_thought(
        task: &str,
        row_ix: usize,
        k: usize,
        text: &str,
        streaming: bool,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let has_text = !text.trim().is_empty();
        let task_id = task.to_string();
        let header = step_line(Icon::new(IconAll::Sparkles).size_3p5().text_color(rgb(INK_SOFT)))
            .id(("task-think-toggle", k))
            .when(has_text, |d| {
                d.cursor_pointer().hover(|d| d.text_color(rgb(INK))).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.task_view.pin_row(row_ix);
                        let active = this.active;
                        if let Some(ChatItem::Thinking { open, .. }) = this.sessions[active]
                            .subagents
                            .get_mut(&task_id)
                            .and_then(|r| r.items.get_mut(k))
                        {
                            *open = !*open;
                            cx.notify();
                        }
                    },
                ))
            })
            .child(if streaming {
                motion::shimmer_text("思考中…", INK_SOFT, INK).into_any_element()
            } else {
                div().child("思考").into_any_element()
            })
            .when(has_text, |d| {
                d.child(
                    Icon::new(if open { IconAll::ChevronDown } else { IconAll::ChevronRight })
                        .size_3(),
                )
            });
        let mut col = div().v_flex().child(header);
        let progress = motion::reveal_progress(("task-think", k), open && has_text, window, cx);
        if progress > 0. && has_text {
            let body = div()
                .pt_1()
                .pl(STEP_INDENT)
                .text_size(TEXT_SMALL)
                .text_color(rgb(INK_SOFT))
                .line_height(LEADING)
                .child(text.trim().to_string());
            col = col.child(Reveal::new(("task-think-body", k), progress, body));
        }
        col
    }

    /// 详情页里的一次工具调用：改了文件的画 diff，其余是工具行、有输出时点开看。
    #[allow(clippy::too_many_arguments)]
    fn render_task_tool(
        &self,
        task: &str,
        row_ix: usize,
        k: usize,
        card: &ToolCard,
        cwd: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let settle = motion::settle(("task-tool", k), card.phase != ToolPhase::Running, window, cx);
        if !card.diffs.is_empty() {
            return div().v_flex().gap_2().children(card.diffs.iter().enumerate().map(
                |(d, diff)| {
                    Self::render_diff(
                        diff,
                        cwd,
                        Some(DIFF_PREVIEW_ROWS),
                        None,
                        Some((100_000 + k * 8 + d, card, settle)),
                    )
                },
            ));
        }
        let has_output = card.can_open();
        let task_id = task.to_string();
        // 元素 ID 和对话里的工具行错开（详情页和对话不同时画，但下标空间不同）
        let line = Self::render_tool_line(100_000 + k, card, settle)
            .id(("task-tool-toggle", k))
            .when(has_output, |d| {
                d.cursor_pointer()
                    .hover(|d| d.text_color(rgb(INK)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.task_view.pin_row(row_ix);
                        let active = this.active;
                        if let Some(ChatItem::Tool(card)) = this.sessions[active]
                            .subagents
                            .get_mut(&task_id)
                            .and_then(|r| r.items.get_mut(k))
                        {
                            card.expanded = !card.expanded;
                            cx.notify();
                        }
                    }))
                    .child(
                        div().flex_shrink_0().child(
                            Icon::new(if card.expanded {
                                IconAll::ChevronDown
                            } else {
                                IconAll::ChevronRight
                            })
                            .size_3(),
                        ),
                    )
            });
        let mut col = div().v_flex().child(line);
        let progress =
            motion::reveal_progress(("task-tool", k), has_output && card.expanded, window, cx);
        if progress > 0. && has_output {
            col = col.child(Reveal::new(
                ("task-tool-body", k),
                progress,
                // 详情页的下标空间和对话错开，复制状态按 100_000 + k 记
                self.tool_output(100_000 + k, card, window, cx),
            ));
        }
        col
    }

    /// 调试钩子：CLAUDESKTOP_OPEN=subagent-card | subagent-page | subagent-page:scrolled | subagent-overview
    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn debug_subagent_preview(
        &mut self,
        mode: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use claudesktop_core::{KernelEvent, PlanEntryView};

        let active = self.active;
        let s = &mut self.sessions[active];
        if mode == "subagent-overview" {
            s.title = "并行像素怪兽验收".into();
            s.transcript.push(ChatItem::User {
                text: "并行推进 PVZ 关卡子模块并整理右侧栏展示".into(),
                images: Vec::new(),
                files: Default::default(),
            });
            s.begin_turn();
            s.apply_event(
                KernelEvent::PlanReplaced {
                    entries: vec![
                        PlanEntryView {
                            id: Some("u1".into()),
                            content: "u1 feat/graves-grid: 墓碑/陨石坑宿主系统 + 种植门禁".into(),
                            priority: "high".into(),
                            status: "completed".into(),
                        },
                        PlanEntryView {
                            id: Some("u2".into()),
                            content: "u2 feat/fog-gameplay: 路灯花/三叶草 + 雾的玩法侧".into(),
                            priority: "high".into(),
                            status: "in_progress".into(),
                        },
                        PlanEntryView {
                            id: Some("u3".into()),
                            content: "u3 feat/imitater-seedbar: 模仿者复制层".into(),
                            priority: "medium".into(),
                            status: "in_progress".into(),
                        },
                        PlanEntryView {
                            id: Some("u4".into()),
                            content: "u4 feat/lobbed-umbrella: 抛射僵尸 + 叶子保护伞".into(),
                            priority: "medium".into(),
                            status: "in_progress".into(),
                        },
                        PlanEntryView {
                            id: Some("u5".into()),
                            content: "u5 feat/bgm: 关卡 BGM (mo3 转码探路)".into(),
                            priority: "low".into(),
                            status: "pending".into(),
                        },
                        PlanEntryView {
                            id: None,
                            content: "收报告后按顺序合并、接线、全量测试、推送".into(),
                            priority: "low".into(),
                            status: "pending".into(),
                        },
                    ],
                },
                None,
            );
            for (task_id, agent, prompt) in [
                (
                    "sub-alpha",
                    EXPLORE,
                    "你是 5 个并行 subagent 之一 (u2)，负责 PVZ 雾效玩法与三叶草吹散逻辑",
                ),
                (
                    "sub-beta",
                    GENERAL,
                    "你是 5 个并行 subagent 之一 (u3)，负责 PVZ 模仿者变身与卡槽冷却同步",
                ),
                (
                    "sub-gamma",
                    GENERAL,
                    "你是 5 个并行 subagent 之一 (u4)，负责 PVZ 投石车僵尸与保护伞格挡",
                ),
                (
                    "sub-delta",
                    EXPLORE,
                    "你是 5 个并行 subagent 之一 (u5)，负责 mo3 音频解码与关卡背景音乐切换",
                ),
            ] {
                s.apply_event(
                    KernelEvent::ToolCallStarted {
                        id: task_id.into(),
                        title: prompt.into(),
                        status: "in_progress".into(),
                        kind: "subagent".into(),
                        parent: None,
                    },
                    None,
                );
                s.apply_event(
                    KernelEvent::SubagentStarted {
                        todo_id: None,
                        task: task_id.into(),
                        agent: agent.into(),
                        prompt: prompt.into(),
                    },
                    None,
                );
            }
            // 让其中一个处于等待用户确认，展示等待帧（含右上角小黄点 / 歪头）
            s.apply_event(
                KernelEvent::PermissionRequest {
                    id: 1,
                    title: "运行 cargo test".into(),
                    tool: Some("sub-delta/bash".into()),
                    options: vec![],
                    hunks: None,
                },
                None,
            );
            self.open_pane(super::pane::PaneKind::Overview, window, cx);
            cx.notify();
            return;
        }
        s.title = "子任务视觉验收".into();
        s.transcript.push(ChatItem::User {
            text: "请并发调研主会话滚动机制、token 统计与子任务详情页架构".into(),
            images: Vec::new(),
            files: Default::default(),
        });
        s.begin_turn();

        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "t-done".into(),
                title: "调研滚动机制（explore）".into(),
                status: "in_progress".into(),
                kind: "subagent".into(),
                parent: None,
            },
            None,
        );
        s.apply_event(
            KernelEvent::SubagentStarted {
                todo_id: None,
                task: "t-done".into(),
                agent: EXPLORE.into(),
                prompt: "梳理主对话虚拟列表 `ListState`、平滑滚轮 `WheelInput`、吸附带状态机与回到底部按钮的协作方式，列出所有可复用的模块和边界条件。".into(),
            },
            None,
        );
        for i in 1..=18 {
            let call_id = format!("c{i}");
            s.apply_event(
                KernelEvent::ToolCallStarted {
                    id: call_id.clone(),
                    title: format!("Read apps/desktop/src/app/content.rs#{i}"),
                    status: "in_progress".into(),
                    kind: "read".into(),
                    parent: Some("t-done".into()),
                },
                None,
            );
            s.apply_event(
                KernelEvent::ToolCallUpdated {
                    id: format!("t-done/{call_id}"),
                    title: None,
                    status: Some("completed".into()),
                    raw_output: Some(format!(
                        "已读取第 {i} 段滚动与列表代码，确认 ListState 与 WheelInput 协同方式"
                    )),
                    output: Some(format!(
                        "line {i}: list_distance_to_end / follow_step / wheel_by"
                    )),
                },
                None,
            );
            s.apply_event(
                KernelEvent::SubagentChunk {
                    task: "t-done".into(),
                    text: format!("分析第 {i} 步：检查滚动视口与高度测量指纹。\n"),
                    thought: i % 3 == 1,
                },
                None,
            );
        }
        s.apply_event(
            KernelEvent::SubagentFinished {
                task: "t-done".into(),
                outcome: SubagentOutcome::Completed,
                reason: "end_turn".into(),
                report: Some("已完成主页面滚动管线梳理：建议复用 `ScrollFollow`、`WheelInput` 与 `render_jump_button`，同时将页头固定在滚动视口之外。".into()),
                input_tokens: 14_200,
                output_tokens: 2_380,
                reasoning_tokens: 640,
            },
            None,
        );

        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "t-run".into(),
                title: "排查网关用量归属（general-purpose）".into(),
                status: "in_progress".into(),
                kind: "subagent".into(),
                parent: None,
            },
            None,
        );
        s.apply_event(
            KernelEvent::SubagentStarted {
                todo_id: None,
                task: "t-run".into(),
                agent: GENERAL.into(),
                prompt: "核对子任务每步请求上报的 token 数如何路由回对应卡片。".into(),
            },
            None,
        );
        s.apply_event(
            KernelEvent::ToolCallStarted {
                id: "r1".into(),
                title: "Grep UsageUpdated".into(),
                status: "in_progress".into(),
                kind: "search".into(),
                parent: Some("t-run".into()),
            },
            None,
        );
        s.apply_event(
            KernelEvent::UsageUpdated {
                input_tokens: 4_820,
                output_tokens: 610,
                reasoning_tokens: 120,
                context_tokens: 0,
                cache_read_tokens: 0,
                task: Some("t-run".into()),
            },
            None,
        );

        if mode.starts_with("subagent-page") {
            self.open_task("t-done".into(), cx);
            if mode == "subagent-page:scrolled" {
                self.task_view.debug_scroll_top_unseen = true;
            }
        } else {
            s.transcript.push(ChatItem::Agent(
                "两个子代理正在/已完成协同调查，主对话卡片上方可直接看到各自的 token 消耗统计。"
                    .into(),
            ));
            s.close_turn();
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(arg: &str, phase: ToolPhase, result: &str) -> ToolCard {
        ToolCard {
            id: Some("t1".into()),
            kind: "think".into(),
            name: "Task".into(),
            arg: arg.to_string().into(),
            result: result.to_string().into(),
            output: SharedString::default(),
            content: SharedString::default(),
            phase,
            diffs: Vec::new(),
            expanded: false,
            task: true,
            grant: None,
            images: Vec::new(),
        }
    }

    #[core::prelude::v1::test]
    fn title_drops_the_agent_suffix() {
        let c = card("找秘密（scout）", ToolPhase::Running, "");
        assert_eq!(task_title(&c, "scout").as_ref(), "找秘密");
        // 不知道角色时原样显示
        assert_eq!(task_title(&c, "").as_ref(), "找秘密（scout）");
        assert_eq!(task_title(&card("", ToolPhase::Running, ""), "").as_ref(), "子任务");
        assert_eq!(agent_label(GENERAL).as_deref(), Some("通用"));
        assert_eq!(agent_label(EXPLORE).as_deref(), Some("调研"));
        assert_eq!(agent_label(""), None);
    }

    #[core::prelude::v1::test]
    fn progress_says_what_it_is_doing_then_the_result() {
        let mut run = SubagentRun::default();
        let running = card("找", ToolPhase::Running, "");
        assert_eq!(task_progress(&running, Some(&run)), "准备中…");
        let mut read = card("notes.txt", ToolPhase::Running, "");
        read.name = "Read".into();
        run.items.push(ChatItem::Tool(read));
        assert_eq!(task_progress(&running, Some(&run)), "Read notes.txt · 1 次工具调用");
        run.items.push(ChatItem::Agent("秘密是 42".into()));
        assert_eq!(task_progress(&running, Some(&run)), "正在写报告… · 1 次工具调用");
        let done = card("找", ToolPhase::Done, "秘密是 42");
        assert_eq!(task_progress(&done, Some(&run)), "秘密是 42 · 1 次工具调用");
        assert_eq!(task_progress(&card("找", ToolPhase::Failed, ""), None), "失败");
    }

    #[core::prelude::v1::test]
    fn task_token_meta_formats_reported_and_estimated_usage() {
        let mut run = SubagentRun::default();
        assert_eq!(task_token_meta(&run, false), None);

        run.streamed.push("abcdefgh"); // 2 tokens
        assert_eq!(
            task_token_meta(&run, true),
            Some(("≈ 2 token".into(), Some("输出估算（等待端点上报用量）".into())))
        );
        assert_eq!(task_token_meta(&run, false), None);

        run.streamed.clear();
        run.usage =
            crate::session::TurnUsage { input: 1200, output: 340, reasoning: 120, reported: true };
        assert_eq!(
            task_token_meta(&run, false),
            Some(("1,540 token".into(), Some("输入 1,200 · 输出 340 · 含思考 120 token".into())))
        );
    }
}
