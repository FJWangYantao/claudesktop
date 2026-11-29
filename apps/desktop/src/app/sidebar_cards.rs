//! 左右侧栏卡片共用的抓手、落点反馈和展开按钮。

use crate::theme::{
    ACCENT_SOFT, CARD, CORAL, INK, INK_SOFT, LINE, LINE_STRONG, SELECTED, SIDEBAR_W, TEXT_META,
    TEXT_SMALL,
};
use crate::theme::{float_shadow, focus_ring_on, rgb};
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::*;
use std::collections::HashSet;

pub(super) const PREVIEW_ROWS: usize = 5;

/// 整张卡片的悬停作用域：抓手只在卡片被悬停时浮现。
const CARD_GROUP: &str = "sidebar-card";
/// 抓手自身的悬停作用域：命中后胶囊条加宽加深。
const GRIP_GROUP: &str = "card-grip";

#[derive(Clone)]
pub(super) struct CardDrag {
    pub scope: &'static str,
    pub key: SharedString,
    pub name: SharedString,
}

impl Render for CardDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // 拖起来的浮层不复用 card()：它带 group("sidebar-card")，跟卡片悬停不是一回事
        div()
            .h_flex()
            .items_center()
            .gap_2()
            .max_w(SIDEBAR_W)
            .px_2p5()
            .py_1p5()
            .rounded_lg()
            .border_1()
            .border_color(rgb(LINE_STRONG))
            .bg(rgb(CARD))
            .shadow(float_shadow())
            .child(div().flex_shrink_0().w(px(3.)).h(rems(0.75)).rounded_full().bg(rgb(CORAL)))
            .child(
                div()
                    .truncate()
                    .min_w_0()
                    .text_size(TEXT_META)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(INK))
                    .child(self.name.clone()),
            )
    }
}

pub(super) fn card() -> Stateful<Div> {
    div()
        .id("card")
        .relative()
        .group(CARD_GROUP)
        .rounded_xl()
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(CARD))
}

pub(super) fn grip(
    drag: CardDrag,
    on_step: impl Fn(&isize, &mut Window, &mut App) + 'static,
) -> Div {
    // 外层只负责铺满卡片顶带并居中，不加 id / occlude，免得全宽挡住卡片点击
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(rems(0.6875))
        .flex()
        .justify_center()
        .items_center()
        .child(
            div()
                .id("card-grip")
                .group(GRIP_GROUP)
                .role(Role::Button)
                .aria_label(format!("调整「{}」的顺序", drag.name))
                .focusable()
                .tab_index(0)
                .flex()
                .justify_center()
                .items_center()
                .w(rems(3.25))
                .h_full()
                .rounded_full()
                .cursor(CursorStyle::OpenHand)
                .opacity(0.)
                .focus_visible(|d| {
                    d.opacity(1.).bg(rgb(ACCENT_SOFT)).shadow(focus_ring_on(CORAL, CARD))
                })
                .group_hover(CARD_GROUP, |d| d.opacity(1.))
                .child(
                    div()
                        .w(rems(1.75))
                        .h(px(3.))
                        .rounded_full()
                        .bg(rgb(INK_SOFT))
                        .group_hover(GRIP_GROUP, |d| d.w(rems(2.25)).bg(rgb(INK))),
                )
                .tooltip(|window, cx| {
                    Tooltip::new("拖动排序，也可用方向键上下移动").build(window, cx)
                })
                .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let direction = match event.keystroke.key.as_str() {
                        "up" => -1,
                        "down" => 1,
                        _ => return,
                    };
                    on_step(&direction, window, cx);
                }),
        )
}

pub(super) fn drop_target(
    card: Stateful<Div>,
    drag: &CardDrag,
    on_drop: impl Fn(&CardDrag, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let scope = drag.scope;
    let key = drag.key.clone();
    card.drag_over::<CardDrag>(move |style, drag, _, _| {
        if drag.scope == scope && drag.key != key { style.border_color(rgb(CORAL)) } else { style }
    })
    .can_drop(move |value, _, _| value.downcast_ref::<CardDrag>().is_some_and(|d| d.scope == scope))
    .on_drop(on_drop)
}

pub(super) fn more_button(hidden: usize, expanded: bool) -> Stateful<Div> {
    div()
        .id("card-more")
        .role(Role::Button)
        .focusable()
        .tab_index(0)
        .aria_expanded(expanded)
        .h_flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(rems(1.75))
        .rounded_md()
        .cursor_pointer()
        .hover(|d| d.bg(rgb(SELECTED)))
        .focus_visible(|d| d.bg(rgb(SELECTED)))
        .text_color(rgb(INK_SOFT))
        .child(Icon::new(if expanded { IconAll::ChevronUp } else { IconAll::ChevronDown }).size_3())
        .child(div().text_size(TEXT_SMALL).child(if expanded {
            "收起".into()
        } else {
            format!("显示其余 {hidden} 个")
        }))
}

pub(super) fn move_card(keys: &mut Vec<String>, source: &str, target: &str) -> bool {
    if source == target {
        return false;
    }
    let Some(from) = keys.iter().position(|key| key == source) else { return false };
    let Some(to) = keys.iter().position(|key| key == target) else { return false };
    let moved = keys.remove(from);
    keys.insert(to, moved);
    true
}

/// 替换当前可见卡片占用的槽位，暂时消失的卡片仍保有原位置。
pub(super) fn merge_order(saved: &[String], visible: &[String]) -> Vec<String> {
    let known: HashSet<_> = visible.iter().map(String::as_str).collect();
    let mut ordered = visible.iter();
    let mut merged = Vec::with_capacity(saved.len().max(known.len()));
    for key in saved {
        if known.contains(key.as_str()) {
            merged.extend(ordered.next().cloned());
        } else {
            merged.push(key.clone());
        }
    }
    merged.extend(ordered.cloned());
    merged
}
