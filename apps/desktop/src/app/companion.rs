//! 输入框边沿的小伙伴。命中区域固定；静置只在下个动作开始时唤醒自己的视图。
use crate::settings::Companion;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

pub(super) fn view(kind: Companion, window: &mut Window, cx: &mut App) -> Entity<CompanionView> {
    let id = match kind {
        Companion::Cat => "composer-cat",
        Companion::RedPanda => "composer-red-panda",
        Companion::LongTailedTit => "composer-tit",
    };
    let state = window.use_keyed_state(id, cx, |window, cx| {
        cx.new(|cx| {
            cx.observe_window_activation(window, |this: &mut CompanionView, _, cx| {
                this.rest();
                cx.notify();
            })
            .detach();
            CompanionView { kind, action: None, step: 0, next_idle: 0, wake: None }
        })
    });
    state.read(cx).clone()
}

#[derive(Clone, Copy)]
enum Action {
    Breathe,
    Look,
    Doze,
    Bounce,
    Nuzzle,
    Hop,
    Greet,
}

impl Action {
    // 每拍是水平位移、离地高度、身高变化；形变锚在脚底。
    fn frames(self) -> &'static [(i8, i8, i8)] {
        match self {
            Self::Breathe => &[(0, 0, -1), (0, 0, -2), (0, 0, -1)],
            Self::Look => &[(-1, 0, 1), (-2, 0, 2), (-2, 0, 2), (-1, 0, 1)],
            Self::Doze => &[(0, 0, -1), (0, 0, -2), (0, 0, -2), (0, 0, -1)],
            Self::Bounce => &[(0, 0, -2), (0, 3, 1), (0, 6, 1), (0, 2, 0), (0, 0, -2)],
            Self::Nuzzle => &[(-1, 0, -1), (-3, 0, -2), (-2, 0, -1), (1, 0, 1), (0, 0, 0)],
            Self::Hop => &[(0, 0, -1), (-2, 3, 1), (-4, 5, 0), (-5, 0, -1), (-3, 3, 1), (0, 0, 0)],
            Self::Greet => &[(0, 0, 1), (1, 0, 2), (1, 0, 2), (0, 0, 1)],
        }
    }

    fn beat(self) -> u64 {
        match self {
            Self::Breathe | Self::Doze => 330,
            Self::Look | Self::Greet => 180,
            _ => 115,
        }
    }
}

pub(super) struct CompanionView {
    kind: Companion,
    action: Option<Action>,
    step: usize,
    next_idle: usize,
    wake: Option<Task<()>>,
}

impl CompanionView {
    fn rest(&mut self) {
        self.wake = None;
        self.action = None;
        self.step = 0;
    }

    fn start(&mut self, action: Action, cx: &mut Context<Self>) {
        self.rest();
        self.action = Some(action);
        cx.notify();
    }

    fn click_action(&self) -> Action {
        match self.kind {
            Companion::Cat => Action::Nuzzle,
            Companion::RedPanda => Action::Bounce,
            Companion::LongTailedTit => Action::Hop,
        }
    }

    fn advance(&mut self) {
        if let Some(action) = self.action {
            self.step += 1;
            if self.step == action.frames().len() {
                self.rest();
            }
        } else {
            let sequence = match self.kind {
                Companion::Cat => [Action::Breathe, Action::Doze, Action::Nuzzle],
                Companion::RedPanda => [Action::Look, Action::Breathe, Action::Nuzzle],
                Companion::LongTailedTit => [Action::Look, Action::Hop, Action::Doze],
            };
            self.action = Some(sequence[self.next_idle]);
            self.next_idle = (self.next_idle + 1) % sequence.len();
        }
    }
}

impl Render for CompanionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = window.is_window_active() && !cx.reduce_motion();
        if !active {
            self.rest();
        } else if self.wake.is_none() {
            let delay = self.action.map(Action::beat).unwrap_or([4800, 7100, 5600][self.next_idle]);
            let timer = cx.background_executor().timer(Duration::from_millis(delay));
            self.wake = Some(cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |this, cx| {
                    this.wake = None;
                    this.advance();
                    cx.notify();
                });
            }));
        }
        let (x, lift, stretch) = self.action.map(|a| a.frames()[self.step]).unwrap_or_default();
        let spark = match (self.kind, self.action) {
            (_, Some(Action::Doze)) => Some("z"),
            (Companion::Cat, Some(Action::Nuzzle)) => Some("♥"),
            (Companion::LongTailedTit, Some(Action::Hop)) => Some("♪"),
            _ => None,
        };
        div()
            .id("composer-companion")
            .relative()
            .w(px(48.))
            .h(px(36.))
            .when(active, |d| {
                d.cursor_pointer()
                    .on_hover(cx.listener(|this, entered: &bool, _, cx| {
                        if *entered {
                            this.start(Action::Greet, cx);
                        }
                    }))
                    .on_click(cx.listener(|this, _, _, cx| this.start(this.click_action(), cx)))
            })
            .child(
                div()
                    .absolute()
                    .right(px(2. - f32::from(x)))
                    .bottom(px(f32::from(lift)))
                    .w(px(38.))
                    .h(px(32. + f32::from(stretch)))
                    .child(
                        img(crate::assets::companion_image(self.kind))
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    ),
            )
            .when_some(spark, |d, mark| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(4.))
                        .text_size(px(10.))
                        .text_color(crate::theme::rgb(crate::theme::INK_SOFT))
                        .child(mark),
                )
            })
    }
}

#[cfg(all(test, feature = "headless-screenshot"))]
mod tests {
    use super::{Action, Companion, CompanionView};
    use gpui_kit::{Modifiers, point, px};
    use gpui_screenshot as gpui;
    use std::time::Duration;

    #[gpui::test]
    fn hover_click_and_idle_advance_on_the_same_view(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| CompanionView {
            kind: Companion::Cat,
            action: None,
            step: 0,
            next_idle: 0,
            wake: None,
        });
        cx.update(|window, app| {
            app.set_reduce_motion(false);
            window.activate_window();
            window.refresh();
        });
        cx.run_until_parked();
        let pos = point(px(15.), px(15.));
        cx.simulate_mouse_move(pos, None, Modifiers::default());
        cx.update(|_, app| assert!(matches!(view.read(app).action, Some(Action::Greet))));
        cx.simulate_click(pos, Modifiers::default());
        cx.update(|_, app| assert!(matches!(view.read(app).action, Some(Action::Nuzzle))));
        for _ in Action::Nuzzle.frames() {
            cx.executor().advance_clock(Duration::from_millis(Action::Nuzzle.beat()));
            cx.run_until_parked();
        }
        cx.update(|_, app| assert!(view.read(app).action.is_none()));
        cx.executor().advance_clock(Duration::from_millis(4800));
        cx.run_until_parked();
        cx.update(|_, app| assert!(matches!(view.read(app).action, Some(Action::Breathe))));
    }
}
