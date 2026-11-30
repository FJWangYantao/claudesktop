//! 动效：限帧的转圈 / 几何状态指示 / 扫光、展开收起（弹簧 + 高度裁切）、悬停淡入、新内容入场、平滑回到底部。
//!
//! 双块、扫光和呼吸点随元素提交到 Scene，在渲染器按单调时钟取相位。
//! 动画帧沿用场景的排版、裁切和缓冲。展开、淡入、平滑滚动等改变布局的动效仍由视图驱动。
//! 所有动效遵守「减少动态效果」。

use super::ChatApp;
use super::mascot::Mood;
use crate::settings::MotionPref;
use crate::theme::rgb;
use crate::theme::*;
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::base::animation::ease_out_cubic;
use gpui_kit::base::motion::{Transition, spring, transition};
use gpui_kit::component::*;
use gpui_kit::*;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::panic::Location;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// 闪烁圆点的直径（与侧栏未读实心点同宽）
const PULSE_DOT_DIAMETER: Pixels = px(7.);

/// `App::reduce_motion` 的镜像：画转圈 / 扫光时手里没有 `App`（由 [`ChatApp::apply_motion_pref`] 同步）
static REDUCED: AtomicBool = AtomicBool::new(false);

/// 「减少动态效果」当前的值（绘制时手里不一定有 `App`）。
pub(super) fn reduced() -> bool {
    REDUCED.load(Ordering::Relaxed)
}

/// 新内容入场：淡入的同时从下方这么远的地方升上来
const ENTER_RISE: Pixels = px(8.);

/// 悬停反馈的时长（原版 `--cds-dur-fast`）：比一次性过渡快得多，鼠标划过就该出来
const HOVER_DURATION: Duration = Duration::from_millis(60);

/// 平滑回到底部：固定 320ms 的 cubic-out（比指数衰减更容易感知「到了」），
/// 每帧的目标按实时剩余距离算——流式输出边滑边长高也不会二次跳。
pub(super) const JUMP_DURATION: Duration = Duration::from_millis(320);

/// 这一帧应走掉剩余距离的比例：在固定时长里按 ease-out-cubic 推进，
/// 剩余距离变化（内容还在长）不会改变总时长。
/// `elapsed` 是本帧**终点**时刻（`now - started`），区间是上一帧终点到本帧终点。
pub(super) fn jump_step(elapsed: Duration, dt: Duration) -> f32 {
    let total = JUMP_DURATION.as_secs_f32();
    let prev = elapsed.saturating_sub(dt);
    let q0 = ease_out_cubic((prev.as_secs_f32() / total).min(1.));
    let q1 = ease_out_cubic((elapsed.as_secs_f32() / total).min(1.));
    if q1 >= 1. || 1. - q0 <= f32::EPSILON { 1. } else { ((q1 - q0) / (1. - q0)).clamp(0., 1.) }
}

/// 设置页 / 模型清单的平滑滚动：剩下的距离每过这么久衰减到 1/e。
/// （对话列表不用这套，走 `session::WheelInput`：$C^1$ 三次贝塞尔曲线 + VSync 节拍对齐
/// + 物理像素误差扩散，见那里的注释）
pub(super) const WHEEL_TAU: f32 = 0.05;
/// 一串滚轮最后一格之后最多再滑这么久（正常 4 倍 TAU 就到了，这是兜底）
pub(super) const WHEEL_MAX: Duration = Duration::from_millis(600);
/// 滚轮一格先同步走的比例：手指一滚内容就动（稳重感的来源），剩下部分才进平滑目标
pub(super) const WHEEL_INSTANT: f32 = 0.5;
/// 平滑目标最多领先当前位置这么多：连滚几格时欠账有上限，停下后不会还自己滑一大段
pub(super) const WHEEL_MAX_LEAD: Pixels = px(120.);
/// 设置页一帧最多走这么多：卡顿帧不许一步跨出剩余距离的大半
pub(super) const WHEEL_MAX_STEP: Pixels = px(48.);

/// 「回到底部」的平滑滚动进行中：哪个会话、何时开始、上一帧的时刻。
#[derive(Clone, Copy)]
pub(super) struct JumpAnim {
    pub token: u64,
    pub started: Instant,
    pub last: Instant,
}

/// 「进行中」的双块。关闭动画时停在左上、右下两个角。
pub(super) fn spinner() -> Div {
    loading_spinner(LoadingEffectKind::Spinner)
}

/// 子代理沿反方向转动，较淡的一块更小。
pub(super) fn subagent_spinner() -> Div {
    loading_spinner(LoadingEffectKind::SubagentSpinner)
}

fn loading_spinner(kind: LoadingEffectKind) -> Div {
    let animated = !reduced() && cfg!(windows);
    let color = rgb(CORAL);
    div().size_3().flex_shrink_0().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                if animated {
                    window.paint_loading_indicator(bounds, color, kind);
                } else {
                    let side = bounds.size.width.min(bounds.size.height);
                    let span = side * 0.92;
                    let tile = span * 0.43;
                    let origin = bounds.center() - point(span, span) * 0.5;
                    let corner = span - tile;
                    let subagent = kind == LoadingEffectKind::SubagentSpinner;
                    let (main, second, second_tile) = if subagent {
                        (point(px(0.), corner), point(corner, px(0.)), tile * 0.75)
                    } else {
                        (point(px(0.), px(0.)), point(corner, corner), tile)
                    };
                    let inset = (tile - second_tile) * 0.5;
                    let second = second + point(inset, inset);
                    for (offset, tile, tint) in
                        [(second, second_tile, with_alpha(color, 0.52)), (main, tile, color)]
                    {
                        let mut quad =
                            fill(Bounds { origin: origin + offset, size: size(tile, tile) }, tint);
                        quad.corner_radii = Corners::all(tile * 0.28);
                        window.paint_quad(quad);
                    }
                }
            },
        )
        .size_full(),
    )
}

/// 圆周上第 `turns` 圈处的点（0 = 正上方，顺时针）。
pub(super) fn on_circle(center: Point<Pixels>, r: Pixels, turns: f32) -> Point<Pixels> {
    let a = turns * TAU - FRAC_PI_2;
    center + point(r * a.cos(), r * a.sin())
}

/// 实心圆点（圆弧的圆头、星芒的花心）。
pub(super) fn paint_dot(center: Point<Pixels>, r: Pixels, color: Rgba, window: &mut Window) {
    let (left, right) = (center - point(r, px(0.)), center + point(r, px(0.)));
    let mut dot = PathBuilder::fill();
    dot.move_to(right);
    dot.arc_to(point(r, r), px(0.), false, true, left);
    dot.arc_to(point(r, r), px(0.), false, true, right);
    dot.close();
    if let Ok(path) = dot.build() {
        window.paint_path(path, color);
    }
}

/// 侧栏的运行中圆点。关闭动画时保留最亮的实心状态。
pub(super) fn paint_pulse_dot(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let radius = PULSE_DOT_DIAMETER * 0.5;
    let center = bounds.center();
    let area = Bounds::from_corners(center - point(radius, radius), center + point(radius, radius));
    if !reduced() && cfg!(windows) {
        window.paint_loading_indicator(area, color, LoadingEffectKind::Pulse);
    } else {
        let mut quad = fill(area, color);
        quad.corner_radii = Corners::all(radius);
        window.paint_quad(quad);
    }
}

/// 等待用户处理的呼吸点，与运行中的双块区分。
pub(super) fn waiting_dot() -> Div {
    div().size_3().flex_shrink_0().child(
        canvas(
            |_, _, _| (),
            |bounds, _, window, _| paint_pulse_dot(bounds, rgb(CORAL_DEEP), window),
        )
        .size_full(),
    )
}

/// 运行状态的几何指示器：常规工作使用统一的双块，需用户处理或特殊状态用线性图标。
pub(super) fn mascot(mood: Mood) -> Div {
    let icon = match mood {
        Mood::Think | Mood::Talk | Mood::Wake | Mood::Scan => {
            return div()
                .size_5()
                .flex_shrink_0()
                .flex()
                .justify_center()
                .items_center()
                .child(spinner());
        }
        Mood::Ask => Icon::new(IconAll::CircleAlert).text_color(rgb(CORAL_DEEP)),
        Mood::Sweat => Icon::new(IconAll::TriangleAlert).text_color(rgb(CORAL)),
        Mood::Squish => Icon::new(IconAll::ListCollapse).text_color(rgb(INK_SOFT)),
    };
    div().size_5().flex_shrink_0().flex().justify_center().items_center().child(icon.size_4())
}

/// 扫光文字沿用普通文本排版，每个字形只提交一次，由 GPU 按像素混合字色。
pub(super) fn shimmer_text(text: impl Into<SharedString>, base: Color, highlight: Color) -> Div {
    let text = text.into();
    let label = div().text_color(rgb(base));
    if reduced() || !cfg!(windows) {
        return label.child(text);
    }
    label.child(ShimmerLabel { text: text.into_any_element(), highlight: rgb(highlight) })
}

struct ShimmerLabel {
    text: AnyElement,
    highlight: Rgba,
}

impl IntoElement for ShimmerLabel {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for ShimmerLabel {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.text.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let spread = window.text_style().font_size.to_pixels(window.rem_size()) * 2.5;
        window.with_loading_shimmer(bounds, spread, self.highlight, |window| {
            self.text.paint(window, cx);
        });
    }
}

/// 展开进度：打开时弹簧走向 1，收起时走回 0（走完前仍大于 0，内容要继续画）。
/// `id` 要在同一行里唯一；减少动态效果时直接是 0 或 1。
pub(super) fn reveal_progress(
    id: impl Into<ElementId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let policy = cx.theme().motion_tokens().spring_control;
    spring((id.into(), "reveal"), if open { 1f32 } else { 0. }, policy, window, cx)
}

/// 同 [`reveal_progress`]，但 `animate` 为假时直接落位目标值、不排动画帧。
/// 新行涌入、正文到达导致的自动收起用它：0ms 切换，列表高度不抖。
pub(super) fn reveal_progress_when(
    id: impl Into<ElementId>,
    open: bool,
    animate: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let policy = cx.theme().motion_tokens().spring_control.with_travel(animate);
    spring((id.into(), "reveal"), if open { 1f32 } else { 0. }, policy, window, cx)
}

/// 悬停才出现的操作的透明度：60ms 淡入 / 淡出（不挤布局，只改透明度）。
///
/// 悬停反馈要比一次性过渡快得多：原版 `--cds-dur-fast` 就是 60ms，而
/// `motion_tokens().duration_fast` 是 120ms，用在这里显得「肉」——鼠标划过去，
/// 按钮慢半拍才出来。所以这里单开一个常量，不跟主题令牌走。
pub(super) fn hover_opacity(
    id: impl Into<ElementId>,
    hovered: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let policy = Transition::new(HOVER_DURATION);
    transition((id.into(), "hover"), if hovered { 1f32 } else { 0. }, policy, window, cx)
}

/// 进行中的东西有了结果（转圈换成结果图标）的入场进度：从 0 走到 1，180ms ease-out。
/// 第一次画时就已经有结果（读历史、滚进视口）直接是 1，不补放。
pub(super) fn settle(
    id: impl Into<ElementId>,
    done: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let policy = Transition::new(cx.theme().motion_tokens().duration_normal);
    transition((id.into(), "settle"), if done { 1f32 } else { 0. }, policy, window, cx)
}

/// 一次性退场的剩余不透明度。动画完成或关闭时，调用方可以移除行。
pub(super) fn exit_opacity(age: Duration, cx: &App) -> Option<f32> {
    let policy = cx.theme().motion_tokens();
    let duration = policy.duration_slow;
    if cx.reduce_motion() || age >= duration {
        return None;
    }
    Some(1. - policy.easing_exit.sample(age.as_secs_f32() / duration.as_secs_f32()))
}

/// 刚出现的东西（刚发出的消息、刚变成对勾的「已复制」）入场：出现了 `age`，
/// 还在 180ms 内时返回（透明度，下移量）并要下一帧；走完或减少动态效果时为 None。
pub(super) fn enter(age: Duration, window: &mut Window, cx: &App) -> Option<(f32, Pixels)> {
    let duration = cx.theme().motion_tokens().duration_normal;
    if cx.reduce_motion() || age >= duration {
        return None;
    }
    window.request_animation_frame();
    let t = ease_out_cubic(age.as_secs_f32() / duration.as_secs_f32());
    Some((t, ENTER_RISE * (1. - t)))
}

/// 一段带入场动画的内容：`started` 是它出现的时刻（None = 不动）。
pub(super) fn entering(
    el: impl IntoElement,
    started: Option<Instant>,
    window: &mut Window,
    cx: &App,
) -> Div {
    let wrap = div().child(el);
    match started.and_then(|t| enter(t.elapsed(), window, cx)) {
        Some((opacity, rise)) => wrap.relative().top(rise).opacity(opacity),
        None => wrap,
    }
}

/// 展开 / 收起的高度动画：`progress` 1 = 完全展开（按内容正常排版），0 = 收起，
/// 中间按上次量到的内容高度乘进度裁切。
///
/// 和 gpui-base 的 `MotionReveal` 的区别：完全展开时不接管排版，所以一行首次出现
/// （滚进视口、切会话）不会先塌成 0 高一帧——在虚拟列表里那会让滚动位置跳一下。
pub(super) struct Reveal {
    id: ElementId,
    progress: f32,
    child: AnyElement,
}

impl Reveal {
    pub(super) fn new(id: impl Into<ElementId>, progress: f32, child: impl IntoElement) -> Self {
        Self { id: id.into(), progress: progress.clamp(0., 1.), child: child.into_any_element() }
    }
}

#[derive(Clone, Copy, Default)]
struct RevealState {
    height: Option<Pixels>,
}

impl IntoElement for Reveal {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Reveal {
    /// true = 裁切中（子元素单独排版，自己的高度按进度给）
    type RequestLayoutState = bool;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, bool) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        if self.progress >= 1. {
            let child = self.child.request_layout(window, cx);
            return (window.request_layout(style, [child], cx), false);
        }
        let id = global_id.expect("Reveal 有 id");
        let height = window.with_element_state(id, |state: Option<RevealState>, _| {
            let state = state.unwrap_or_default();
            (state.height, state)
        });
        // 刚开始展开、还没量过：先按 0 高，量完下一帧就有了（弹簧本来就在要帧）
        style.size.height = (height.unwrap_or_default() * self.progress).into();
        (window.request_layout(style, None, cx), true)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        clipped: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let height = if *clipped {
            let measured = self.child.layout_as_root(
                size(AvailableSpace::Definite(bounds.size.width), AvailableSpace::MinContent),
                window,
                cx,
            );
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                self.child.prepaint_at(bounds.origin, window, cx);
            });
            measured.height
        } else {
            self.child.prepaint(window, cx);
            bounds.size.height
        };
        let id = global_id.expect("Reveal 有 id");
        window.with_element_state(id, |_: Option<RevealState>, _| {
            ((), RevealState { height: Some(height) })
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        clipped: &mut bool,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if *clipped {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                self.child.paint(window, cx);
            });
        } else {
            self.child.paint(window, cx);
        }
    }
}

/// 侧栏换位时先把卡片画在上一帧的位置，再滑到新位置。
/// 布局始终使用新顺序，同一偏移也作用于卡片内的命中区与状态点。
pub(super) struct ReorderSlide {
    id: ElementId,
    revision: usize,
    scroll: ScrollHandle,
    child: AnyElement,
}

#[derive(Clone, Copy)]
struct ReorderPosition {
    revision: usize,
    top: Pixels,
    travel: Pixels,
}

impl ReorderSlide {
    pub(super) fn new(
        id: impl Into<ElementId>,
        revision: usize,
        scroll: ScrollHandle,
        child: impl IntoElement,
    ) -> Self {
        Self { id: id.into(), revision, scroll, child: child.into_any_element() }
    }
}

impl IntoElement for ReorderSlide {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for ReorderSlide {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let child = self.child.request_layout(window, cx);
        (window.request_layout(Style::default(), [child], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let top = bounds.top() - self.scroll.offset().y;
        let travel = window.with_element_state(
            id.expect("换位卡片有 id"),
            |old: Option<ReorderPosition>, _| {
                let mut travel = old.map_or(px(0.), |old| old.travel);
                if let Some(old) = old
                    && old.revision != self.revision
                {
                    travel += top - old.top;
                }
                (travel, ReorderPosition { revision: self.revision, top, travel })
            },
        );
        let value = spring(
            (self.id.clone(), "position"),
            travel,
            cx.theme().motion_tokens().spring_control,
            window,
            cx,
        );
        window.with_element_offset(point(px(0.), value - travel), |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

impl ChatApp {
    /// 按设置页的「动画」写进 gpui 的减少动态效果开关：跟随系统 / 总是播放 / 关闭。
    /// 「跟随系统」时重读系统设置（Windows 改了不通知，窗口重新激活时也调一次）。
    pub(crate) fn apply_motion_pref(&mut self, cx: &mut App) {
        match self.settings.motion {
            MotionPref::On => cx.set_reduce_motion(false),
            MotionPref::Off => cx.set_reduce_motion(true),
            MotionPref::System => {
                // gpui-base 只在开关还是它上次写的值时才肯覆盖：先还原成那个值再让它重读
                cx.set_reduce_motion(self.system_reduce_motion);
                gpui_kit::base::apply_system_reduce_motion(cx);
                self.system_reduce_motion = cx.reduce_motion();
            }
        }
        REDUCED.store(cx.reduce_motion(), Ordering::Relaxed);
        // 氛围效果强度跟着设置走：描边 / 首页背景在绘制时不一定拿得到设置
        super::prism_rim::set_ambient_level(self.settings.ambient_prism.level());
    }
}
