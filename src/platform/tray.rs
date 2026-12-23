//! 系統匣（通知區域）圖示：視窗最小化時隱藏到系統匣，VPN 與轉發在背景繼續運作。
//!
//! 目前只在 Windows 實作；其他平台 `Tray::new` 回傳 `None`，最小化維持系統預設行為。
//!
//! 實作注意：視窗隱藏後 eframe 不保證繼續呼叫 `update()`，所以「還原視窗」不能靠
//! `ViewportCommand`，而是在系統匣的事件處理函式裡直接呼叫 Win32 `ShowWindow`。

/// 產生程式圖示（RGBA）：藍色圓底加白色盾牌，視窗與系統匣共用。
pub fn app_icon_rgba(size: u32) -> Vec<u8> {
    let mut pixels: Vec<u8> = Vec::with_capacity((size * size * 4) as usize);
    let half: f32 = size as f32 / 2.0;
    for y in 0..size {
        for x in 0..size {
            // 正規化到 -1.0 ~ 1.0
            let dx: f32 = (x as f32 + 0.5 - half) / half;
            let dy: f32 = (y as f32 + 0.5 - half) / half;
            let inside_circle: bool = dx * dx + dy * dy <= 1.0;
            // 盾牌：上半部是矩形，下半部往中心收成尖端。
            let shield_half_width: f32 = if dy < 0.05 {
                0.46
            } else {
                0.46 * (1.0 - (dy - 0.05) / 0.6)
            };
            let inside_shield: bool = (-0.5..=0.65).contains(&dy) && dx.abs() <= shield_half_width;
            let color: [u8; 4] = match (inside_circle, inside_shield) {
                (true, true) => [255, 255, 255, 255],
                (true, false) => [31, 111, 235, 255],
                (false, _) => [0, 0, 0, 0],
            };
            pixels.extend_from_slice(&color);
        }
    }
    pixels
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

    const ICON_SIZE: u32 = 32;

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

            let icon: Icon =
                Icon::from_rgba(super::app_icon_rgba(ICON_SIZE), ICON_SIZE, ICON_SIZE).ok()?;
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
