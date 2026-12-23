//! 建置腳本。
//!
//! 1. 字型偵測：若 `assets/fonts/NotoSansTC-Regular.ttf`（Static 版本）存在，
//!    就設定 `cfg(embedded_font)`，讓 `src/app.rs` 以 `include_bytes!` 內嵌字型。
//!    檔案不存在時仍可編譯，執行時會退而求其次載入系統中文字型，並在建置時顯示警告。
//!
//! 2. Windows UAC Manifest（預留）：
//!    建立虛擬網卡或接上 WinDivert 等底層攔截機制時，通常需要系統管理員權限。
//!    以 `cargo build --release --features uac-manifest` 建置，就會把
//!    `requireAdministrator` 的 Manifest 嵌入執行檔，啟動時由 Windows 跳出 UAC 提示。
//!    預設不啟用，因為目前的 port_forward / socks5_proxy 以一般使用者權限即可運作。

use std::path::Path;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(embedded_font)");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/fonts");

    let font: &Path = Path::new("assets/fonts/NotoSansTC-Regular.ttf");
    if font.is_file() {
        println!("cargo:rustc-cfg=embedded_font");
    } else {
        println!(
            "cargo:warning=找不到 assets/fonts/NotoSansTC-Regular.ttf（請放 Static 版本，勿用 Variable Font）；\
             本次建置不內嵌字型，執行時改用系統中文字型。"
        );
    }

    embed_uac_manifest();
}

#[cfg(feature = "uac-manifest")]
fn embed_uac_manifest() {
    use embed_manifest::manifest::ExecutionLevel;
    use embed_manifest::{embed_manifest, new_manifest};

    // build.rs 在主機上執行，必須用 CARGO_CFG_* 判斷「目標」平台。
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest(
            new_manifest("RustVPN.App")
                .requested_execution_level(ExecutionLevel::RequireAdministrator),
        )
        .expect("無法嵌入 Windows UAC Manifest");
    }
}

#[cfg(not(feature = "uac-manifest"))]
fn embed_uac_manifest() {}
