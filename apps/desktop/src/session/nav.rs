//! 对话区导航状态：左侧用户消息跳转短条锚点缓存、上滑用户消息提示状态机。

use super::*;
use claudesktop_core::attach::TextAttachment;

/// 左侧短条最多同时渲染几根；超出后按均匀采样代表整段历史，悬停目录仍列全量。
pub const RAIL_MAX_BARS: usize = 24;
/// 单行摘要截断字符上限。
const PREVIEW_MAX_CHARS: usize = 80;
/// 悬停提示截断字符上限。
const TOOLTIP_MAX_CHARS: usize = 240;
/// 向上累计滚动超过该位移后才允许浮出顶部用户消息条。
const UP_ARM_THRESHOLD: Pixels = px(16.);
/// 向下累计滚动超过该位移（且未悬停在浮条上）时收起顶部用户消息条。
const DOWN_DISARM_THRESHOLD: Pixels = px(24.);
/// 判定当前视口所属轮次的探测线：视口顶向下留一段呼吸空间，
/// 避免 `reveal` 向上多让 `24px` 后 `logical_scroll_top` 落在上一轮末尾。
const ACTIVE_PROBE_OFFSET: Pixels = px(48.);
/// 下一条用户消息已经进入视口顶部附近时让位，防止顶部浮条与真实气泡叠在一起。
const NEXT_USER_GUARD_HEIGHT: Pixels = px(56.);

/// 一条用户消息在导航条与顶部浮条中的索引项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserAnchor {
    /// 在 [`Session::transcript`] 里的下标
    pub item_ix: usize,
    /// 单行截断摘要
    pub preview: SharedString,
    /// 悬停时看的完整 / 多行摘要
    pub tooltip: SharedString,
}

/// 惰性缓存的用户消息锚点列表，仅在 `transcript.revision` 变化时重建。
#[derive(Default)]
pub(crate) struct UserAnchorCache {
    initialized: bool,
    revision: u64,
    anchors: Vec<UserAnchor>,
}

/// 每会话独立的滚动导航状态。
pub(crate) struct ScrollNavState {
    /// 上滑用户消息提示条是否已进入激活态
    pub banner_armed: bool,
    /// 指针是否悬停在顶部提示条上（悬停期间向下抖动不自动收起）
    pub banner_hovered: bool,
    /// 最近一次已显示过的顶部提示内容（淡出动画期间保留文字）
    pub last_banner: Option<UserAnchor>,
    up_accum: Pixels,
    down_accum: Pixels,
    last_drag_y: Option<Pixels>,
    /// 悬停展开的目录卡滚动句柄
    pub toc_scroll: ScrollHandle,
    /// 左侧短条的目录卡是否打开
    pub rail_open: bool,
    /// 指针是否在左侧短条或其目录卡内
    pub rail_hovered: bool,
}

impl Default for ScrollNavState {
    fn default() -> Self {
        Self {
            banner_armed: false,
            banner_hovered: false,
            last_banner: None,
            up_accum: px(0.),
            down_accum: px(0.),
            last_drag_y: None,
            toc_scroll: ScrollHandle::new(),
            rail_open: false,
            rail_hovered: false,
        }
    }
}

impl ScrollNavState {
    /// 消费一次用户输入滚动（`delta < 0` = 向上，`delta > 0` = 向下）。
    pub fn on_user_scroll_delta(&mut self, delta: Pixels) {
        if delta < px(0.) {
            self.down_accum = px(0.);
            self.up_accum += -delta;
            if self.up_accum >= UP_ARM_THRESHOLD {
                self.banner_armed = true;
            }
        } else if delta > px(0.) {
            self.up_accum = px(0.);
            self.down_accum += delta;
            if self.down_accum >= DOWN_DISARM_THRESHOLD && !self.banner_hovered {
                self.banner_armed = false;
            }
        }
    }

    /// 拖动竖向滚动条时由 `scroll_top_y` 增量推进方向判定。
    pub fn sync_scrollbar_drag(&mut self, dragging: bool, scroll_top_y: Pixels) {
        if dragging {
            if let Some(prev) = self.last_drag_y {
                self.on_user_scroll_delta(scroll_top_y - prev);
            }
            self.last_drag_y = Some(scroll_top_y);
        } else {
            self.last_drag_y = None;
        }
    }

    /// 复位上滑提示条（跳回底部、跳到开头、点击跳转、发送新消息）。
    pub fn disarm(&mut self) {
        self.banner_armed = false;
        self.up_accum = px(0.);
        self.down_accum = px(0.);
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

/// 生成单行摘要与悬停提示，纯图片或文件消息给出可读兜底。
pub fn user_prompt_preview(
    text: &str,
    image_count: usize,
    files: &[TextAttachment],
) -> (SharedString, SharedString) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        let fallback = match (image_count, files.len()) {
            (n, 0) if n > 0 => format!("图片 ×{n}"),
            (n, 1) if n > 0 => format!("图片 ×{n} · {}", files[0].name),
            (n, m) if n > 0 && m > 1 => format!("图片 ×{n}、{} 等 {m} 个文件", files[0].name),
            (0, 1) => files[0].name.clone(),
            (0, m) if m > 1 => format!("{} 等 {m} 个文件", files[0].name),
            _ => "用户消息".to_string(),
        };
        let s: SharedString = fallback.into();
        return (s.clone(), s);
    }
    let single_line = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let preview = truncate_chars(&single_line, PREVIEW_MAX_CHARS);
    let tooltip = truncate_chars(trimmed, TOOLTIP_MAX_CHARS);
    (preview.into(), tooltip.into())
}

/// 从 `0..total` 中采样最多 `max_bars` 个严格递增下标，首尾始终保留。
pub fn sample_rail_indices(total: usize, max_bars: usize) -> Vec<usize> {
    if total == 0 || max_bars == 0 {
        return Vec::new();
    }
    if total <= max_bars {
        return (0..total).collect();
    }
    if max_bars == 1 {
        return vec![0];
    }
    let last_turn = total - 1;
    let last_bar = max_bars - 1;
    let mut out = Vec::with_capacity(max_bars);
    for bar in 0..max_bars {
        let idx = (bar * last_turn + last_bar / 2) / last_bar;
        if out.last().copied().is_none_or(|prev| prev < idx) {
            out.push(idx);
        }
    }
    if let Some(last) = out.last_mut() {
        *last = last_turn;
    }
    out
}

/// 返回在 `sampled` 中最贴近 `active_turn` 的短条位置。
pub fn active_bar_for_turn(sampled: &[usize], active_turn: usize) -> usize {
    if sampled.is_empty() {
        return 0;
    }
    let pos = sampled.partition_point(|&turn| turn < active_turn);
    if pos == 0 {
        return 0;
    }
    if pos >= sampled.len() {
        return sampled.len() - 1;
    }
    let prev_dist = active_turn.saturating_sub(sampled[pos - 1]);
    let next_dist = sampled[pos].saturating_sub(active_turn);
    if next_dist <= prev_dist { pos } else { pos - 1 }
}

impl Session {
    /// 按 `transcript.revision` 惰性同步用户消息锚点；无变动时零分配返回。
    pub fn sync_nav_anchors(&mut self) {
        let rev = self.transcript.revision;
        if self.nav_anchors.initialized && self.nav_anchors.revision == rev {
            return;
        }
        let mut anchors = Vec::new();
        for (item_ix, item) in self.transcript.iter().enumerate() {
            if let ChatItem::User { text, images, files } = item {
                let (preview, tooltip) = user_prompt_preview(text, images.len(), files);
                anchors.push(UserAnchor { item_ix, preview, tooltip });
            }
        }
        self.nav_anchors.anchors = anchors;
        self.nav_anchors.revision = rev;
        self.nav_anchors.initialized = true;
    }

    pub fn user_anchors(&self) -> &[UserAnchor] {
        &self.nav_anchors.anchors
    }

    /// 推断当前视口阅读焦点所属的用户消息下标（对应 `user_anchors()` 下标）。
    pub fn active_user_turn(&self) -> Option<usize> {
        let anchors = &self.nav_anchors.anchors;
        if anchors.is_empty() {
            return None;
        }
        if self.list.is_following_tail() || list_distance_to_end(&self.list) <= px(4.) {
            return Some(anchors.len() - 1);
        }
        let top = self.list.logical_scroll_top().item_ix;
        if self.rows.is_empty() {
            return Some(anchors.len() - 1);
        }
        let viewport_top = self.list.viewport_bounds().top();
        let probe_y = viewport_top + ACTIVE_PROBE_OFFSET;
        let limit = self.rows.len().min(top + 16);
        let mut probe_row = top.min(self.rows.len() - 1);
        for ix in top..limit {
            if let Some(bounds) = self.list.bounds_for_item(ix)
                && bounds.bottom() > probe_y
            {
                probe_row = ix;
                break;
            }
        }
        let probe_src = self.rows.get(probe_row).map(|row| row.src())?;
        let idx = anchors.partition_point(|anchor| anchor.item_ix <= probe_src).saturating_sub(1);
        Some(idx)
    }

    /// 如果当前视口顶部所属轮次的用户消息已经滚出视口上方，且不与下一条用户消息碰撞，
    /// 返回它在 `user_anchors()` 中的下标。
    pub fn above_viewport_user_turn(&self) -> Option<usize> {
        let anchors = &self.nav_anchors.anchors;
        if anchors.is_empty() || self.list.is_following_tail() || self.rows.is_empty() {
            return None;
        }
        let top_row = self.list.logical_scroll_top().item_ix.min(self.rows.len() - 1);
        let top_src = self.rows.get(top_row).map(|row| row.src())?;
        let owner = anchors.partition_point(|anchor| anchor.item_ix <= top_src).checked_sub(1)?;
        let owner_row = self.row_of(anchors[owner].item_ix);
        if self.list.item_is_above_viewport(owner_row) != Some(true) {
            return None;
        }
        if owner + 1 < anchors.len() {
            let next_row = self.row_of(anchors[owner + 1].item_ix);
            if let Some(next_bounds) = self.list.bounds_for_item(next_row)
                && next_bounds.top() < self.list.viewport_bounds().top() + NEXT_USER_GUARD_HEIGHT
            {
                return None;
            }
        }
        Some(owner)
    }

    /// 记住上一次显示在顶部的用户提示，供淡出动画收尾时继续绘制内容。
    pub fn remember_nav_banner(&mut self, turn: usize) {
        if let Some(anchor) = self.nav_anchors.anchors.get(turn) {
            self.nav.last_banner = Some(anchor.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::KernelChoice;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[core::prelude::v1::test]
    fn preview_collapses_whitespace_and_truncates() {
        let (preview, tooltip) = user_prompt_preview("  第一行\n\n  第二行  \t 第三行  ", 0, &[]);
        assert_eq!(preview.as_ref(), "第一行 第二行 第三行");
        assert!(tooltip.contains('\n'));

        let long = "字".repeat(120);
        let (short, tip) = user_prompt_preview(&long, 0, &[]);
        assert_eq!(short.chars().count(), PREVIEW_MAX_CHARS + 1);
        assert!(short.ends_with('…'));
        assert_eq!(tip.chars().count(), 120);
    }

    #[core::prelude::v1::test]
    fn preview_falls_back_for_media_and_attachments() {
        let (p1, _) = user_prompt_preview("   ", 2, &[]);
        assert_eq!(p1.as_ref(), "图片 ×2");

        let files = vec![TextAttachment {
            name: "Cargo.toml".into(),
            path: PathBuf::from("Cargo.toml"),
            text: "x".into(),
        }];
        let (p2, _) = user_prompt_preview("", 0, &files);
        assert_eq!(p2.as_ref(), "Cargo.toml");

        let (p3, _) = user_prompt_preview("", 1, &files);
        assert_eq!(p3.as_ref(), "图片 ×1 · Cargo.toml");

        let two_files = vec![
            files[0].clone(),
            TextAttachment {
                name: "README.md".into(),
                path: PathBuf::from("README.md"),
                text: "y".into(),
            },
        ];
        let (p4, _) = user_prompt_preview("", 0, &two_files);
        assert_eq!(p4.as_ref(), "Cargo.toml 等 2 个文件");
    }

    #[core::prelude::v1::test]
    fn rail_sampling_preserves_endpoints_and_monotonicity() {
        assert_eq!(sample_rail_indices(0, 24), Vec::<usize>::new());
        assert_eq!(sample_rail_indices(5, 24), vec![0, 1, 2, 3, 4]);
        assert_eq!(sample_rail_indices(24, 24), (0..24).collect::<Vec<_>>());

        for total in [25, 50, 100, 250] {
            let sampled = sample_rail_indices(total, 24);
            assert_eq!(sampled.len(), 24, "total={total}");
            assert_eq!(sampled.first().copied(), Some(0));
            assert_eq!(sampled.last().copied(), Some(total - 1));
            assert!(
                sampled.windows(2).all(|w| w[0] < w[1]),
                "not strictly increasing: {sampled:?}"
            );
        }

        let sampled = sample_rail_indices(100, 24);
        assert_eq!(active_bar_for_turn(&sampled, 0), 0);
        assert_eq!(active_bar_for_turn(&sampled, 99), 23);
        let mid = active_bar_for_turn(&sampled, 50);
        assert!((11..=13).contains(&mid));
    }

    #[core::prelude::v1::test]
    fn scroll_nav_state_respects_deadzones_hover_and_scrollbar_drag() {
        let mut nav = ScrollNavState::default();
        // 小幅上滑不触发
        nav.on_user_scroll_delta(px(-8.));
        assert!(!nav.banner_armed);
        // 累计超过 16px 后激活
        nav.on_user_scroll_delta(px(-10.));
        assert!(nav.banner_armed);

        // 向下抖动小于 24px 不收起
        nav.on_user_scroll_delta(px(12.));
        assert!(nav.banner_armed);
        // 悬停期间即使大幅向下也不收起
        nav.banner_hovered = true;
        nav.on_user_scroll_delta(px(40.));
        assert!(nav.banner_armed);

        // 离开悬停并向下滚动超过 24px 时收起
        nav.banner_hovered = false;
        nav.on_user_scroll_delta(px(24.));
        assert!(!nav.banner_armed);

        // 滚动条向上拖动可激活，向下拖动可收起
        nav.sync_scrollbar_drag(true, px(500.));
        nav.sync_scrollbar_drag(true, px(480.));
        assert!(nav.banner_armed);
        nav.sync_scrollbar_drag(true, px(510.));
        assert!(!nav.banner_armed);
        nav.sync_scrollbar_drag(false, px(510.));

        nav.on_user_scroll_delta(px(-20.));
        assert!(nav.banner_armed);
        nav.disarm();
        assert!(!nav.banner_armed);
    }

    #[core::prelude::v1::test]
    fn anchor_cache_tracks_transcript_revision() {
        let mut s = Session::new(1, KernelChoice::Builtin, PathBuf::from("."));
        s.sync_nav_anchors();
        assert!(s.user_anchors().is_empty());

        s.transcript.push(ChatItem::User {
            text: "第一个问题".into(),
            images: Vec::new(),
            files: Arc::default(),
        });
        s.transcript.push(ChatItem::Agent("第一个回答".into()));
        s.transcript.push(ChatItem::User {
            text: "第二个问题".into(),
            images: Vec::new(),
            files: Arc::default(),
        });
        s.sync_nav_anchors();
        assert_eq!(s.user_anchors().len(), 2);
        assert_eq!(s.user_anchors()[0].item_ix, 0);
        assert_eq!(s.user_anchors()[1].item_ix, 2);
        assert_eq!(s.user_anchors()[1].preview.as_ref(), "第二个问题");
    }
}
