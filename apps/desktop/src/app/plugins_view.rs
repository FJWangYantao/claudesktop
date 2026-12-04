//! 设置页「插件」：数据目录 `plugins/` 下的插件，看里面有什么、启用 / 停用。
//!
//! 插件的读取和格式在 `claudesktop_core::plugin`；启用了哪些记在设置的 `plugins_enabled` 里
//! （新放进来的默认停用：钩子和 MCP 服务会在本机跑插件作者写的命令，看过再开）。
//! 启用状态一变就经 `Kernel::set_plugins` 交给已经起来的内核，没起来的内核启动时带上。
//! 斜杠命令在发消息时由界面展开（`submit_to`），所以对所有内核都管用。
//!
//! 也可以填 git 地址安装（`claudesktop_core::plugin_git`，克隆在后台线程跑）；
//! 从 git 装的插件卡片上有「版本」「更新」「卸载」，手动放进来的只有「删除」（确认后移除整个插件文件夹）。
//!
//! 分「已安装」「推荐」两栏，上面一个搜索框。推荐的是官方插件市场里跨平台、装完能用的几个
//! （`claudesktop_core::catalog::PLUGIN_PICKS`），点「安装」只稀疏克隆那一个插件，装好直接启用
//! （是用户在推荐列表里点名要的）；填 git 地址装的仍然默认停用。

use super::ChatApp;
use super::catalog_view::{
    Shelf, ShelfState, list_card, matches, no_match, pick_done, pick_row, shelf_bar,
};
use super::plugin_versions::{short_rev, version_label};
use super::settings_kit::{how_to, note};
use crate::theme::rgb;
use crate::theme::*;
use claudesktop_core::catalog::{PluginPick, all_plugin_picks};
use claudesktop_core::plugin::{self, Plugin};
use claudesktop_core::plugin_git;
use gpui_kit::assets::IconName as IconAll;
use gpui_kit::component::button::{
    Button, ButtonCustomVariant, ButtonVariant, ButtonVariants as _,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 插件页自己的状态：安装地址输入框、进行中的 git 操作、等确认的卸载。
pub(super) struct PluginsForm {
    pub(super) shelf: ShelfState,
    url: Entity<InputState>,
    /// 正在跑的 git 操作（安装 / 更新）；跑着时别的按钮先不让点
    busy: Option<SharedString>,
    /// 正在装的推荐插件（它那一行的按钮转圈）
    installing: Option<&'static str>,
    /// 点了「卸载」、等确认的仓库目录
    confirm_uninstall: Option<PathBuf>,
    /// 上次安装失败的原因：留在输入框下面，改了地址才消失（toast 一会儿就没了，来不及看）
    error: Option<SharedString>,
}

impl PluginsForm {
    pub(super) fn new(window: &mut Window, cx: &mut Context<ChatApp>) -> Self {
        let url = cx.new(|cx| {
            InputState::new(window, cx).placeholder("git 仓库地址，或 GitHub 的「作者/仓库」")
        });
        // 回车直接装
        cx.subscribe_in(&url, window, |this: &mut ChatApp, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => this.install_plugin(window, cx),
                InputEvent::Change if this.plugins_form.error.is_some() => {
                    this.plugins_form.error = None;
                    cx.notify();
                }
                _ => {}
            }
        })
        .detach();
        Self {
            shelf: ShelfState::new("搜索插件名字、说明或指令", window, cx),
            url,
            busy: None,
            installing: None,
            confirm_uninstall: None,
            error: None,
        }
    }
}

impl ChatApp {
    /// 插件页有没有 git 操作在跑（安装 / 更新 / 换版本）。
    pub(super) fn plugins_busy(&self) -> bool {
        self.plugins_form.busy.is_some()
    }

    /// 改「正在跑什么」那行字（None = 没有在跑）。
    pub(super) fn set_plugins_busy(&mut self, text: Option<SharedString>) {
        self.plugins_form.busy = text;
    }

    /// 启用了的插件（按名字记，插件目录里找不到的名字忽略）。
    pub(crate) fn enabled_plugins(&self) -> Vec<Plugin> {
        self.plugins
            .iter()
            .filter(|p| self.settings.plugins_enabled.contains(&p.name))
            .cloned()
            .collect()
    }

    /// 重新扫一遍插件目录，结果交给内核。
    pub(crate) fn rescan_plugins(&mut self, cx: &mut Context<Self>) {
        self.plugins =
            plugin::default_plugins_dir().map(|d| plugin::discover(&d)).unwrap_or_default();
        self.push_plugins();
        cx.notify();
    }

    /// 界面点击「重新扫描」：重扫插件目录并给出轻提示，避免没变化时看似没反应。
    fn rescan_plugins_with_feedback(&mut self, cx: &mut Context<Self>) {
        if plugin::default_plugins_dir().is_none() {
            self.toast(Notification::error("找不到数据目录"), cx);
            return;
        }
        let before: Vec<String> = self.plugins.iter().map(|p| p.name.clone()).collect();
        self.rescan_plugins(cx);
        let after: Vec<String> = self.plugins.iter().map(|p| p.name.clone()).collect();
        self.toast(Notification::success(rescan_summary(&before, &after)), cx);
    }

    /// 把启用的插件交给已经起来的内核（没起来的启动时自己带上，见 `spawn_kernel`）。
    pub(crate) fn push_plugins(&self) {
        let enabled = self.enabled_plugins();
        for kernel in self.kernels.iter().filter_map(|(_, k)| k.kernel.as_ref()) {
            kernel.set_plugins(enabled.clone());
        }
    }

    fn set_plugin_enabled(&mut self, name: String, on: bool, cx: &mut Context<Self>) {
        self.save_ui_pref(
            move |s| {
                s.plugins_enabled.retain(|n| *n != name);
                if on {
                    s.plugins_enabled.push(name.clone());
                }
            },
            cx,
        );
        self.push_plugins();
        cx.notify();
    }

    /// 克隆输入框里的仓库到插件目录；装好的和手动放进来的一样默认停用。
    fn install_plugin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plugins_form.busy.is_some() {
            return;
        }
        let url = self.plugins_form.url.read(cx).value().to_string();
        if let Err(err) = plugin_git::normalize_url(&url) {
            self.plugins_form.error = Some(err.into());
            cx.notify();
            return;
        }
        self.plugins_form.error = None;
        let Some(dir) = plugin::default_plugins_dir() else {
            self.toast(Notification::error("找不到数据目录"), cx);
            return;
        };
        self.plugins_form.busy = Some("正在安装…".into());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { plugin_git::install(&dir, &url) })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.plugins_form.busy = None;
                match result {
                    Ok(repo) => {
                        app.plugins_form.url.update(cx, |s, cx| s.set_value("", window, cx));
                        app.rescan_plugins(cx);
                        let n =
                            app.plugins.iter().filter(|p| p.repo.as_ref() == Some(&repo)).count();
                        let text = match n {
                            0 => "装好了，但没在里面找到插件（看看是不是插件仓库）".to_string(),
                            1 => "装好了，默认停用：看过下面列出的内容再打开".to_string(),
                            n => format!("装好了 {n} 个插件，默认停用：看过下面列出的内容再打开"),
                        };
                        app.toast(Notification::success(text), cx);
                    }
                    Err(err) => app.plugins_form.error = Some(format!("没装上：{err}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 装一个推荐插件：只克隆它那个目录，装好直接启用。指向别的仓库的条目按钉住的版本装。
    fn install_pick(&mut self, pick: &'static PluginPick, cx: &mut Context<Self>) {
        if self.plugins_form.busy.is_some() {
            return;
        }
        let Some(dir) = plugin::default_plugins_dir() else {
            self.toast(Notification::error("找不到数据目录"), cx);
            return;
        };
        // 装好之后还停在「推荐」（栏位自动时会跳去「已安装」），方便接着装
        self.plugins_form.shelf.shelf = Some(Shelf::Picks);
        self.plugins_form.busy = Some(format!("正在安装「{}」…", pick.title).into());
        self.plugins_form.installing = Some(pick.name);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // 市场里的一层目录、钉了版本的按版本检出：同一个入口
                    plugin_git::install_at(
                        &dir,
                        pick.repo_url(),
                        pick.rev,
                        Some(pick.path),
                        pick.name,
                    )
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.plugins_form.busy = None;
                app.plugins_form.installing = None;
                match result {
                    Ok(_) => {
                        app.rescan_plugins(cx);
                        if app.plugins.iter().any(|p| p.name == pick.name) {
                            app.set_plugin_enabled(pick.name.to_string(), true, cx);
                            app.toast(
                                Notification::success(format!("装好了「{}」，已启用", pick.title)),
                                cx,
                            );
                        } else {
                            app.toast(Notification::error("装好了，但没在里面找到插件"), cx);
                        }
                    }
                    Err(err) => app.toast(Notification::error(format!("没装上：{err}")), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `git pull` 一个从 git 装的插件仓库，再重新扫描（内核拿到新内容）。
    fn update_plugin(&mut self, repo: PathBuf, cx: &mut Context<Self>) {
        if self.plugins_form.busy.is_some() {
            return;
        }
        self.plugins_form.busy = Some("正在更新…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result =
                cx.background_executor().spawn(async move { plugin_git::update(&repo) }).await;
            let _ = this.update(cx, |app, cx| {
                app.plugins_form.busy = None;
                match result {
                    Ok(out) => {
                        app.rescan_plugins(cx);
                        let text = if out.contains("up to date") {
                            "已经是最新的"
                        } else {
                            "更新好了"
                        };
                        app.toast(Notification::success(text), cx);
                    }
                    Err(err) => app.toast(Notification::error(format!("更新失败：{err}")), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 删掉插件目录下的整个插件文件夹，它带来的插件一并从启用名单里拿掉。
    fn uninstall_plugin(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        self.plugins_form.confirm_uninstall = None;
        let Some(dir) = plugin::default_plugins_dir() else {
            return;
        };
        if let Err(err) = plugin::remove(&dir, &target) {
            self.toast(Notification::error(err), cx);
            cx.notify();
            return;
        }
        let names: Vec<String> = self
            .plugins
            .iter()
            .filter(|p| p.install_dir(&dir).as_ref() == Some(&target))
            .map(|p| p.name.clone())
            .collect();
        self.save_ui_pref(move |s| s.plugins_enabled.retain(|n| !names.contains(n)), cx);
        self.rescan_plugins(cx);
    }

    /// 在资源管理器里打开插件目录（还没有就建一个）。
    fn open_plugins_dir(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = plugin::default_plugins_dir() else {
            self.toast(Notification::error("找不到数据目录"), cx);
            return;
        };
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.toast(Notification::error(format!("建不了 {}：{err}", dir.display())), cx);
            return;
        }
        cx.open_with_system(&dir);
    }

    pub(super) fn render_plugins(&self, cx: &mut Context<Self>) -> Div {
        let plugins_dir = plugin::default_plugins_dir();
        let dir =
            plugins_dir.as_ref().map_or_else(|| "plugins".into(), |p| p.display().to_string());
        let actions = div()
            .h_flex()
            .gap_1p5()
            .child(
                Self::text_button("plugins-open", "打开插件目录", false)
                    .small()
                    .tooltip(dir.clone())
                    .on_click(cx.listener(|this, _, _, cx| this.open_plugins_dir(cx))),
            )
            .child(
                Self::text_button("plugins-rescan", "重新扫描", false)
                    .small()
                    .on_click(cx.listener(|this, _, _, cx| this.rescan_plugins_with_feedback(cx))),
            )
            .into_any_element();
        let busy = self.plugins_form.busy.clone();
        let shelf = &self.plugins_form.shelf;
        let query = shelf.query(cx);
        let bar = shelf_bar(
            "plugins-shelf",
            shelf,
            self.plugins.len(),
            all_plugin_picks().count(),
            |this| &mut this.plugins_form.shelf,
            cx,
        )
        .child(actions);
        let mut body = div().v_flex().gap_3().child(bar);
        body = match shelf.current(self.plugins.len()) {
            Shelf::Picks => body.child(self.plugin_picks(&query, cx)).child(self.git_install(cx)),
            Shelf::Installed if self.plugins.is_empty() => body.child(how_to(
                "还没有插件",
                &[
                    "在「推荐」里挑一个点「安装」",
                    "别的插件：在「推荐」最下面填「作者/仓库」或 git 地址",
                    "也可以把插件文件夹放进插件目录，再「重新扫描」",
                ],
            )),
            Shelf::Installed => {
                let mut list = div().v_flex().gap_2();
                let mut shown = 0;
                for (i, p) in self.plugins.iter().enumerate() {
                    let commands: Vec<&str> = p.commands.iter().map(|c| c.name.as_str()).collect();
                    let skills: Vec<&str> = p.skills.iter().map(|s| s.name.as_str()).collect();
                    let description = p.display_description();
                    let fields = [&[p.name.as_str(), description][..], &commands, &skills].concat();
                    if !matches(&query, &fields) {
                        continue;
                    }
                    list = list.child(self.plugin_card(i, p, plugins_dir.as_deref(), cx));
                    shown += 1;
                }
                body.child(if shown == 0 { no_match(&query) } else { list })
            }
        };
        let body = body.when_some(busy, |d, text| {
            d.child(div().text_size(TEXT_SMALL).text_color(rgb(INK_SOFT)).child(text))
        });
        let notes = div().v_flex().gap_1().child(note(
            IconAll::ShieldCheck,
            "填地址装的插件默认停用：它会在本机运行作者写的命令，看过再启用",
        ));
        body.child(notes)
    }

    /// 「推荐」栏：官方市场里的常用插件 + 别的仓库里的几个，装过的写「已启用」或给「启用」按钮。
    fn plugin_picks(&self, query: &str, cx: &mut Context<Self>) -> Div {
        let busy = self.plugins_form.busy.is_some();
        let mut card = list_card();
        let mut shown = 0;
        for (i, pick) in all_plugin_picks().enumerate() {
            let (title, name, description) = (pick.title, pick.name, pick.description);
            if !matches(query, &[name, title, description]) {
                continue;
            }
            let installed = self.plugins.iter().any(|p| p.name == name);
            let enabled = self.settings.plugins_enabled.iter().any(|n| n == name);
            let action = if installed && enabled {
                pick_done("已启用").into_any_element()
            } else if installed {
                Self::text_button(("plugin-pick-on", i), "启用", false)
                    .small()
                    .with_variant(ButtonVariant::Secondary)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_plugin_enabled(name.to_string(), true, cx)
                    }))
                    .into_any_element()
            } else if self.plugins_form.installing == Some(name) {
                div()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(TEXT_SMALL)
                    .text_color(rgb(INK_SOFT))
                    .child(super::motion::spinner())
                    .child("安装中…")
                    .into_any_element()
            } else {
                Self::text_button(("plugin-pick", i), "安装", false)
                    .small()
                    .with_variant(ButtonVariant::Secondary)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.install_pick(pick, cx)))
                    .into_any_element()
            };
            // 指向别的仓库的条目：标出仓库和钉住的版本（和官方市场里的一眼区分开）
            let source = pick.repo.map_or_else(
                || "".to_string(),
                |repo| {
                    let short = repo.rsplit('/').next().unwrap_or(repo);
                    if pick.rev.is_empty() {
                        short.to_string()
                    } else {
                        format!("{short}@{}", short_rev(pick.rev))
                    }
                },
            );
            card = card.child(pick_row(shown == 0, title, name, &source, description, action));
            shown += 1;
        }
        if shown == 0 { no_match(query) } else { card }
    }

    /// 推荐里没有的：填 git 地址装（回车也行），失败原因留在下面。
    fn git_install(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.plugins_form.busy.is_some();
        let installing_url = busy && self.plugins_form.installing.is_none();
        let error = self.plugins_form.error.clone();
        div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .text_size(TEXT_SMALL)
                    .text_color(rgb(INK_SOFT))
                    .child("不在列表里的：填 git 地址安装（Claude Code 插件市场仓库也行）"),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .rounded_lg()
                            .border_1()
                            .border_color(rgb(LINE))
                            .bg(rgb(CARD))
                            .px_1()
                            .child(
                                Input::new(&self.plugins_form.url)
                                    .appearance(false)
                                    .bordered(false),
                            ),
                    )
                    .child(
                        Self::text_button("plugins-install", "安装", true)
                            .when(installing_url, |b| b.loading(true))
                            .disabled(busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.install_plugin(window, cx)),
                            ),
                    ),
            )
            .when_some(error, |d, text| d.child(note(IconAll::CircleX, text).text_color(rgb(RED))))
    }

    /// 一个插件：名字、版本、开关、说明，下面逐项列出它带来的东西（钩子和 MCP 要跑的命令写全）。
    fn plugin_card(
        &self,
        i: usize,
        p: &Plugin,
        plugins_dir: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Div {
        let on = self.settings.plugins_enabled.contains(&p.name);
        let name = p.name.clone();
        let description = p.display_description();
        let remove_target = plugins_dir.and_then(|d| p.install_dir(d));
        let remove_label = if p.repo.is_some() { "卸载" } else { "删除" };
        let line = |label: &'static str, text: String| {
            div()
                .h_flex()
                .items_start()
                .gap_2()
                .text_size(TEXT_SMALL)
                .child(div().w(rems(4.5)).flex_shrink_0().text_color(rgb(INK_SOFT)).child(label))
                .child(div().flex_1().min_w_0().text_color(rgb(INK)).child(text))
        };
        let mut contents = div().v_flex().gap_1();
        if !p.commands.is_empty() {
            let names: Vec<String> = p.commands.iter().map(|c| format!("/{}", c.name)).collect();
            contents = contents.child(line("指令", names.join("  ")));
        }
        if !p.skills.is_empty() {
            let names: Vec<&str> = p.skills.iter().map(|s| s.name.as_str()).collect();
            contents = contents.child(line("技能", names.join("、")));
        }
        // 子 agent：工具清单写出来（没写 = 全部工具），看得出它能不能改文件、跑命令
        for a in &p.agents {
            let tools = a.tools.as_ref().map_or_else(|| "全部工具".to_string(), |t| t.join(", "));
            contents = contents.child(line("子 agent", format!("{}：{tools}", a.name)));
        }
        for s in &p.mcp_servers {
            // 远程的写地址，本地的写命令
            let target = if s.url.is_empty() {
                std::iter::once(s.command.as_str())
                    .chain(s.args.iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                s.url.clone()
            };
            contents = contents.child(line("MCP", format!("{}：{target}", s.name)));
        }
        for h in &p.hooks {
            let when = match h.matcher.trim() {
                "" | "*" => h.event.label().to_string(),
                m => format!("{}（{m}）", h.event.label()),
            };
            contents = contents.child(line("钩子", format!("{when}：{}", h.command)));
        }
        let empty = p.commands.is_empty()
            && p.skills.is_empty()
            && p.agents.is_empty()
            && p.mcp_servers.is_empty()
            && p.hooks.is_empty();
        div()
            .v_flex()
            .gap_2()
            .px_3()
            .py_2p5()
            .rounded_xl()
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(CARD))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconAll::Blocks).size_4().text_color(rgb(INK_SOFT)))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(TEXT_BODY)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(INK))
                            .child(p.name.clone()),
                    )
                    .when_some(p.version.clone(), |d, v| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_size(TEXT_SMALL)
                                .text_color(rgb(INK_SOFT))
                                .child(version_label(&v)),
                        )
                    })
                    .child(div().flex_1())
                    // 从 git 装的：换版本（按 tag）、更新（卡片自带边框，按钮不描边）
                    .when_some(p.repo.clone(), |d, repo| {
                        let update = repo.clone();
                        d.child(super::plugin_versions::version_chip(
                            i,
                            p,
                            cx.entity(),
                            self.menu_focus.clone(),
                        ))
                        .child(
                            Self::text_button(("plugin-update", i), "更新", false)
                                .small()
                                .with_variant(ButtonVariant::Secondary)
                                .disabled(self.plugins_form.busy.is_some())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_plugin(update.clone(), cx)
                                })),
                        )
                    })
                    .when_some(remove_target, |d, target| {
                        d.child(
                            Button::new(("plugin-uninstall", i))
                                .small()
                                .label(remove_label)
                                .cursor_pointer()
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .foreground(rgb(RED).into())
                                        .hover(rgb(HOVER).into())
                                        .active(rgb(HOVER).into()),
                                )
                                .disabled(self.plugins_form.busy.is_some())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.plugins_form.confirm_uninstall = Some(target.clone());
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Switch::new(("plugin-enabled", i)).checked(on).color(rgb(CORAL)).on_change(
                            cx.listener(move |this, checked: &bool, _, cx| {
                                this.set_plugin_enabled(name.clone(), *checked, cx)
                            }),
                        ),
                    ),
            )
            .when(!description.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(TEXT_SMALL)
                        .text_color(rgb(INK_SOFT))
                        .child(description.to_string()),
                )
            })
            .child(if empty {
                div()
                    .text_size(TEXT_SMALL)
                    .text_color(rgb(INK_SOFT))
                    .child("没找到指令、技能、MCP 服务或钩子")
            } else {
                contents
            })
            .children(p.problems.iter().map(|problem| {
                div().text_size(TEXT_SMALL).text_color(rgb(RED)).child(problem.clone())
            }))
            .when_some(self.uninstall_prompt(i, p, plugins_dir, cx), |d, prompt| d.child(prompt))
    }

    /// 点了「卸载」/「删除」之后卡片底部的确认行：删哪个目录、连带几个插件。
    fn uninstall_prompt(
        &self,
        i: usize,
        p: &Plugin,
        plugins_dir: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let d = plugins_dir?;
        let target =
            p.install_dir(d).filter(|t| self.plugins_form.confirm_uninstall.as_ref() == Some(t))?;
        let siblings =
            self.plugins.iter().filter(|q| q.install_dir(d).as_ref() == Some(&target)).count();
        let folder =
            target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let what = if siblings > 1 {
            format!("从插件目录删除 {folder} 文件夹（连同其中 {siblings} 个插件）？")
        } else {
            format!("从插件目录删除 {folder} 文件夹？")
        };
        Some(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().text_size(TEXT_SMALL).text_color(rgb(RED)).child(what),
                )
                .child(
                    Self::text_button(("plugin-uninstall-yes", i), "删除", false)
                        .small()
                        .with_variant(ButtonVariant::Danger)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.uninstall_plugin(target.clone(), cx)
                        })),
                )
                .child(
                    Self::text_button(("plugin-uninstall-no", i), "取消", false)
                        .small()
                        .with_variant(ButtonVariant::Secondary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.plugins_form.confirm_uninstall = None;
                            cx.notify();
                        })),
                ),
        )
    }
}

fn rescan_summary(before: &[String], after: &[String]) -> String {
    let mut before_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for name in before {
        *before_counts.entry(name.as_str()).or_default() += 1;
    }
    let mut after_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for name in after {
        *after_counts.entry(name.as_str()).or_default() += 1;
    }
    let added: usize = after_counts
        .iter()
        .map(|(k, &n)| n.saturating_sub(before_counts.get(k).copied().unwrap_or(0)))
        .sum();
    let removed: usize = before_counts
        .iter()
        .map(|(k, &n)| n.saturating_sub(after_counts.get(k).copied().unwrap_or(0)))
        .sum();
    match (added, removed) {
        (0, 0) if after.is_empty() => "已重新扫描：插件目录里还没有插件".into(),
        (0, 0) => format!("已重新扫描：共 {} 个插件，无变化", after.len()),
        (a, 0) => format!("已重新扫描：新增 {a} 个，共 {} 个插件", after.len()),
        (0, r) => format!("已重新扫描：移除 {r} 个，共 {} 个插件", after.len()),
        (a, r) => format!("已重新扫描：新增 {a} 个、移除 {r} 个，共 {} 个插件", after.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::rescan_summary;

    fn list(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_string()).collect()
    }

    #[core::prelude::v1::test]
    fn rescan_summary_reports_all_change_shapes() {
        assert_eq!(rescan_summary(&[], &[]), "已重新扫描：插件目录里还没有插件");
        assert_eq!(
            rescan_summary(&list(&["a", "b"]), &list(&["a", "b"])),
            "已重新扫描：共 2 个插件，无变化"
        );
        assert_eq!(
            rescan_summary(&list(&["a"]), &list(&["a", "b", "c"])),
            "已重新扫描：新增 2 个，共 3 个插件"
        );
        assert_eq!(
            rescan_summary(&list(&["a", "b", "c"]), &list(&["a"])),
            "已重新扫描：移除 2 个，共 1 个插件"
        );
        assert_eq!(
            rescan_summary(&list(&["a", "b"]), &list(&["a", "c", "d"])),
            "已重新扫描：新增 2 个、移除 1 个，共 3 个插件"
        );
    }
}
