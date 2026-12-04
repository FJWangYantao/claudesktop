//! 当前会话的活跃子代理。历史结果从对话里的子任务卡片回看。

use super::{ClaudesktopPane, PaneKind};
use crate::app::subagent_view::{TaskStatus, task_token_meta};
use crate::app::{ChatApp, motion};
use crate::assets::SUBAGENT_SPECIES;
use crate::model::{ChatItem, PlanRow, ToolCard};
use crate::session::{Session, SubagentRun};
use crate::theme::rgb;
use crate::theme::*;
use gpui_base::dock::{Panel, PanelEvent, PanelState};
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const SIDEBAR_TITLE_MAX_WIDTH: usize = 26;

pub(super) struct SidebarSubagent<'a> {
    pub id: &'a str,
    pub card: &'a ToolCard,
    pub run: &'a SubagentRun,
    pub status: TaskStatus,
    pub opacity: f32,
    pub species: usize,
    pub phase: usize,
    pub short_title: SharedString,
    pub full_title: SharedString,
}

fn char_width(ch: char) -> usize {
    if ch.is_ascii() { 1 } else { 2 }
}

fn display_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

fn clean_task_card_title(card: &ToolCard, agent: &str) -> String {
    let mut arg = card.arg.trim();
    loop {
        let trimmed = arg.strip_suffix("（独立 worktree）").unwrap_or(arg).trim();
        let trimmed = if !agent.is_empty() {
            trimmed.strip_suffix(&format!("（{agent}）")).unwrap_or(trimmed).trim()
        } else {
            trimmed
        };
        if trimmed.len() == arg.len() {
            break;
        }
        arg = trimmed;
    }
    if arg.is_empty()
        || matches!(arg, "子代理" | "子任务")
        || arg.eq_ignore_ascii_case("task")
        || arg.eq_ignore_ascii_case("subagent")
    {
        String::new()
    } else {
        arg.to_string()
    }
}

fn normalize_line(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty()
        || (raw.chars().count() >= 3 && raw.chars().all(|ch| matches!(ch, '-' | '=' | '*' | '_')))
    {
        return None;
    }
    let mut line = raw.trim_start_matches('#').trim_start();
    for prefix in ["- ", "* ", "> "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            line = rest.trim_start();
            break;
        }
    }
    if let Some(dot) = line.find(". ").filter(|&i| i > 0 && i <= 3)
        && line[..dot].chars().all(|ch| ch.is_ascii_digit())
    {
        line = line[dot + 2..].trim_start();
    }
    let cleaned: String = line.chars().filter(|&ch| ch != '`').collect();
    let cleaned = cleaned.replace("**", "").replace("__", "");
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

fn normalize_single_line(text: &str) -> String {
    text.lines().find_map(normalize_line).unwrap_or_default()
}

fn trim_leading_connectors(s: &str) -> &str {
    s.trim_start_matches(|ch: char| {
        ch.is_whitespace() || matches!(ch, '，' | ',' | '、' | '：' | ':' | '-' | '—' | '/' | '·')
    })
}

fn extract_leading_tag(s: &str) -> (Option<String>, &str) {
    let trimmed = s.trim_start();
    for (open, close) in [('(', ')'), ('（', '）'), ('[', ']'), ('【', '】')] {
        if let Some(after_open) = trimmed.strip_prefix(open)
            && let Some(end) = after_open.find(close)
        {
            let tag = after_open[..end].trim();
            let count = tag.chars().count();
            if (1..=8).contains(&count) && !tag.chars().any(char::is_whitespace) {
                return (Some(tag.to_string()), &after_open[end + close.len_utf8()..]);
            }
        }
    }
    (None, trimmed)
}

fn strip_boilerplate_prefix(s: &str) -> (Option<String>, String) {
    let mut cur = s.trim();
    let mut tag = None;

    if cur.starts_with("你是")
        && let Some(pos) = cur.find("之一")
    {
        let prefix_part = &cur[..pos];
        let lower = prefix_part.to_ascii_lowercase();
        if prefix_part.chars().count() <= 24
            && (lower.contains("subagent")
                || prefix_part.contains("子代理")
                || prefix_part.contains("助手")
                || prefix_part.contains("并行"))
        {
            let after = &cur[pos + "之一".len()..];
            let (found_tag, rest) = extract_leading_tag(after);
            let rest = trim_leading_connectors(rest);
            let rest = rest
                .strip_prefix("主要负责")
                .or_else(|| rest.strip_prefix("负责"))
                .or_else(|| rest.strip_prefix("主要处理"))
                .or_else(|| rest.strip_prefix("处理"))
                .unwrap_or(rest);
            let rest = trim_leading_connectors(rest);
            if !rest.is_empty() {
                tag = found_tag;
                cur = rest;
            }
        }
    }

    const ZH_PREFIXES: &[&str] = &[
        "请你",
        "请帮我",
        "请帮忙",
        "帮我",
        "帮忙",
        "现在需要你",
        "你需要",
        "请",
        "主要负责",
        "负责",
        "任务：",
        "任务:",
        "目标：",
        "目标:",
    ];
    const EN_PREFIXES: &[&str] = &[
        "you are a subagent tasked with ",
        "you are a subagent ",
        "your task is to ",
        "please ",
        "help me ",
        "task: ",
        "goal: ",
    ];

    loop {
        let before = cur;
        for prefix in ZH_PREFIXES {
            if let Some(rest) = cur.strip_prefix(prefix) {
                let rest = trim_leading_connectors(rest);
                if !rest.is_empty() {
                    cur = rest;
                    break;
                }
            }
        }
        let lower = cur.to_ascii_lowercase();
        for prefix in EN_PREFIXES {
            if lower.starts_with(prefix) {
                let rest = trim_leading_connectors(&cur[prefix.len()..]);
                if !rest.is_empty() {
                    cur = rest;
                    break;
                }
            }
        }
        if cur == before {
            break;
        }
    }

    (tag, cur.to_string())
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')
}

fn strip_shared_prefixes(items: &mut [String]) {
    if items.len() < 2 {
        return;
    }
    for _ in 0..2 {
        let orig = items.to_vec();
        let mut changed = false;
        for (i, slot) in items.iter_mut().enumerate() {
            let mut best_lcp = 0usize;
            for (j, other) in orig.iter().enumerate() {
                if i == j {
                    continue;
                }
                let lcp = orig[i].chars().zip(other.chars()).take_while(|(a, b)| a == b).count();
                best_lcp = best_lcp.max(lcp);
            }
            if best_lcp < 4 {
                continue;
            }
            let chars: Vec<(usize, char)> = orig[i].char_indices().collect();
            let mut cut = best_lcp.min(chars.len());
            // 不把英文单词或标识符从中间劈断
            while cut > 0
                && cut < chars.len()
                && is_ident_char(chars[cut - 1].1)
                && is_ident_char(chars[cut].1)
            {
                cut -= 1;
            }
            // 不落在未闭合的括号里
            let mut depth = 0usize;
            let mut safe_cut = 0usize;
            for (idx, (_, ch)) in chars.iter().take(cut).enumerate() {
                if matches!(ch, '(' | '（' | '[' | '【') {
                    depth += 1;
                } else if matches!(ch, ')' | '）' | ']' | '】') {
                    depth = depth.saturating_sub(1);
                }
                if depth == 0 {
                    safe_cut = idx + 1;
                }
            }
            if depth > 0 {
                cut = safe_cut;
            }
            if cut == 0 {
                continue;
            }
            let byte_idx = chars.get(cut).map_or(orig[i].len(), |(b, _)| *b);
            let mut rest = trim_leading_connectors(&orig[i][byte_idx..]);
            for connector in ["主要负责", "负责", "的"] {
                if let Some(after) = rest.strip_prefix(connector) {
                    let after = trim_leading_connectors(after);
                    if after.chars().count() >= 2 {
                        rest = after;
                        break;
                    }
                }
            }
            if rest.chars().count() >= 2 {
                *slot = rest.to_string();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

fn truncate_display_width(s: &str, max_width: usize) -> String {
    if display_width(s) <= max_width {
        return s.to_string();
    }
    for sep in ["。", "；", "！", "？", " — "] {
        if let Some(pos) = s.find(sep) {
            let head = s[..pos].trim_end();
            let w = display_width(head);
            if w >= 8 && w <= max_width {
                return head.to_string();
            }
        }
    }
    let limit = max_width.saturating_sub(char_width('…'));
    let mut width = 0usize;
    let mut end_byte = 0usize;
    let mut last_space_byte = None;
    let mut last_space_width = 0usize;
    for (idx, ch) in s.char_indices() {
        let w = char_width(ch);
        if width + w > limit {
            break;
        }
        width += w;
        end_byte = idx + ch.len_utf8();
        if ch == ' ' {
            last_space_byte = Some(idx);
            last_space_width = width;
        }
    }
    if end_byte < s.len()
        && let Some(prev) = s[..end_byte].chars().next_back()
        && let Some(next) = s[end_byte..].chars().next()
        && prev.is_ascii_alphanumeric()
        && next.is_ascii_alphanumeric()
        && let Some(space_idx) = last_space_byte
        && last_space_width >= limit / 2
    {
        end_byte = space_idx;
    }
    let prefix = s[..end_byte].trim_end();
    if prefix.is_empty() { s.to_string() } else { format!("{prefix}…") }
}

fn card_copies_prompt(clean_card: &str, first_prompt_line: &str) -> bool {
    if first_prompt_line.starts_with(clean_card) {
        return true;
    }
    if let Some(stem) = clean_card.strip_suffix('…').or_else(|| clean_card.strip_suffix("...")) {
        let stem = stem.trim_end();
        if stem.chars().count() >= 4 && first_prompt_line.starts_with(stem) {
            return true;
        }
    }
    false
}

fn pick_distinct_prompt_line(
    idx: usize,
    prompt_indices: &[usize],
    prompt_lines: &[Vec<String>],
) -> String {
    let lines = &prompt_lines[idx];
    let Some(first) = lines.first() else {
        return String::new();
    };
    if prompt_indices.len() < 2 {
        return first.clone();
    }
    for (line_ix, line) in lines.iter().enumerate() {
        let all_same = prompt_indices
            .iter()
            .filter(|&&other| other != idx)
            .all(|&other| prompt_lines[other].get(line_ix) == Some(line));
        if !all_same {
            return line.clone();
        }
    }
    first.clone()
}

/// 为右侧栏并行子代理生成简短、互异且不超宽的标题，并返回 `(short_title, full_title)`。
pub(super) fn compose_sidebar_titles(
    entries: &[(&ToolCard, &SubagentRun)],
    plan_rows: &[PlanRow],
) -> Vec<(SharedString, SharedString)> {
    let prompt_lines: Vec<Vec<String>> = entries
        .iter()
        .map(|(_, run)| run.prompt.lines().filter_map(normalize_line).take(16).collect())
        .collect();
    let mut fulls = Vec::with_capacity(entries.len());
    let mut candidates: Vec<Option<String>> = Vec::with_capacity(entries.len());
    let mut prompt_indices = Vec::new();

    for (i, &(card, run)) in entries.iter().enumerate() {
        let clean_card = normalize_single_line(&clean_task_card_title(card, &run.agent));
        let first_prompt_line = prompt_lines[i].first().map(String::as_str).unwrap_or("");
        let card_is_distinct = !clean_card.is_empty()
            && (first_prompt_line.is_empty()
                || !card_copies_prompt(&clean_card, first_prompt_line));

        let full = if !run.prompt.trim().is_empty() {
            if card_is_distinct {
                format!("{clean_card} — {}", run.prompt.trim())
            } else {
                run.prompt.trim().to_string()
            }
        } else if !clean_card.is_empty() {
            clean_card.clone()
        } else if !card.arg.trim().is_empty() {
            card.arg.trim().to_string()
        } else {
            "子代理".to_string()
        };
        fulls.push(SharedString::from(full));

        let todo_text = run
            .todo_id
            .as_deref()
            .and_then(|id| plan_rows.iter().find(|row| row.id.as_deref() == Some(id)))
            .map(|todo| normalize_single_line(&todo.text))
            .filter(|text| !text.is_empty());

        let candidate = if card_is_distinct {
            Some(clean_card)
        } else if let Some(text) = todo_text {
            Some(text)
        } else if !prompt_lines[i].is_empty() {
            prompt_indices.push(i);
            None
        } else if !clean_card.is_empty() {
            Some(clean_card)
        } else {
            Some("子代理".to_string())
        };
        candidates.push(candidate);
    }

    let mut tags: Vec<Option<String>> = Vec::with_capacity(entries.len());
    let mut bodies: Vec<String> = Vec::with_capacity(entries.len());
    for (i, candidate) in candidates.into_iter().enumerate() {
        let raw = candidate
            .unwrap_or_else(|| pick_distinct_prompt_line(i, &prompt_indices, &prompt_lines));
        let (tag, body) = strip_boilerplate_prefix(&raw);
        tags.push(tag);
        bodies.push(body);
    }

    strip_shared_prefixes(&mut bodies);

    tags.into_iter()
        .zip(bodies)
        .zip(fulls)
        .map(|((tag, body), full)| {
            let joined = match tag {
                Some(tag) if !body.starts_with(&tag) => format!("{tag} · {body}"),
                _ => body,
            };
            let short = if joined.is_empty() {
                SharedString::from("子代理")
            } else {
                SharedString::from(truncate_display_width(&joined, SIDEBAR_TITLE_MAX_WIDTH))
            };
            (short, full)
        })
        .collect()
}

fn fnv1a_pair(seed: &str, id: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in seed.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// 按创建顺序（`all_ids_newest_first` 从尾到头）为整场会话的子代理分配物种和错峰相位：
/// 同一会话连续 24 个不重复轮换，满池后再开启下一轮，且同一子代理全生命周期保持同一只。
pub(super) fn assign_subagent_monsters<'a>(
    session_seed: &str,
    all_ids_newest_first: &[&'a str],
) -> HashMap<&'a str, (usize, usize)> {
    let mut assigned = HashMap::with_capacity(all_ids_newest_first.len());
    let mut used = [false; SUBAGENT_SPECIES];
    let mut used_count = 0usize;
    for &id in all_ids_newest_first.iter().rev() {
        if assigned.contains_key(id) {
            continue;
        }
        if used_count == SUBAGENT_SPECIES {
            used = [false; SUBAGENT_SPECIES];
            used_count = 0;
        }
        let h = fnv1a_pair(session_seed, id);
        let preferred = (h as usize) % SUBAGENT_SPECIES;
        let phase = ((h >> 16) as usize) % 6;
        let species = (0..SUBAGENT_SPECIES)
            .map(|step| (preferred + step) % SUBAGENT_SPECIES)
            .find(|&candidate| !used[candidate])
            .unwrap_or(preferred);
        used[species] = true;
        used_count += 1;
        assigned.insert(id, (species, phase));
    }
    assigned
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

pub(super) fn subagent_monster_avatar(species: usize, status: TaskStatus, phase: usize) -> Div {
    let avatar = div()
        .size(rems(1.375))
        .flex_shrink_0()
        .when(matches!(status, TaskStatus::Failed | TaskStatus::Cancelled), |d| d.opacity(0.65));
    if motion::reduced() || !cfg!(windows) || !needs_monster_animation(status) {
        let frame = monster_frame(status, 0, phase, true);
        return avatar.child(img(crate::assets::subagent_sprite_image(species, frame)).size_full());
    }
    // 同一张图在六拍中可以出现多次，只提交一份带可见节拍的图元。
    let mut masks = [0u32; crate::assets::SUBAGENT_FRAMES];
    for tick in 0..6 {
        masks[monster_frame(status, tick, phase, false)] |= 1 << tick;
    }
    avatar.child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (frame, mask) in
                    masks.iter().copied().enumerate().filter(|(_, mask)| *mask != 0)
                {
                    let image = crate::assets::subagent_sprite_image(species, frame);
                    if let Err(error) = window.paint_sprite_phase(bounds, image, mask) {
                        eprintln!("子代理头像绘制失败：{error}");
                    }
                }
            },
        )
        .size_full(),
    )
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
    let mut all_ids = Vec::new();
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
                all_ids.push(id);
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
                rows.push(SidebarSubagent {
                    id,
                    card,
                    run,
                    status,
                    opacity,
                    species: 0,
                    phase: 0,
                    short_title: SharedString::default(),
                    full_title: SharedString::default(),
                });
            }
            _ => {}
        }
    }
    let session_seed: Cow<'_, str> = match session.meta.as_ref().map(|m| m.id.as_str()) {
        Some(id) if !id.is_empty() => Cow::Borrowed(id),
        _ => Cow::Owned(session.token.to_string()),
    };
    let assigned = assign_subagent_monsters(&session_seed, &all_ids);
    let title_entries: Vec<(&ToolCard, &SubagentRun)> =
        rows.iter().map(|row| (row.card, row.run)).collect();
    let titles = compose_sidebar_titles(&title_entries, session.latest_plan_rows());
    for (row, (short_title, full_title)) in rows.iter_mut().zip(titles) {
        if let Some(&(species, phase)) = assigned.get(row.id) {
            row.species = species;
            row.phase = phase;
        }
        row.short_title = short_title;
        row.full_title = full_title;
    }
    if animating {
        window.request_animation_frame();
    }
    rows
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

pub(super) fn subagent_context_label(run: &SubagentRun, active: bool) -> Option<String> {
    let (tokens, reported) = run.live_context_tokens(active);
    if tokens == 0 {
        return None;
    }
    let short = crate::usage::short_tokens(tokens);
    Some(if reported { short } else { format!("~{short}") })
}

pub(super) fn subagent_row_tooltip(
    full_title: &str,
    status: TaskStatus,
    run: &SubagentRun,
) -> String {
    let active = status.is_active();
    let mut meta = vec![status.label().to_string()];
    if let Some(ctx) = subagent_context_label(run, active) {
        meta.push(format!("上下文 {ctx}"));
    }
    if let Some((total, _)) = task_token_meta(run, active) {
        meta.push(format!("累计 {total}"));
    }
    format!("{full_title}\n{}", meta.join(" · "))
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
        let rows = rows.into_iter().map(
            |SidebarSubagent {
                 id,
                 run,
                 status,
                 opacity,
                 species,
                 phase,
                 short_title,
                 full_title,
                 ..
             }| {
                let task = id.to_owned();
                let id = ElementId::Name(format!("subagent-row-{}-{id}", session.token).into());
                let ctx_label = subagent_context_label(run, status.is_active());
                let tip = subagent_row_tooltip(&full_title, status, run);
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
                    .child(subagent_monster_avatar(species, status, phase))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(TEXT_SMALL)
                            .font_weight(FontWeight::MEDIUM)
                            .child(short_title),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .text_size(TEXT_META)
                            .text_color(rgb(INK_SOFT))
                            .font_features(tabular_nums())
                            .when_some(ctx_label, |d, label| d.child(label))
                            .child(
                                Icon::new(IconAll::ChevronRight)
                                    .size_3()
                                    .text_color(rgb(INK_FAINT)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_task(task.clone(), cx)))
            },
        );
        div()
            .id("subagent-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(div().v_flex().p_2().children(rows))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[core::prelude::v1::test]
    fn assign_monsters_deduplicates_full_pool_and_keeps_existing_stable() {
        let owned: Vec<String> =
            (1..=SUBAGENT_SPECIES).rev().map(|i| format!("task-{i}")).collect();
        let ids: Vec<&str> = owned.iter().map(String::as_str).collect();
        let assigned = assign_subagent_monsters("sess-alpha", &ids);
        assert_eq!(assigned.len(), SUBAGENT_SPECIES);
        let unique: HashSet<usize> = assigned.values().map(|(s, _)| *s).collect();
        assert_eq!(unique.len(), SUBAGENT_SPECIES, "整轮 {SUBAGENT_SPECIES} 个子代理物种应互异");

        // 新插入第 25 个在最前面时开启下一轮，前 24 个保持各自原来的物种不变
        let mut with_new = vec!["task-25"];
        with_new.extend_from_slice(&ids);
        let assigned_new = assign_subagent_monsters("sess-alpha", &with_new);
        for id in &ids {
            assert_eq!(assigned_new.get(id), assigned.get(id));
        }
        assert!(assigned_new.contains_key("task-25"));
    }

    #[core::prelude::v1::test]
    fn assign_monsters_varies_across_sessions() {
        let ids = ["task-4", "task-3", "task-2", "task-1"];
        let first: Vec<usize> = {
            let map = assign_subagent_monsters("sess-a", &ids);
            ids.iter().map(|id| map[id].0).collect()
        };
        let second: Vec<usize> = {
            let map = assign_subagent_monsters("sess-b", &ids);
            ids.iter().map(|id| map[id].0).collect()
        };
        assert_ne!(first, second, "不同会话即使使用相同 task ID 也应分配不同怪兽组合");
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

    fn test_card(arg: &str) -> ToolCard {
        ToolCard {
            id: Some("t".into()),
            kind: "subagent".into(),
            name: "Task".into(),
            arg: arg.to_string().into(),
            result: SharedString::default(),
            output: SharedString::default(),
            content: SharedString::default(),
            phase: crate::model::ToolPhase::Running,
            diffs: Vec::new(),
            expanded: false,
            task: true,
            grant: None,
            images: Vec::new(),
        }
    }

    fn test_run(agent: &str, prompt: &str, todo_id: Option<&str>) -> SubagentRun {
        let mut run = SubagentRun::default();
        run.agent = agent.to_string().into();
        run.prompt = prompt.to_string().into();
        run.todo_id = todo_id.map(str::to_owned);
        run
    }

    #[core::prelude::v1::test]
    fn short_title_prefers_concise_card_description_and_strips_suffixes() {
        let card1 = test_card("雾效玩法（独立 worktree）");
        let run1 = test_run(
            "general-purpose",
            "你是 5 个并行 subagent 之一 (u2)，负责 PVZ 雾效玩法与三叶草吹散逻辑，请先读取 src/fog.rs 并补充单元测试。",
            None,
        );
        let card2 = test_card("排查滚动事件（explore）");
        let run2 =
            test_run("explore", "帮我检查 crates/core 与 apps/desktop 里所有的滚动监听器。", None);
        let titles = compose_sidebar_titles(&[(&card1, &run1), (&card2, &run2)], &[]);
        assert_eq!(titles[0].0.as_ref(), "雾效玩法");
        assert_eq!(titles[1].0.as_ref(), "排查滚动事件");
        assert!(titles[0].1.contains("雾效玩法"));
        assert!(titles[0].1.contains("三叶草吹散逻辑"));
    }

    #[core::prelude::v1::test]
    fn short_title_strips_shared_prefix_and_keeps_tag() {
        let p2 = "你是 5 个并行 subagent 之一 (u2)，负责 PVZ 雾效玩法与三叶草吹散逻辑";
        let p3 = "你是 5 个并行 subagent 之一 (u3)，负责 PVZ 模仿者变身与卡槽冷却同步";
        let p4 = "你是 5 个并行 subagent 之一 (u4)，负责 PVZ 投石车僵尸与保护伞格挡";
        let p5 = "你是 5 个并行 subagent 之一 (u5)，负责 mo3 音频解码与关卡背景音乐切换";
        let cards = [test_card(p2), test_card(p3), test_card(p4), test_card(p5)];
        let runs = [
            test_run("explore", p2, None),
            test_run("general-purpose", p3, None),
            test_run("general-purpose", p4, None),
            test_run("explore", p5, None),
        ];
        let entries: Vec<_> = cards.iter().zip(runs.iter()).collect();
        let titles = compose_sidebar_titles(&entries, &[]);
        let shorts: Vec<&str> = titles.iter().map(|(s, _)| s.as_ref()).collect();
        assert_eq!(
            shorts,
            vec![
                "u2 · 雾效玩法与三叶草吹…",
                "u3 · 模仿者变身与卡槽冷…",
                "u4 · 投石车僵尸与保护伞…",
                "u5 · mo3 音频解码与关卡…",
            ]
        );
        for (short, _) in &titles {
            assert!(display_width(short.as_ref()) <= SIDEBAR_TITLE_MAX_WIDTH, "{short}");
        }
    }

    #[core::prelude::v1::test]
    fn short_title_falls_back_to_todo_and_truncates_long_single_prompt() {
        let plan = vec![PlanRow {
            id: Some("todo-1".into()),
            text: "实现设置页字号切换热更新与持久化".into(),
            status: crate::model::PlanStatus::InProgress,
        }];
        let card_todo = test_card("你是子代理，请完成以下极其冗长的通用提示词前缀任务");
        let run_todo = test_run(
            "general-purpose",
            "你是子代理，请完成以下极其冗长的通用提示词前缀任务，具体要求如下……",
            Some("todo-1"),
        );
        let card_single = test_card("");
        let run_single = test_run(
            "",
            "请帮我全面排查并重构整个工作区面板在窄窗口与高分屏下的拖拽宽度记忆问题，谢谢。",
            None,
        );
        let titles =
            compose_sidebar_titles(&[(&card_todo, &run_todo), (&card_single, &run_single)], &plan);
        assert_eq!(titles[0].0.as_ref(), "实现设置页字号切换热更新…");
        assert!(!titles[1].0.starts_with("请帮我"), "应剥离通用套话前缀: {}", titles[1].0);
        assert!(titles[1].0.starts_with("全面排查并重构"), "{}", titles[1].0);
        assert!(display_width(titles[1].0.as_ref()) <= SIDEBAR_TITLE_MAX_WIDTH, "{}", titles[1].0);
    }

    #[core::prelude::v1::test]
    fn short_title_keeps_long_explicit_card_descriptions_over_shared_prompt_header() {
        let shared_header = "项目路径：D:/360MoveData/Users/asus/Desktop/reverse_plantvszoombie";
        let descs = [
            "组A：花园剩余场景补基准（蘑菇园/水族馆/智慧树）",
            "组B：挑战模式C类道具逐项取证 0x25/0x26/0x27/0x29/0x2A",
            "组B：挑战模式C类道具逐项取证 0x2C/0x2F/0x31/0x47/0x48",
            "组C：战斗内视觉验收可复现重放机制",
        ];
        let cards =
            [test_card(descs[0]), test_card(descs[1]), test_card(descs[2]), test_card(descs[3])];
        let runs = [
            test_run(
                "general-purpose",
                &format!("{shared_header}\n补齐花园其余场景基线截图"),
                None,
            ),
            test_run(
                "general-purpose",
                &format!("{shared_header}\n核对挑战模式 C 类道具前五项"),
                None,
            ),
            test_run(
                "general-purpose",
                &format!("{shared_header}\n核对挑战模式 C 类道具后五项"),
                None,
            ),
            test_run(
                "general-purpose",
                &format!("{shared_header}\n搭建战斗内可复现重放验收"),
                None,
            ),
        ];
        let entries: Vec<_> = cards.iter().zip(runs.iter()).collect();
        let titles = compose_sidebar_titles(&entries, &[]);
        let shorts: Vec<&str> = titles.iter().map(|(s, _)| s.as_ref()).collect();

        let unique: HashSet<&str> = shorts.iter().copied().collect();
        assert_eq!(unique.len(), 4, "4 个子代理短标题应互不相同: {shorts:?}");
        for (idx, (short, full)) in titles.iter().enumerate() {
            assert!(!short.starts_with("项目路径"), "不应回退到共享项目路径首行: {short}");
            assert!(
                display_width(short.as_ref()) <= SIDEBAR_TITLE_MAX_WIDTH,
                "超出侧栏宽度限制: {short}"
            );
            assert!(full.contains(descs[idx]), "完整标题应包含 description: {full}");
        }
        assert!(shorts[0].starts_with("组A"), "{shorts:?}");
        assert!(shorts[1].contains("0x25"), "{shorts:?}");
        assert!(shorts[2].contains("0x2C"), "{shorts:?}");
        assert!(shorts[3].starts_with("组C"), "{shorts:?}");
    }

    #[core::prelude::v1::test]
    fn short_title_skips_shared_leading_prompt_lines_when_card_has_no_distinct_description() {
        let cards = [test_card(""), test_card("子代理"), test_card("")];
        let runs = [
            test_run(
                "general-purpose",
                "项目路径：D:/360MoveData/Users/asus/Desktop/demo\n请遵守约定\n排查音频解码卡顿",
                None,
            ),
            test_run(
                "general-purpose",
                "项目路径：D:/360MoveData/Users/asus/Desktop/demo\n请遵守约定\n修复存档读写校验",
                None,
            ),
            test_run(
                "general-purpose",
                "项目路径：D:/360MoveData/Users/asus/Desktop/demo\n请遵守约定\n补充战斗结算单测",
                None,
            ),
        ];
        let entries: Vec<_> = cards.iter().zip(runs.iter()).collect();
        let titles = compose_sidebar_titles(&entries, &[]);
        let shorts: Vec<&str> = titles.iter().map(|(s, _)| s.as_ref()).collect();
        assert_eq!(shorts, vec!["排查音频解码卡顿", "修复存档读写校验", "补充战斗结算单测"]);
    }

    #[core::prelude::v1::test]
    fn subagent_context_label_formats_estimated_reported_and_completed_states() {
        let mut run = SubagentRun::default();
        assert_eq!(subagent_context_label(&run, true), None);

        // 尚未收到端点上报时，用流式估算并带 `~` 前缀
        run.streamed.push(&"a".repeat(1_680));
        assert_eq!(subagent_context_label(&run, true).as_deref(), Some("~420"));

        // 收到端点准数后在当前上下文上继续累加未结算的流式估算，且不再带 `~`
        run.streamed.clear();
        run.context_tokens = 86_000;
        run.streamed.push(&"a".repeat(400));
        assert_eq!(subagent_context_label(&run, true).as_deref(), Some("86.1K"));

        // 结束后不再附加流式估算
        assert_eq!(subagent_context_label(&run, false).as_deref(), Some("86K"));
    }

    #[core::prelude::v1::test]
    fn subagent_row_tooltip_combines_status_context_and_total_usage() {
        let mut run = SubagentRun::default();
        run.context_tokens = 12_400;
        run.usage.input = 30_000;
        run.usage.output = 2_500;
        run.usage.reported = true;
        let tip = subagent_row_tooltip("组A：补基准", TaskStatus::Running, &run);
        assert_eq!(tip, "组A：补基准\n进行中 · 上下文 12.4K · 累计 32.5K token");
    }
}
