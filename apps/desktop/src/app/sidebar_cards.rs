//! 左右侧栏卡片共用的抓手、落点反馈和展开按钮。

use crate::theme::{CARD, CORAL, INK, INK_SOFT, LINE, SELECTED, SIDEBAR_W, TEXT_META, TEXT_SMALL};
use crate::theme::{raised_shadow, rgb};
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::*;
use std::collections::HashSet;

pub(super) const PREVIEW_ROWS: usize = 5;

#[derive(Clone)]
pub(super) struct CardDrag {
    pub scope: &'static str,
    pub key: SharedString,
    pub name: SharedString,
}

impl Render for CardDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        card()
            .h_flex()
            .gap_2()
            .max_w(SIDEBAR_W)
            .px_2()
            .py_1()
            .shadow(raised_shadow())
            .child(Icon::new(IconAll::GripHorizontal).size_3().text_color(rgb(INK_SOFT)))
            .child(
                div().truncate().text_size(TEXT_META).text_color(rgb(INK)).child(self.name.clone()),
            )
    }
}

pub(super) fn card() -> Stateful<Div> {
    div().id("card").rounded_xl().border_1().border_color(rgb(LINE)).bg(rgb(CARD))
}

pub(super) fn grip(
    drag: CardDrag,
    on_step: impl Fn(&isize, &mut Window, &mut App) + 'static,
) -> Div {
    div().h_flex().justify_center().items_center().h(rems(1.125)).child(
        div()
            .id("card-grip")
            .role(Role::Button)
            .aria_label(format!("调整「{}」的顺序", drag.name))
            .focusable()
            .tab_index(0)
            .h_flex()
            .justify_center()
            .items_center()
            .w(rems(2.5))
            .h_full()
            .rounded_md()
            .cursor(CursorStyle::OpenHand)
            .text_color(rgb(INK_SOFT))
            .hover(|d| d.bg(rgb(SELECTED)).text_color(rgb(INK)))
            .focus_visible(|d| d.bg(rgb(SELECTED)).text_color(rgb(INK)))
            .child(Icon::new(IconAll::GripHorizontal).size_3())
            .tooltip(|window, cx| Tooltip::new("拖动排序，也可用方向键上下移动").build(window, cx))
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
