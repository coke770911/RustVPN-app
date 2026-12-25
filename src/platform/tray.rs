//! 系統匣（通知區域）圖示：視窗最小化時隱藏到系統匣，VPN 與轉發在背景繼續運作。
//!
//! 目前只在 Windows 實作；其他平台 `Tray::new` 回傳 `None`，最小化維持系統預設行為。
//!
//! 實作注意：視窗隱藏後 eframe 不保證繼續呼叫 `update()`，所以「還原視窗」不能靠
//! `ViewportCommand`，而是在系統匣的事件處理函式裡直接呼叫 Win32 `ShowWindow`。

use eframe::egui::IconData;

/// 視窗圖示（256 像素）。圖檔由 `scripts/make-icon.py` 產生。
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../../assets/icon/rustvpn-256.png");
/// 系統匣圖示（32 像素，線條較粗的簡化版）。
#[cfg(windows)]
const TRAY_ICON_PNG: &[u8] = include_bytes!("../../assets/icon/rustvpn-32.png");

/// 視窗與工作列用的程式圖示；圖檔無法解碼時回傳 `None`，改用系統預設圖示。
pub fn window_icon() -> Option<IconData> {
    eframe::icon_data::from_png_bytes(WINDOW_ICON_PNG).ok()
}

#[cfg(windows)]
pub use windows_impl::Tray;

#[cfg(not(windows))]
use tokio::sync::mpsc::UnboundedSender;

#[cfg(not(windows))]
use crate::runtime::UiCommand;

#[cfg(not(windows))]
pub struct Tray;

#[cfg(not(windows))]
impl Tray {
    pub fn new(
        _cc: &eframe::CreationContext<'_>,
        _commands: UnboundedSender<UiCommand>,
    ) -> Option<Self> {
        None
    }

    pub fn hide_window(&self) {}
}

#[cfg(windows)]
mod windows_impl {
    use eframe::egui;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use tokio::sync::mpsc::UnboundedSender;
    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindow, SW_HIDE, SW_RESTORE,
    };

    use crate::runtime::UiCommand;

    pub struct Tray {
        /// 圖示在這個值被丟棄時從系統匣移除。
        _icon: TrayIcon,
        /// 主視窗代碼，以整數保存（事件處理函式必須是 Send + Sync）。
        hwnd: isize,
    }

    impl Tray {
        /// 建立系統匣圖示。失敗時回傳 `None`，程式照常運作，只是最小化不會縮到系統匣。
        pub fn new(
            cc: &eframe::CreationContext<'_>,
            commands: UnboundedSender<UiCommand>,
        ) -> Option<Self> {
            let hwnd: isize = match cc.window_handle().ok()?.as_raw() {
                RawWindowHandle::Win32(handle) => handle.hwnd.get(),
                _ => return None,
            };

            let show: MenuItem = MenuItem::new("顯示視窗", true, None);
            let disconnect: MenuItem = MenuItem::new("中斷連線", true, None);
            let quit: MenuItem = MenuItem::new("結束", true, None);
            let menu: Menu = Menu::new();
            menu.append_items(&[&show, &disconnect, &PredefinedMenuItem::separator(), &quit])
                .ok()?;

            let image: egui::IconData =
                eframe::icon_data::from_png_bytes(super::TRAY_ICON_PNG).ok()?;
            let icon: Icon = Icon::from_rgba(image.rgba, image.width, image.height).ok()?;
            let tray: TrayIcon = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip("RustVPN 分流客戶端")
                .with_icon(icon)
                .build()
                .ok()?;

            let show_id: MenuId = show.id().clone();
            let disconnect_id: MenuId = disconnect.id().clone();
            let quit_id: MenuId = quit.id().clone();
            let ctx: egui::Context = cc.egui_ctx.clone();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
                if event.id == show_id {
                    restore_window(hwnd);
                    ctx.request_repaint();
                } else if event.id == disconnect_id {
                    let _ = commands.send(UiCommand::Disconnect);
                } else if event.id == quit_id {
                    // 先還原視窗讓畫面迴圈恢復，再送出關閉指令（由 on_exit 收尾）。
                    restore_window(hwnd);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    ctx.request_repaint();
                }
            })));

            let ctx: egui::Context = cc.egui_ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                let left_click: bool = matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    }
                );
                if left_click {
                    restore_window(hwnd);
                    ctx.request_repaint();
                }
            }));

            Some(Self { _icon: tray, hwnd })
        }

        /// 把（已最小化的）視窗隱藏，工作列上的按鈕也會消失，只留系統匣圖示。
        pub fn hide_window(&self) {
            // SAFETY：hwnd 是本程式主視窗的有效代碼；ShowWindow 對無效代碼只會回傳失敗。
            unsafe {
                ShowWindow(self.hwnd as HWND, SW_HIDE);
            }
        }
    }

    fn restore_window(hwnd: isize) {
        // SAFETY：同上。
        unsafe {
            ShowWindow(hwnd as HWND, SW_RESTORE);
            SetForegroundWindow(hwnd as HWND);
        }
    }
}
