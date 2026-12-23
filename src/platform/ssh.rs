//! 跨平台一鍵開啟 SSH 終端機。全部使用非阻塞的 `.spawn()`，不會卡住 UI。
//!
//! SSH 是互動式的主控台程式，必須開在使用者看得到的終端機視窗裡；
//! 密碼或金鑰密語由使用者在該視窗輸入，本程式不經手。

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use std::process::Child;

/// SSH 預設連接埠；目標是這個埠的 port forward 規則會顯示「啟動 SSH」。
pub const SSH_PORT: u16 = 22;

/// 檢查 SSH 帳號是否只含安全字元。
///
/// 帳號會成為 `ssh` 的命令列參數（Windows 上還會經過 `cmd.exe`），
/// 所以不接受空白、引號、`&`、`|` 等字元，也不可以 `-` 開頭（會被當成選項）。
pub fn validate_user(user: &str) -> Result<(), String> {
    let allowed =
        |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '@' | '\\');
    if user.starts_with('-') || !user.chars().all(allowed) {
        return Err("SSH 帳號只能包含英數字與 . _ - @ \\，且不可以 - 開頭".to_owned());
    }
    Ok(())
}

/// 組出 `ssh` 的參數：`-p <port> [user@]host`。
fn ssh_args(host: &str, port: u16, user: &str) -> Vec<String> {
    let destination: String = if user.is_empty() {
        host.to_owned()
    } else {
        format!("{user}@{host}")
    };
    vec!["-p".to_owned(), port.to_string(), destination]
}

/// 檢查主機字串（來自規則的本地監聽位址）是否只含位址會用到的字元。
fn validate_host(host: &str) -> Result<(), String> {
    let allowed = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | ':');
    if host.is_empty() || host.starts_with('-') || !host.chars().all(allowed) {
        return Err(format!("監聽位址「{host}」無法用於 SSH 連線"));
    }
    Ok(())
}

/// 在背景回收子程序，避免 Unix 上留下殭屍程序；不影響終端機本身。
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn detach(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// 開啟終端機並執行 `ssh -p {port} [user@]{host}`。
pub fn launch_ssh(host: &str, port: u16, user: &str) -> Result<(), String> {
    validate_host(host)?;
    validate_user(user)?;
    spawn_terminal(ssh_args(host, port, user))
}

/// Windows：`cmd /c start "標題" cmd /k ssh …`。
/// 外層 `cmd` 不顯示視窗，`start` 會另開一個新的主控台；`/k` 讓 SSH 結束後視窗留著，看得到錯誤訊息。
#[cfg(target_os = "windows")]
fn spawn_terminal(args: Vec<String>) -> Result<(), String> {
    super::std_command("cmd.exe")
        .args(["/c", "start", "RustVPN SSH", "cmd.exe", "/k", "ssh.exe"])
        .args(args)
        .spawn()
        .map(detach)
        .map_err(|err| format!("無法開啟 SSH 視窗：{err}"))
}

/// macOS：以 `ssh://` 網址喚起「終端機」。
#[cfg(target_os = "macos")]
fn spawn_terminal(args: Vec<String>) -> Result<(), String> {
    let (port, destination): (&str, &str) = match args.as_slice() {
        [_, port, destination] => (port.as_str(), destination.as_str()),
        _ => return Err("SSH 參數不完整".to_owned()),
    };
    super::std_command("open")
        .arg(format!("ssh://{destination}:{port}"))
        .spawn()
        .map(detach)
        .map_err(|err| format!("無法開啟終端機：{err}"))
}

/// Linux：依序嘗試常見的終端機程式。
#[cfg(target_os = "linux")]
fn spawn_terminal(args: Vec<String>) -> Result<(), String> {
    let candidates: [(&str, &str); 4] = [
        ("x-terminal-emulator", "-e"),
        ("gnome-terminal", "--"),
        ("konsole", "-e"),
        ("xterm", "-e"),
    ];
    for (program, separator) in candidates {
        let spawned = super::std_command(program)
            .arg(separator)
            .arg("ssh")
            .args(&args)
            .spawn();
        if let Ok(child) = spawned {
            detach(child);
            return Ok(());
        }
    }
    Err(format!(
        "找不到可用的終端機程式，請手動執行：ssh {}",
        args.join(" ")
    ))
}

/// 其他平台：回傳友善的錯誤訊息，確保專案在任何平台都能編譯。
#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn spawn_terminal(args: Vec<String>) -> Result<(), String> {
    Err(format!(
        "此平台不支援自動開啟 SSH，請手動執行：ssh {}",
        args.join(" ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_ssh_arguments() {
        assert_eq!(
            ssh_args("127.0.0.1", 10022, "your.account"),
            vec!["-p", "10022", "your.account@127.0.0.1"]
        );
        assert_eq!(
            ssh_args("127.0.0.1", 10022, ""),
            vec!["-p", "10022", "127.0.0.1"]
        );
    }

    #[test]
    fn rejects_unsafe_user_and_host() {
        assert!(validate_user("your.account").is_ok());
        assert!(validate_user("DOMAIN\\user_1").is_ok());
        assert!(validate_user("").is_ok());
        for bad in [
            "-oProxyCommand=calc",
            "a b",
            "a&calc",
            "a|b",
            "a\"b",
            "a;b",
            "a%b",
        ] {
            assert!(validate_user(bad).is_err(), "{bad}");
        }
        assert!(validate_host("127.0.0.1").is_ok());
        assert!(validate_host("").is_err());
        assert!(validate_host("-oX").is_err());
        assert!(validate_host("a&b").is_err());
    }
}
