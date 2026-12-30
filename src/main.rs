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

/// 主視窗標題。單一執行個體檢查靠這個標題找出已經在執行的視窗，兩邊必須一致。
const WINDOW_TITLE: &str = "RustVPN 分流客戶端";

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    // 已經有一份在執行：原本的視窗已被叫回前景，這一份直接結束。
    if !platform::single_instance::acquire(WINDOW_TITLE) {
        return Ok(());
    }

    let mut viewport: egui::ViewportBuilder = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_inner_size([760.0, 640.0])
        .with_min_inner_size([620.0, 480.0]);
    if let Some(icon) = platform::tray::window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options: eframe::NativeOptions = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "RustVPN",
        options,
        Box::new(|cc| Ok(Box::new(app::VpnApp::new(cc)?))),
    )
}
