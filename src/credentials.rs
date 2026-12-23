//! 以系統憑證庫儲存 AD 密碼（`keyring` crate）。
//!
//! - Windows：Credential Manager
//! - macOS：Keychain
//! - Linux：Secret Service（GNOME Keyring / KWallet）
//!
//! 密碼絕不寫入 `config.json`。

use keyring::Entry;

const SERVICE: &str = "RustVPN";

fn entry(server_host: &str, username: &str) -> Result<Entry, String> {
    let account: String = format!("{username}@{server_host}");
    Entry::new(SERVICE, &account).map_err(|err| format!("無法存取系統憑證庫：{err}"))
}

/// 讀取已儲存的密碼；沒有儲存過時回傳 `Ok(None)`。
pub fn load_password(server_host: &str, username: &str) -> Result<Option<String>, String> {
    match entry(server_host, username)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(format!("讀取已儲存的密碼失敗：{err}")),
    }
}

pub fn save_password(server_host: &str, username: &str, password: &str) -> Result<(), String> {
    entry(server_host, username)?
        .set_password(password)
        .map_err(|err| format!("儲存密碼失敗：{err}"))
}

/// 刪除已儲存的密碼；原本就沒有時視為成功。
pub fn delete_password(server_host: &str, username: &str) -> Result<(), String> {
    match entry(server_host, username)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(format!("刪除已儲存的密碼失敗：{err}")),
    }
}
