//! RustVPN：跨平台應用程式層級分離通道（Application-Level Split Tunneling）VPN 客戶端。
//!
//! 執行緒模型：
//! - 主執行緒：`eframe::App`（UI 渲染）
//! - 背景執行緒：`tokio` Runtime（VPN 後端、Port 轉發、SOCKS5）
//!
//! 兩者的溝通方式見 `runtime.rs`。

// Release 版在 Windows 隱藏主控台視窗；Debug 版保留，方便看 tracing 輸出。
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod config;
mod credentials;
mod fortissl;
mod interface_proxy;
mod listener;
mod platform;
mod runtime;
mod state;
mod vpn_manager;

use eframe::egui;

const ICON_SIZE: u32 = 64;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    let options: eframe::NativeOptions = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustVPN 分流客戶端")
            .with_icon(egui::IconData {
                rgba: platform::tray::app_icon_rgba(ICON_SIZE),
                width: ICON_SIZE,
                height: ICON_SIZE,
            })
            .with_inner_size([760.0, 640.0])
            .with_min_inner_size([620.0, 480.0]),
        ..Default::default()
    };

    eframe::run_native(
        "RustVPN",
        options,
        Box::new(|cc| Ok(Box::new(app::VpnApp::new(cc)?))),
    )
}
