//! 主窗口关闭选择与 Windows 通知区域。仅在托管期间注册图标，复用窗口消息循环。
use super::ChatApp;
use crate::settings::CloseAction;
use gpui_kit::component::{checkbox::Checkbox, notification::Notification, *};
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use windows::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows::core::{PCWSTR, w};

impl ChatApp {
    pub(crate) fn install_close_handler(window: &Window, cx: &Context<Self>) {
        let Some(hwnd) = window_hwnd(window) else { return };
        let app = cx.weak_entity();
        let prompt = RefCell::new(Weak::new());
        window.on_window_should_close(cx, move |window, cx| {
            let Some(app) = app.upgrade() else { return true };
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                unsafe { detach(hwnd) };
                cx.quit();
                return false;
            }
            match app.read(cx).settings.close_action {
                CloseAction::Exit => cx.quit(),
                CloseAction::Background => {
                    if let Err(err) = hide_to_tray(window) {
                        app.update(cx, |this, cx| {
                            this.toast(Notification::error(err.to_string()), cx)
                        });
                    }
                }
                CloseAction::Ask => {
                    if prompt.borrow().upgrade().is_some() {
                        return false;
                    }
                    prompt.replace(Self::open_close_prompt(app, window, cx));
                }
            }
            false
        });
    }

    pub(crate) fn open_close_prompt(
        app: Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Weak<Cell<bool>> {
        let remember = Rc::new(Cell::new(false));
        let active = Rc::downgrade(&remember);
        window.open_dialog(cx, move |dialog, window, _| {
            let checked = remember.clone();
            let button = |id, label, action| {
                let remember = remember.clone();
                let app = app.clone();
                Self::text_button(id, label, action == CloseAction::Background).on_click(
                    move |_, window, cx| {
                        window.close_dialog(cx);
                        if action == CloseAction::Background
                            && let Err(err) = hide_to_tray(window)
                        {
                            app.update(cx, |this, cx| {
                                this.toast(Notification::error(err.to_string()), cx)
                            });
                            return;
                        }
                        if remember.get() {
                            app.update(cx, |this, cx| {
                                this.save_ui_pref(|s| s.close_action = action, cx);
                                cx.notify();
                            });
                        }
                        if action == CloseAction::Exit {
                            cx.quit();
                        }
                    },
                )
            };
            dialog.title("关闭主窗口？").w(rems(25.).to_pixels(window.rem_size())).child(
                div()
                    .v_flex()
                    .gap_4()
                    .child("后台托管会保留当前会话，点击系统托盘图标即可返回。")
                    .child(
                        Checkbox::new("remember-close")
                            .label("不再提醒")
                            .checked(checked.get())
                            .on_click(move |value, window, _| {
                                checked.set(*value);
                                window.refresh();
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .justify_end()
                            .gap_2()
                            .child(button("close-exit", "直接退出", CloseAction::Exit))
                            .child(button("close-background", "后台托管", CloseAction::Background)),
                    ),
            )
        });
        active
    }
}

const TRAY_MESSAGE: u32 = WM_APP + 117;
const ICON_ID: u32 = 1;

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn add_icon(hwnd: HWND) -> anyhow::Result<()> {
    let mut icon = icon_data(hwnd);
    icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    icon.uCallbackMessage = TRAY_MESSAGE;
    // build.rs 把应用图标嵌入 1 号资源。LoadIconW 返回共享句柄。
    unsafe {
        icon.hIcon = LoadIconW(Some(GetModuleHandleW(None)?.into()), PCWSTR(1 as _))?;
        for (dest, ch) in icon.szTip.iter_mut().zip("claudesktop".encode_utf16()) {
            *dest = ch;
        }
        anyhow::ensure!(Shell_NotifyIconW(NIM_ADD, &icon).as_bool(), "无法添加系统托盘图标");
    }
    Ok(())
}

fn window_hwnd(window: &Window) -> Option<HWND> {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    Some(HWND(handle.hwnd.get() as _))
}

/// 点系统通知也可返回托管中的窗口，和点托盘图标共用恢复路径。
pub(super) fn restore_if_hosted(window: &Window) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            if GetWindowSubclass(hwnd, Some(tray_proc), 1, None).as_bool() {
                restore(hwnd);
            }
        }
    }
}

fn hide_to_tray(window: &Window) -> anyhow::Result<()> {
    let hwnd = window_hwnd(window).ok_or_else(|| anyhow::anyhow!("无法获取主窗口"))?;
    unsafe {
        let restart = RegisterWindowMessageW(w!("TaskbarCreated"));
        anyhow::ensure!(
            restart != 0 && SetWindowSubclass(hwnd, Some(tray_proc), 1, restart as usize).as_bool(),
            "无法启用系统托盘"
        );
        if let Err(err) = add_icon(hwnd) {
            let _ = RemoveWindowSubclass(hwnd, Some(tray_proc), 1);
            return Err(err);
        }
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    Ok(())
}

unsafe fn detach(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
        let _ = RemoveWindowSubclass(hwnd, Some(tray_proc), 1);
    }
}

unsafe fn restore(hwnd: HWND) {
    unsafe {
        detach(hwnd);
        let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
    }
}

unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    restart: usize,
) -> LRESULT {
    unsafe {
        if msg == TRAY_MESSAGE && wp.0 == ICON_ID as usize {
            match lp.0 as u32 {
                WM_LBUTTONUP => restore(hwnd),
                WM_RBUTTONUP => {
                    if let Ok(menu) = CreatePopupMenu() {
                        let _ = AppendMenuW(menu, MF_STRING, 1, w!("打开主窗口"));
                        let _ = AppendMenuW(menu, MF_STRING, 2, w!("退出 claudesktop"));
                        let mut point = POINT::default();
                        let _ = GetCursorPos(&mut point);
                        let _ = SetForegroundWindow(hwnd);
                        let choice = TrackPopupMenu(
                            menu,
                            TPM_RETURNCMD | TPM_RIGHTBUTTON,
                            point.x,
                            point.y,
                            None,
                            hwnd,
                            None,
                        );
                        let _ = DestroyMenu(menu);
                        match choice.0 {
                            1 => restore(hwnd),
                            2 => {
                                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            return LRESULT(0);
        }
        if msg == restart as u32 && add_icon(hwnd).is_err() {
            restore(hwnd);
        } else if msg == WM_NCDESTROY {
            detach(hwnd);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}
