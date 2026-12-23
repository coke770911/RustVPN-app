//! 一鍵開啟 WinRM（PowerShell 遠端）工作階段。
//!
//! 開一個新的 PowerShell 視窗執行 `Enter-PSSession`，連到規則的本地監聽位址；
//! 密碼由 PowerShell 自己的認證對話框詢問，本程式不經手。

/// WinRM 的 HTTP 連接埠。
pub const WINRM_HTTP_PORT: u16 = 5985;
/// WinRM 的 HTTPS 連接埠。
pub const WINRM_HTTPS_PORT: u16 = 5986;

/// 目標埠是否為 WinRM；回傳 `Some(是否使用 TLS)`。
pub fn tls_for(target_port: u16) -> Option<bool> {
    match target_port {
        WINRM_HTTP_PORT => Some(false),
        WINRM_HTTPS_PORT => Some(true),
        _ => None,
    }
}

/// 組出要在 PowerShell 執行的指令。
///
/// - 連線對象是本機的轉發位址，所以 HTTPS 時憑證上的名稱一定對不上，
///   只略過「名稱比對」（`-SkipCNCheck`），憑證鏈仍照常驗證。
/// - 帳號已由 `ssh::validate_user` 限制字元（不含引號與空白），可以安全地放進單引號字串。
fn session_command(host: &str, port: u16, user: &str, use_tls: bool) -> String {
    let credential: String = if user.is_empty() {
        "(Get-Credential)".to_owned()
    } else {
        format!("(Get-Credential -UserName '{user}' -Message 'WinRM')")
    };
    let tls: &str = if use_tls {
        " -UseSSL -SessionOption (New-PSSessionOption -SkipCNCheck)"
    } else {
        ""
    };
    format!("Enter-PSSession -ComputerName {host} -Port {port} -Credential {credential}{tls}")
}

/// 檢查主機字串（來自規則的本地監聽位址）是否只含位址會用到的字元。
fn validate_host(host: &str) -> Result<(), String> {
    let allowed = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-');
    if host.is_empty() || host.starts_with('-') || !host.chars().all(allowed) {
        return Err(format!("監聽位址「{host}」無法用於 WinRM 連線"));
    }
    Ok(())
}

/// 開啟 PowerShell 視窗並進入遠端工作階段。
pub fn launch_winrm(host: &str, port: u16, user: &str, use_tls: bool) -> Result<(), String> {
    validate_host(host)?;
    super::ssh::validate_user(user)?;
    spawn_powershell(&session_command(host, port, user, use_tls))
}

/// Windows：直接啟動 `powershell.exe` 並給它一個新的主控台視窗（`CREATE_NEW_CONSOLE`）。
/// 不經過 `cmd.exe`，指令字串不會被再解析一次；`-NoExit` 讓連線失敗時看得到錯誤訊息。
#[cfg(target_os = "windows")]
fn spawn_powershell(command: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    std::process::Command::new("powershell.exe")
        .args(["-NoLogo", "-NoExit", "-Command", command])
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(|mut child| {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        })
        .map_err(|err| format!("無法開啟 PowerShell：{err}"))
}

/// 其他平台：WinRM 用戶端不是內建的，只提供可以手動執行的指令。
#[cfg(not(target_os = "windows"))]
fn spawn_powershell(command: &str) -> Result<(), String> {
    Err(format!(
        "此平台不支援自動開啟 WinRM，請在已安裝 PowerShell 與 WSMan 的環境手動執行：{command}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_session_command() {
        assert_eq!(
            session_command("127.0.0.1", 15985, "", false),
            "Enter-PSSession -ComputerName 127.0.0.1 -Port 15985 -Credential (Get-Credential)"
        );
        assert_eq!(
            session_command("127.0.0.1", 15986, "your.account", true),
            "Enter-PSSession -ComputerName 127.0.0.1 -Port 15986 \
             -Credential (Get-Credential -UserName 'your.account' -Message 'WinRM') \
             -UseSSL -SessionOption (New-PSSessionOption -SkipCNCheck)"
        );
    }

    #[test]
    fn recognises_winrm_ports_and_rejects_bad_input() {
        assert_eq!(tls_for(5985), Some(false));
        assert_eq!(tls_for(5986), Some(true));
        assert_eq!(tls_for(22), None);
        assert!(launch_winrm("a;b", 15985, "", false).is_err());
        assert!(launch_winrm("127.0.0.1", 15985, "a'; calc; '", false).is_err());
    }
}
