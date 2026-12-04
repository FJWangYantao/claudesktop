//! 对话区导航视图：左侧用户消息快速跳转短条（悬停展开完整目录）与上滑顶部用户消息浮条。

use super::ChatApp;
#[cfg(feature = "headless-screenshot")]
use crate::model::ChatItem;
use crate::session::{RAIL_MAX_BARS, active_bar_for_turn, sample_rail_indices};
use crate::theme::rgb;
use crate::theme::*;
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::base::motion::{Presence, Transition};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::{Duration, Instant};

/// 最小显示宽度：窄窗（如极窄分屏或小窗口）下隐藏左侧跳转条，避免贴近正文。
const RAIL_MIN_LIST_W: Pixels = px(440.);
/// 离开左侧短条或目录卡后的收起防抖时长，避免跨缝或抖动时闪烁。
const RAIL_CLOSE_DELAY: Duration = Duration::from_millis(120);

impl ChatApp {
    fn notify_pane_content(&self, token: u64, cx: &mut App) {
        let target = self
            .chat_pane_of_token(token, cx)
            .map_or(self.content_view.entity_id(), |pane| pane.read(cx).content().entity_id());
        App::notify(cx, target);
    }

    /// 跳转到指定下标的用户消息，顶部留出呼吸空间并短暂高亮提示。
    pub(super) fn jump_to_user_turn(&mut self, item_ix: usize, cx: &mut Context<Self>) {
        let s = &mut self.sessions[self.active];
        if item_ix >= s.transcript.len() {
            return;
        }
        let token = s.token;
        self.jump = None;
        self.rail_close_task = None;
        s.release_pin();
        s.wheel = None;
        s.follow.drop_force_follow();
        s.nav.disarm();
        s.nav.rail_open = false;
        s.nav.rail_hovered = false;
        s.reveal = Some(item_ix);
        self.flash = Some((token, item_ix, Instant::now()));
        self.notify_pane_content(token, cx);
    }

    /// `Alt+↑` / `Alt+↓` 在各条用户消息之间快速跳转。
    pub(super) fn step_user_message(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.settings_open
            || self.review_open()
            || self.session().viewing_task.is_some()
            || step == 0
        {
            cx.propagate();
            return;
        }
        let active_idx = self.active;
        self.sessions[active_idx].sync_nav_anchors();
        let anchors = self.sessions[active_idx].user_anchors();
        if anchors.is_empty() {
            cx.propagate();
            return;
        }
        let active_turn = self.sessions[active_idx].active_user_turn().unwrap_or(anchors.len() - 1);
        let target_turn = if step < 0 {
            let active_row = self.sessions[active_idx].row_of(anchors[active_turn].item_ix);
            if self.sessions[active_idx].list.item_is_above_viewport(active_row) == Some(true) {
                active_turn
            } else {
                active_turn.saturating_sub(1)
            }
        } else {
            (active_turn + 1).min(anchors.len() - 1)
        };
        let target_item = anchors[target_turn].item_ix;
        self.jump_to_user_turn(target_item, cx);
    }

    /// 左侧快速跳转短条 + 悬停在右侧展开的完整目录卡。
    pub(super) fn render_message_rail(
        &self,
        token: u64,
        content_view: EntityId,
        side_chat: bool,
        list_w: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let s = self.session();
        let anchors = s.user_anchors();
        if side_chat || anchors.len() < 2 || list_w < RAIL_MIN_LIST_W {
            return None;
        }
        let active_turn = s.active_user_turn().unwrap_or(anchors.len() - 1);
        let sampled = sample_rail_indices(anchors.len(), RAIL_MAX_BARS);
        let active_bar = active_bar_for_turn(&sampled, active_turn);

        let presence = Presence::new(format!("msg-rail-toc-{token}"), s.nav.rail_open)
            .transition(Transition::new(cx.theme().motion_tokens().duration_fast))
            .sample(window, cx);

        let ticks =
            div().v_flex().items_start().py_1().px_1().block_mouse_except_scroll().children(
                sampled.iter().enumerate().map(|(bar_ix, &turn_ix)| {
                    let is_active = bar_ix == active_bar;
                    let item_ix = anchors[turn_ix].item_ix;
                    div()
                        .id(("msg-rail-tick", bar_ix))
                        .group("rail-tick")
                        .py(px(3.))
                        .pr_1()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.with_active(token, |this| this.jump_to_user_turn(item_ix, cx));
                        }))
                        .child(
                            div()
                                .h(px(2.))
                                .w(if is_active { px(18.) } else { px(10.) })
                                .rounded_full()
                                .bg(rgb(if is_active { INK } else { LINE_STRONG }))
                                .when(!is_active, |d| {
                                    d.group_hover("rail-tick", |d| d.w(px(16.)).bg(rgb(INK)))
                                }),
                        )
                }),
            );

        let toc = if presence.should_render() {
            let shown = presence.progress;
            let items = anchors.iter().enumerate().map(|(turn_ix, anchor)| {
                let is_active = turn_ix == active_turn;
                let item_ix = anchor.item_ix;
                div()
                    .id(("msg-rail-item", turn_ix))
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(is_active, |d| d.bg(rgb(SELECTED)).text_color(rgb(INK)))
                    .when(!is_active, |d| {
                        d.text_color(rgb(INK_SOFT)).hover(|d| d.bg(rgb(HOVER)).text_color(rgb(INK)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.with_active(token, |this| this.jump_to_user_turn(item_ix, cx));
                    }))
                    .child(
                        div()
                            .w(px(2.))
                            .h_3()
                            .rounded_full()
                            .flex_shrink_0()
                            .when(is_active, |d| d.bg(rgb(INK))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(TEXT_SMALL)
                            .child(anchor.preview.clone()),
                    )
            });

            Some(
                div().pl_1p5().opacity(shown).child(
                    div()
                        .id(("msg-rail-card", token))
                        .w(rems(15.))
                        .max_h(rems(22.))
                        .rounded_xl()
                        .bg(rgb(CARD))
                        .border_1()
                        .border_color(rgb(LINE))
                        .shadow(float_shadow())
                        .p_1()
                        .occlude()
                        .child(
                            div()
                                .id(("msg-rail-scroll", token))
                                .max_h(rems(21.25))
                                .overflow_y_scroll()
                                .track_scroll(&s.nav.toc_scroll)
                                .v_flex()
                                .gap_0p5()
                                .children(items),
                        ),
                ),
            )
        } else {
            None
        };

        let wrap = div()
            .id(("msg-rail-wrap", token))
            .h_flex()
            .items_center()
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let hovered = *hovered;
                if hovered {
                    this.rail_close_task = None;
                    this.with_active(token, |this| {
                        let s = &mut this.sessions[this.active];
                        s.nav.rail_hovered = true;
                        if !s.nav.rail_open {
                            s.nav.rail_open = true;
                            s.nav.toc_scroll.scroll_to_item(active_turn);
                            App::notify(cx, content_view);
                        }
                    });
                } else {
                    this.with_active(token, |this| {
                        this.sessions[this.active].nav.rail_hovered = false;
                    });
                    this.rail_close_task = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(RAIL_CLOSE_DELAY).await;
                        let _ = this.update(cx, |this, cx| {
                            this.rail_close_task = None;
                            this.with_active(token, |this| {
                                let s = &mut this.sessions[this.active];
                                if !s.nav.rail_hovered && s.nav.rail_open {
                                    s.nav.rail_open = false;
                                    App::notify(cx, content_view);
                                }
                            });
                        });
                    }));
                }
            }))
            .child(ticks)
            .children(toc);

        Some(div().absolute().top_0().bottom_0().left(px(10.)).flex().items_center().child(wrap))
    }

    /// 向上滚动时在阅读列顶部浮出的「上一条用户发了什么」提示条。
    pub(super) fn render_scroll_up_prompt(
        &self,
        token: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let s = self.session();
        let target_turn = if s.nav.banner_armed { s.above_viewport_user_turn() } else { None };
        let show = target_turn.is_some();
        let presence = Presence::new(format!("scroll-up-prompt-{token}"), show)
            .transition(Transition::new(cx.theme().motion_tokens().duration_fast))
            .sample(window, cx);
        if !presence.should_render() {
            return None;
        }
        let anchor =
            target_turn.and_then(|ix| s.user_anchors().get(ix)).or(s.nav.last_banner.as_ref())?;
        let item_ix = anchor.item_ix;
        let preview = anchor.preview.clone();
        let tip = anchor.tooltip.clone();
        let shown = presence.progress;

        let pill = div()
            .id(("scroll-up-prompt-pill", token))
            .relative()
            .h_flex()
            .items_center()
            .gap_2()
            .max_w(relative(0.85))
            .px_3()
            .py_1p5()
            .rounded_xl()
            .bg(rgb(CARD))
            .border_1()
            .border_color(rgb(LINE))
            .shadow(raised_shadow())
            .cursor_pointer()
            .block_mouse_except_scroll()
            .hover(|d| d.bg(rgb(HOVER)))
            .opacity(shown)
            .top(px(-6.) * (1. - shown))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .on_hover(cx.listener(move |this, hovered: &bool, _, _| {
                let hovered = *hovered;
                this.with_active(token, |this| {
                    this.sessions[this.active].nav.banner_hovered = hovered;
                });
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.with_active(token, |this| this.jump_to_user_turn(item_ix, cx));
            }))
            .child(Icon::new(IconAll::ArrowUp).size_3p5().text_color(rgb(INK_SOFT)).flex_shrink_0())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(TEXT_SMALL)
                    .text_color(rgb(INK))
                    .child(preview),
            );

        Some(
            div()
                .absolute()
                .top_2()
                .left_0()
                .right_0()
                .child(self.reading_column(div().flex().justify_center().child(pill))),
        )
    }

    /// 调试钩子：`CLAUDESKTOP_OPEN=chat-nav[:toc]`，构造多轮长对话并把视口停在第四轮正文中间，
    /// 同时触发上滑用户提示条（以及可选的左侧目录展开态），供无头截图验收。
    #[cfg(feature = "headless-screenshot")]
    pub(crate) fn debug_chat_nav(&mut self, mode: &str, cx: &mut Context<Self>) {
        let s = &mut self.sessions[self.active];
        s.title = "对话导航预览".into();
        let prompts = [
            "帮我排查一下虚拟列表在向上滚动时偶发跳动的原因",
            "把 WheelInput 改成按相对位移积分后，触控板和鼠标滚轮还需要分开处理吗？",
            "重构 layout 估高逻辑，支持超长回复拆块并在右侧 Diff 面板保留位置",
            "给聊天区左侧加一个快速跳转短条，并在向上滑动时浮出上一条用户发送的内容",
            "顺便检查一下深色模式与窄窗口下的边缘渐隐和滚动条遮挡情况",
            "最后补一组单元测试和无头截图验收，确认没有布局抖动",
        ];
        let long_reply = (1..=36)
            .map(|n| {
                format!(
                    "{n}. 第 {n} 条排障记录：测量未命中缓存的历史行时，先根据当前阅读列宽与字号估算行高，并在首帧绘制后按实测尺寸逐行回填。"
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");

        let mut target_agent_ix = 0usize;
        for (i, prompt) in prompts.iter().enumerate() {
            s.transcript.push(ChatItem::User {
                text: (*prompt).into(),
                images: Vec::new(),
                files: Default::default(),
            });
            let reply = if i == 3 {
                long_reply.clone()
            } else {
                format!("已完成第 {} 轮处理，相关改动已核对并通过检查。", i + 1)
            };
            if i == 3 {
                target_agent_ix = s.transcript.len();
            }
            s.transcript.push(ChatItem::Agent(reply));
        }

        s.sync_nav_anchors();
        s.display_scroll =
            Some((ListOffset { item_ix: target_agent_ix, offset_in_item: px(160.) }, false));
        s.nav.banner_armed = true;
        s.nav.last_banner = s.user_anchors().get(3).cloned();
        if mode == "toc" {
            s.nav.rail_open = true;
        }
        cx.notify();
    }
}
