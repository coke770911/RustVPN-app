//! 以系統預設瀏覽器開啟經 port forward 轉發的網頁。

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use std::process::Child;

/// HTTP 預設連接埠。
pub const HTTP_PORT: u16 = 80;
/// HTTPS 預設連接埠。
pub const HTTPS_PORT: u16 = 443;

/// FTP 的網址協定；交給系統的 `ftp://` 處理程式（Windows 為檔案總管）。
pub const FTP_SCHEME: &str = "ftp";

/// 依目標埠決定網址的協定；不是網頁埠時回傳 `None`。
pub fn scheme_for(target_port: u16) -> Option<&'static str> {
    match target_port {
        HTTP_PORT => Some("http"),
        HTTPS_PORT => Some("https"),
        _ => None,
    }
}

/// 組出本地轉發位址的網址。主機只接受位址會用到的字元，避免把奇怪的字串交給系統開啟。
fn local_url(scheme: &str, host: &str, port: u16) -> Result<String, String> {
    let allowed = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-');
    if host.is_empty() || host.starts_with('-') || !host.chars().all(allowed) {
        return Err(format!("監聽位址「{host}」無法用於開啟網頁"));
    }
    Ok(format!("{scheme}://{host}:{port}/"))
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn detach(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// 用預設瀏覽器開啟 `scheme://host:port/`，回傳開啟的網址。
pub fn open_local(scheme: &str, host: &str, port: u16) -> Result<String, String> {
    let url: String = local_url(scheme, host, port)?;
    open_url(&url)?;
    Ok(url)
}

/// Windows：交給 `url.dll` 的協定處理常式，不經過 `cmd.exe` 的字串解析。
#[cfg(target_os = "windows")]
fn open_url(url: &str) -> Result<(), String> {
    super::std_command("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
        .map(detach)
        .map_err(|err| format!("無法開啟瀏覽器：{err}"))
}

#[cfg(target_os = "macos")]
fn open_url(url: &str) -> Result<(), String> {
    super::std_command("open")
        .arg(url)
        .spawn()
        .map(detach)
        .map_err(|err| format!("無法開啟瀏覽器：{err}"))
}

#[cfg(target_os = "linux")]
fn open_url(url: &str) -> Result<(), String> {
    super::std_command("xdg-open")
        .arg(url)
        .spawn()
        .map(detach)
        .map_err(|err| format!("無法開啟瀏覽器（請安裝 xdg-utils）：{err}"))
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn open_url(url: &str) -> Result<(), String> {
    Err(format!("此平台不支援自動開啟瀏覽器，請手動開啟 {url}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_local_url_and_rejects_odd_hosts() {
        assert_eq!(
            local_url("https", "127.0.0.1", 18443),
            Ok("https://127.0.0.1:18443/".to_owned())
        );
        assert!(local_url("http", "a b", 80).is_err());
        assert!(local_url("http", "a&calc", 80).is_err());
        assert!(local_url("http", "", 80).is_err());
    }

    #[test]
    fn scheme_follows_target_port() {
        assert_eq!(scheme_for(80), Some("http"));
        assert_eq!(scheme_for(443), Some("https"));
        assert_eq!(scheme_for(3389), None);
    }
}
