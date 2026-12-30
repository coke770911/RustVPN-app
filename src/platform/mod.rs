//! 平台相依的功能：外部程式啟動、權限檢查、單一執行個體、系統匣。

pub mod privilege;
pub mod single_instance;
pub mod tray;

/// Windows `CREATE_NO_WINDOW`：搭配 `#![windows_subsystem = "windows"]` 時，
/// 呼叫主控台程式不加這個旗標會閃出黑色 CMD 視窗。
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 建立不會跳出主控台視窗的 `std::process::Command`。
/// 目前沒有呼叫端（快捷啟動外部程式的功能已移除），保留給之後需要同步啟動外部程式的地方使用。
#[allow(dead_code)]
pub fn std_command(program: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command: std::process::Command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// 建立不會跳出主控台視窗的 `tokio::process::Command`。
pub fn tokio_command(program: &str) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut command: tokio::process::Command = tokio::process::Command::new(program);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}
