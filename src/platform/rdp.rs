//! 跨平台一鍵啟動 RDP 用戶端。全部使用非阻塞的 `.spawn()`，不會卡住 UI。

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use std::process::Child;

/// 在背景回收子程序，避免 Unix 上留下殭屍程序；不影響 RDP 用戶端本身。
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn detach(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Windows：`mstsc.exe /v:{host}:{port}`（加上 `CREATE_NO_WINDOW`）。
#[cfg(target_os = "windows")]
pub fn launch_rdp(host: &str, port: u16) -> Result<(), String> {
    super::std_command("mstsc.exe")
        .arg(format!("/v:{host}:{port}"))
        .spawn()
        .map(detach)
        .map_err(|err| format!("無法啟動 mstsc.exe：{err}"))
}

/// macOS：以 `rdp://` 網址喚起 Windows App（原 Microsoft Remote Desktop）。
#[cfg(target_os = "macos")]
pub fn launch_rdp(host: &str, port: u16) -> Result<(), String> {
    super::std_command("open")
        .arg(format!("rdp://full%20address=s:{host}:{port}"))
        .spawn()
        .map(detach)
        .map_err(|err| format!("無法開啟 RDP 用戶端（請安裝 Windows App）：{err}"))
}

/// Linux：依序嘗試 xfreerdp → remmina → xdg-open。
#[cfg(target_os = "linux")]
pub fn launch_rdp(host: &str, port: u16) -> Result<(), String> {
    let candidates: [(&str, Vec<String>); 3] = [
        ("xfreerdp", vec![format!("/v:{host}:{port}")]),
        (
            "remmina",
            vec!["-c".to_owned(), format!("rdp://{host}:{port}")],
        ),
        ("xdg-open", vec![format!("rdp://{host}:{port}")]),
    ];
    for (program, args) in candidates {
        if let Ok(child) = super::std_command(program).args(args).spawn() {
            detach(child);
            return Ok(());
        }
    }
    Err("找不到可用的 RDP 用戶端，請安裝 xfreerdp（FreeRDP）或 remmina".to_owned())
}

/// 其他平台：回傳友善的錯誤訊息，確保專案在任何平台都能編譯。
#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub fn launch_rdp(host: &str, port: u16) -> Result<(), String> {
    Err(format!(
        "此平台不支援自動啟動 RDP，請手動以 RDP 用戶端連線 {host}:{port}"
    ))
}
