//! 输入框下方的上下文用量：一枚小圆环 + 百分比（平时就在），悬停展开一张用量卡。
//!
//! 圆环是矢量画的：淡色轨道 + 一段圆头圆弧，起点在正上方顺时针。
//! 四分之三以下保持次要色、不打扰；过七成转赤陶，过九成连百分比一起变红
//! （再发很可能超出上限，`composer.rs` 那边还会顶一行提醒）。
//!
//! 悬停卡把上下文拆成五类（系统提示词 / 工具 / 文件 / 对话 / 记忆），用 5×40 的点阵按占比上色。
//! 只有自研内核报这份拆分；外部内核、窗口未知和历史会话各自降级（见 [`card`]）。

use super::ChatApp;
use super::motion::{on_circle, paint_dot};
use crate::settings::KernelChoice;
use crate::theme::rgb;
use crate::theme::*;
use crate::usage::{self, ContextGauge, DOT_COLS, DOT_COUNT, DOT_ROWS};
use claudesktop_core::{ContextBreakdown, ContextFileUsage, CostView};
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::hover_card::HoverCard;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// 圆环直径（rem：和旁边 14px 的图标同档，跟界面字号一起缩放）与描边占直径的比例
/// （14px 下约 2px）
const RING_SIZE: Rems = rems(0.875);
const RING_STROKE_RATIO: f32 = 0.15;
/// 悬停卡宽度（rem：跟着界面字号缩放，否则放大字号后数字挤得折行）
const CARD_W: Rems = rems(21.5);
/// 点阵高度（rem：5 行方格，40 列按卡片宽度均分）
const MATRIX_H: Rems = rems(2.375);
/// 五类分项的顺序与点阵一致：系统提示词 / 工具 / 文件 / 对话 / 记忆
const CTX_LABELS: [&str; 5] = ["系统提示词", "工具", "文件", "对话", "记忆"];

impl ChatApp {
    /// 输入框下方的上下文用量；没报告过用量时为 None（只有自研内核报告，窗口大小也只有它知道）。
    pub(crate) fn context_gauge(&self) -> Option<ContextGauge> {
        let s = self.session();
        if s.context_tokens == 0 {
            return None;
        }
        let window = match s.kernel {
            // 窗口设置里有就按设置；没有再用端点报告的（无头预览靠这条注入窗口）
            KernelChoice::Builtin => match self.session_executor(s) {
                Some((profile, model)) => profile.context_window(model),
                None => self.model_profile(s).context_window(&s.model_label).or(s.context_size),
            },
            _ => s.context_size,
        };
        Some(usage::context_gauge(s.context_tokens, window))
    }

    /// 圆环 + 百分比，悬停看用量卡。
    pub(super) fn render_context_gauge(&self, cx: &mut Context<Self>) -> Option<Div> {
        let gauge = self.context_gauge()?;
        let tone = tone(gauge.percent);
        // 数字和圆环同一个色档：过七成赤陶、过九成红，一眼看出该管管了
        let text = match gauge.percent {
            Some(p) if p >= 90 => RED,
            Some(p) if p >= 70 => CORAL_DEEP,
            _ => INK_SOFT,
        };
        let card = {
            let s = self.session();
            let builtin = s.kernel == KernelChoice::Builtin;
            Card {
                gauge: gauge.clone(),
                model: self.composer_model(s).1.to_owned().into(),
                breakdown: s.context_breakdown.clone(),
                files_open: s.context_files_open,
                cache_hit: s.cache_hit,
                cost: s.context_cost.clone(),
                // 外部内核没有手动压缩：按钮直接不画
                show_compact: builtin,
                // 没对话（全新）或已经压空了就没有可压的；排队中的那次也不再重复点亮
                compact_enabled: builtin
                    && s.has_user_message()
                    && !s.compact_queued
                    && s.context_breakdown
                        .as_ref()
                        .is_none_or(|b| b.conversation > 0 || !b.files.is_empty()),
            }
        };
        let app = cx.entity();
        let trigger = div()
            .h_flex()
            .items_center()
            .gap_1p5()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_default()
            .text_size(TEXT_SMALL)
            .text_color(rgb(text))
            .font_features(tabular_nums())
            .hover(|d| d.bg(rgb(HOVER)))
            .when_some(gauge.percent, |d, p| d.child(Self::context_ring(p, tone)))
            .child(gauge.label.clone());
        Some(
            div().child(
                HoverCard::new("context-gauge")
                    // 和预览壳（以及参考图）同一套内边距和圆角，别吃 Popover 的默认 p_3
                    .p_4()
                    .rounded_2xl()
                    .anchor(Anchor::BottomRight)
                    .open_delay(std::time::Duration::from_millis(200))
                    .close_delay(std::time::Duration::from_millis(260))
                    .trigger(trigger)
                    .content(move |_, _, _| card.clone().render(app.clone())),
            ),
        )
    }

    /// 小圆环：淡色轨道 + 一段圆头圆弧，矢量画。
    fn context_ring(percent: u32, tone: Color) -> Div {
        let color = rgb(tone);
        let sweep = (percent as f32 / 100.).clamp(0., 1.);
        div().flex_shrink_0().size(RING_SIZE).child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let d = bounds.size.width.min(bounds.size.height);
                    let stroke = d * RING_STROKE_RATIO;
                    let r = (d - stroke) / 2.;
                    let c = bounds.center();
                    // 轨道：同色的淡圆环，用得还少的时候也看得出是个圈
                    let mut ring = PathBuilder::stroke(stroke);
                    ring.move_to(on_circle(c, r, 0.));
                    ring.arc_to(point(r, r), px(0.), false, true, on_circle(c, r, 0.5));
                    ring.arc_to(point(r, r), px(0.), false, true, on_circle(c, r, 0.));
                    if let Ok(path) = ring.build() {
                        window.paint_path(path, Rgba { a: 0.18, ..color });
                    }
                    if sweep <= 0.002 {
                        return;
                    }
                    // 满了就是整个圈：弧的两端重合，画出来只有一个圆头
                    let (from, to) = match sweep {
                        s if s >= 0.998 => (on_circle(c, r, 0.), on_circle(c, r, 0.999)),
                        s => (on_circle(c, r, 0.), on_circle(c, r, s)),
                    };
                    let mut arc = PathBuilder::stroke(stroke);
                    arc.move_to(from);
                    arc.arc_to(point(r, r), px(0.), sweep > 0.5, true, to);
                    if let Ok(path) = arc.build() {
                        window.paint_path(path, color);
                    }
                    if sweep < 0.998 {
                        // 描边是平头：两端各补一个半个线宽的圆点当圆头
                        paint_dot(from, stroke / 2., color, window);
                        paint_dot(to, stroke / 2., color, window);
                    }
                },
            )
            .size_full(),
        )
    }
}

/// 用量卡要画的数据（渲染时从会话上取一份，悬停卡的内容闭包只认这份）。
#[derive(Clone)]
struct Card {
    gauge: ContextGauge,
    model: SharedString,
    /// 五类拆分；None = 外部内核 / 历史会话刚恢复，点阵降级成单色
    breakdown: Option<ContextBreakdown>,
    files_open: bool,
    cache_hit: Option<u32>,
    cost: Option<CostView>,
    show_compact: bool,
    compact_enabled: bool,
}

impl Card {
    /// 卡片本体：头部 + 大数字 + 点阵 + 分项 + 底部按钮（动作回到 `ChatApp` 上执行）。
    fn render(self, app: Entity<ChatApp>) -> Div {
        let gauge = self.gauge;
        let known_window = gauge.window.is_some();

        let mut card = div().v_flex().w(CARD_W).gap_3().child(
            // 头部：淡强调底的图标块 + 标题，右侧模型名（长了打省略号）
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_3()
                .w_full()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .flex_shrink_0()
                        .gap_2()
                        .child(
                            div()
                                .size(rems(1.75))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_lg()
                                .bg(rgb(ACCENT_SOFT))
                                .child(Icon::new(IconAll::Cpu).size_3p5().text_color(rgb(CORAL))),
                        )
                        .child(
                            div()
                                .text_size(TEXT_SMALL)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(INK))
                                .child("上下文窗口"),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_right()
                        .text_size(TEXT_META)
                        .text_color(rgb(INK_SOFT))
                        .child(self.model.clone()),
                ),
        );

        // 大数字：已用 / 窗口，右侧百分比；窗口未知时只剩已用
        card = card.child(
            div()
                .h_flex()
                .items_baseline()
                .gap_1p5()
                .w_full()
                .child(
                    div()
                        .text_size(TEXT_TITLE)
                        .font_weight(FontWeight::SEMIBOLD)
                        // 大数字保持墨色：告警只染右边的百分比
                        .text_color(rgb(INK))
                        .font_features(tabular_nums())
                        .child(usage::short_tokens(gauge.used)),
                )
                .when_some(gauge.window, |d, window| {
                    d.child(
                        div()
                            .text_size(TEXT_SMALL)
                            .text_color(rgb(INK_SOFT))
                            .font_features(tabular_nums())
                            .child(format!(" / {}", usage::short_tokens(window))),
                    )
                })
                .child(div().flex_1())
                .when_some(gauge.percent, |d, percent| {
                    let color = match percent {
                        90.. => RED,
                        70.. => CORAL_DEEP,
                        _ => INK_SOFT,
                    };
                    d.child(
                        div()
                            .text_size(TEXT_SMALL)
                            .text_color(rgb(color))
                            .font_features(tabular_nums())
                            .child(format!("{percent}%")),
                    )
                }),
        );

        // 点阵：窗口未知时不画（估出来的五类没有刻度可对）
        if known_window {
            card = card.child(matrix(&gauge, self.breakdown.as_ref()));
        }

        // 分项：只有自研内核报的拆分才画；外部内核不伪造五类
        if let Some(breakdown) = self.breakdown.as_ref() {
            let mut rows = div().v_flex().gap_1p5().w_full();
            let totals = [
                breakdown.system_prompt,
                breakdown.tools,
                breakdown.files_total(),
                breakdown.conversation,
                breakdown.memory,
            ];
            // 系统 / 工具 / 对话 / 记忆固定四行（0 也留着，配色图例才完整）；文件没有就整行不画
            rows = rows
                .child(category_row(0, totals[0], false))
                .child(category_row(1, totals[1], false));
            if !breakdown.files.is_empty() {
                rows = rows.child(files_row(totals[2], self.files_open, app.clone()));
                if self.files_open {
                    let mut list = div().id("context-files-list").v_flex().gap_1p5().w_full();
                    for file in &breakdown.files {
                        list = list.child(file_row(file));
                    }
                    // 文件和附件最多十项再加折叠行：矮窗口 / 大字号下限高滚动
                    rows = rows.child(list.max_h(rems(9.)).overflow_y_scroll());
                }
            }
            rows = rows
                .child(category_row(3, totals[3], breakdown.conversation_estimated))
                .child(category_row(4, totals[4], false));
            card = card.child(rows);
        }

        // 缓存命中 / 累计费用：有值才画一行浅灰
        let mut meta = Vec::new();
        if let Some(hit) = self.cache_hit {
            meta.push(format!("缓存命中 {hit}%"));
        }
        if let Some(cost) = self.cost.as_ref() {
            meta.push(format!("累计 {:.4} {}", cost.amount, cost.currency));
        }
        if !meta.is_empty() {
            card = card.child(
                div().text_size(TEXT_META).text_color(rgb(INK_FAINT)).child(meta.join(" · ")),
            );
        }

        // 底部：还剩多少 + 清空 / 压缩
        let remaining = gauge.remaining.map(|left| format!("剩余 {}", usage::short_tokens(left)));
        let mut footer = div().h_flex().items_center().gap_2().w_full();
        if let Some(remaining) = remaining {
            footer = footer.child(
                div()
                    .flex_shrink_0()
                    .text_size(TEXT_SMALL)
                    .text_color(rgb(INK_SOFT))
                    .child(remaining),
            );
        }
        footer = footer.child(div().flex_1()).child(pill(
            "context-clear",
            "清空",
            Pill::Quiet,
            true,
            {
                let app = app.clone();
                move |cx: &mut App| app.update(cx, |app, cx| app.add_session(cx))
            },
        ));
        if self.show_compact {
            footer = footer.child(pill(
                "context-compact",
                "压缩",
                Pill::Primary,
                self.compact_enabled,
                move |cx: &mut App| app.update(cx, |app, cx| app.compact_session(cx)),
            ));
        }
        card.child(footer)
    }
}

/// 用量对应的警示色：平时次要色，过七成赤陶，过九成红。
fn tone(percent: Option<u32>) -> Color {
    match percent {
        Some(p) if p >= 90 => RED,
        Some(p) if p >= 70 => CORAL,
        _ => INK_SOFT,
    }
}

/// 5×40 的点阵：一格一个圆角小方块，一次 canvas 画完（不要 200 个 div）。
///
/// 五类都有拆分时按占比分格；否则已用的格子统一用强调色（外部内核 / 历史会话）。
fn matrix(gauge: &ContextGauge, breakdown: Option<&ContextBreakdown>) -> Div {
    let filled = usage::filled_cells(gauge.used, gauge.window);
    let allocated = breakdown.map(|b| {
        usage::allocate_cells(
            [b.system_prompt, b.tools, b.files_total(), b.conversation, b.memory],
            filled,
        )
    });
    let colors: Vec<Rgba> = CTX.iter().map(|color| rgb(*color)).collect();
    let used_color = rgb(CORAL);
    let rest = Rgba { a: 0.22, ..rgb(INK_FAINT) };
    div().w_full().p_2p5().rounded_lg().bg(rgb(SAND)).child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                // 格子和间距都按卡片宽度现算：窗口拉宽、字号变大时点阵跟着缩放
                let gap = (bounds.size.width / 200.).max(px(1.));
                let cell = ((bounds.size.width - gap * (DOT_COLS as f32 - 1.)) / DOT_COLS as f32)
                    .min((bounds.size.height - gap * (DOT_ROWS as f32 - 1.)) / DOT_ROWS as f32);
                if cell <= px(0.) {
                    return;
                }
                let origin = bounds.center()
                    - point(
                        (cell * DOT_COLS as f32 + gap * (DOT_COLS as f32 - 1.)) * 0.5,
                        (cell * DOT_ROWS as f32 + gap * (DOT_ROWS as f32 - 1.)) * 0.5,
                    );
                let corner = Corners::all(cell * 0.24);
                for i in 0..DOT_COUNT {
                    let color = if i >= filled {
                        rest
                    } else {
                        match &allocated {
                            Some(cells) => {
                                let mut end = 0;
                                let mut color = used_color;
                                for (slot, &count) in cells.iter().enumerate() {
                                    end += count;
                                    if i < end {
                                        color = colors[slot];
                                        break;
                                    }
                                }
                                color
                            }
                            None => used_color,
                        }
                    };
                    let pos = origin
                        + point(
                            (cell + gap) * (i % DOT_COLS) as f32,
                            (cell + gap) * (i / DOT_COLS) as f32,
                        );
                    let mut quad = fill(Bounds { origin: pos, size: size(cell, cell) }, color);
                    quad.corner_radii = corner;
                    window.paint_quad(quad);
                }
            },
        )
        .w_full()
        .h(MATRIX_H),
    )
}

/// 一类分项：彩色小方片（呼应点阵）+ 名称 + 右侧 token 数。
/// `estimated` = 这个数是端点总量减出来的残差，前面加 `~`。
fn category_row(slot: usize, tokens: u64, estimated: bool) -> Div {
    let value = if estimated && tokens > 0 {
        format!("~{}", usage::short_tokens(tokens))
    } else {
        usage::short_tokens(tokens)
    };
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .w_full()
        .child(div().size(rems(0.5)).flex_shrink_0().rounded_sm().bg(rgb(CTX[slot])))
        .child(div().text_size(TEXT_SMALL).text_color(rgb(INK_SOFT)).child(CTX_LABELS[slot]))
        .child(div().flex_1())
        .child(
            div()
                .text_size(TEXT_SMALL)
                .text_color(rgb(INK))
                .font_features(tabular_nums())
                .child(value),
        )
}

/// 文件一行的汇总（可点开明细）。
fn files_row(tokens: u64, open: bool, app: Entity<ChatApp>) -> Stateful<Div> {
    div()
        .id("context-files")
        .h_flex()
        .items_center()
        .gap_2()
        .w_full()
        .cursor_pointer()
        .child(div().size(rems(0.5)).flex_shrink_0().rounded_sm().bg(rgb(CTX[2])))
        .child(div().text_size(TEXT_SMALL).text_color(rgb(INK_SOFT)).child(CTX_LABELS[2]))
        .child(
            Icon::new(if open { IconAll::ChevronDown } else { IconAll::ChevronRight })
                .size_3()
                .text_color(rgb(INK_FAINT)),
        )
        .child(div().flex_1())
        .child(
            div()
                .text_size(TEXT_SMALL)
                .text_color(rgb(INK))
                .font_features(tabular_nums())
                .child(usage::short_tokens(tokens)),
        )
        .on_click(move |_, _, cx| {
            app.update(cx, |app, cx| {
                let active = app.active;
                let s = &mut app.sessions[active];
                s.context_files_open = !s.context_files_open;
                cx.notify();
            });
        })
}

/// 展开后的一行文件：绿色小圆点 + 名称（省略号）+ token 数。
fn file_row(file: &ContextFileUsage) -> Div {
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .w_full()
        .pl_5()
        .child(div().size(rems(0.25)).flex_shrink_0().rounded_full().bg(rgb(CTX[2])))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(TEXT_META)
                .text_color(rgb(INK_SOFT))
                .child(file.name.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(TEXT_META)
                .text_color(rgb(INK_FAINT))
                .font_features(tabular_nums())
                .child(usage::short_tokens(file.tokens)),
        )
}

#[derive(Clone, Copy)]
enum Pill {
    /// 沙色实底：清空这类不强调的动作
    Quiet,
    /// 发送键配色：压缩这类主动作
    Primary,
}

/// 底部的小胶囊按钮；`enabled` 为假时画成禁用（灰字、不可点）。
fn pill(
    id: &'static str,
    label: &'static str,
    kind: Pill,
    enabled: bool,
    on_click: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let (bg, fg, hover) = match (kind, enabled) {
        (Pill::Primary, true) => (SEND_BG, SEND_FG, SEND_BG_HOVER),
        (Pill::Quiet, true) => (SAND, INK, SELECTED),
        (_, false) => (SAND, INK_FAINT, SAND),
    };
    div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded_full()
        .text_size(TEXT_SMALL)
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .when(enabled, |d| {
            d.cursor_pointer().hover(move |d| d.bg(rgb(hover))).on_click(move |_, _, cx| {
                on_click(cx);
            })
        })
        .child(label)
}

#[cfg(feature = "headless-screenshot")]
impl ChatApp {
    /// 调试钩子 `CLAUDESKTOP_OPEN=context-card:fresh|mid|full`：
    /// 给当前会话塞一份假的上下文用量和五类拆分，供无头截图直接看卡片。
    pub(crate) fn debug_context_card(&mut self, arg: &str, cx: &mut Context<Self>) {
        let mode = arg.strip_prefix("context-card:").unwrap_or("mid");
        let (used, system, tools, memory, files, cache_hit, cost) = match mode {
            "fresh" => (3_900, 2_000, 1_500, 400, Vec::new(), None, None),
            "full" => (
                192_000,
                19_200,
                16_000,
                4_800,
                vec![
                    ContextFileUsage {
                        name: "crates/builtin/src/runner.rs".into(),
                        tokens: 46_000,
                    },
                    ContextFileUsage {
                        name: "apps/desktop/src/app/gauge.rs".into(),
                        tokens: 31_000,
                    },
                    ContextFileUsage { name: "crates/core/src/lib.rs".into(), tokens: 22_000 },
                    ContextFileUsage { name: "AGENTS.md".into(), tokens: 8_000 },
                ],
                Some(88),
                Some(0.4213),
            ),
            _ => (
                116_000,
                11_600,
                9_700,
                2_900,
                vec![
                    ContextFileUsage { name: "crates/builtin/src/lib.rs".into(), tokens: 24_000 },
                    ContextFileUsage { name: "apps/desktop/src/session.rs".into(), tokens: 12_000 },
                    ContextFileUsage { name: "AGENTS.md".into(), tokens: 7_000 },
                ],
                Some(76),
                Some(0.4213),
            ),
        };
        let files_total: u64 = files.iter().map(|file| file.tokens).sum();
        let s = &mut self.sessions[self.active];
        // 预览模型名在本机设置里查不到窗口，context_size 的 200K 才会生效：
        // 三态分别是 2% / 58% / 96%，能验到橙、红两档告警和接近满格的点阵
        s.model_label = "claude-opus-5-5".into();
        s.context_size = Some(200_000);
        s.context_tokens = used;
        s.cache_hit = cache_hit;
        s.context_cost = cost.map(|amount| CostView { amount, currency: "USD".into() });
        s.context_breakdown = Some(ContextBreakdown {
            system_prompt: system,
            tools,
            files,
            memory,
            conversation: used.saturating_sub(system + tools + memory + files_total),
            conversation_estimated: true,
        });
        s.context_files_open = mode == "full";
        // 让「压缩」在 mid / full 下可用（Fresh 态本来就该灰，也别在预览背景里多出一条气泡）
        if mode != "fresh" && !s.has_user_message() {
            s.transcript.push(crate::model::ChatItem::User {
                text: "看看这个项目的上下文用量。".into(),
                images: Vec::new(),
                files: Default::default(),
            });
        }
        cx.notify();
    }

    /// 无头截图：把卡片直接摆在左下角（`HoverCard` 没有 `default_open()`）。
    pub(crate) fn context_card_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let open = std::env::var("CLAUDESKTOP_OPEN").ok()?;
        if !open.starts_with("context-card") {
            return None;
        }
        let gauge = self.context_gauge()?;
        let s = self.session();
        let builtin = s.kernel == KernelChoice::Builtin;
        let card = Card {
            gauge,
            model: s.model_label.clone(),
            breakdown: s.context_breakdown.clone(),
            files_open: s.context_files_open,
            cache_hit: s.cache_hit,
            cost: s.context_cost.clone(),
            show_compact: builtin,
            compact_enabled: builtin
                && s.has_user_message()
                && !s.compact_queued
                && s.context_breakdown
                    .as_ref()
                    .is_none_or(|b| b.conversation > 0 || !b.files.is_empty()),
        }
        .render(cx.entity());
        Some(
            div().absolute().left_0().bottom_0().p_6().child(
                div()
                    .p_4()
                    .rounded_2xl()
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(LINE))
                    .shadow(float_shadow())
                    .child(card),
            ),
        )
    }
}

/// 圆环的圆弧长度（0..1），单测用。
#[cfg(test)]
fn sweep_of(percent: u32) -> f32 {
    (percent as f32 / 100.).clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn tone_turns_at_seventy_and_ninety() {
        assert_eq!(tone(Some(9)), INK_SOFT);
        assert_eq!(tone(Some(70)), CORAL);
        assert_eq!(tone(Some(89)), CORAL);
        assert_eq!(tone(Some(90)), RED);
        assert_eq!(tone(None), INK_SOFT);
    }

    #[core::prelude::v1::test]
    fn sweep_is_a_fraction_of_the_ring() {
        assert_eq!(sweep_of(0), 0.);
        assert_eq!(sweep_of(50), 0.5);
        assert_eq!(sweep_of(100), 1.);
    }
}
