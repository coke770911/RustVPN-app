//! 單一執行個體：程式已經在執行時，再啟動一次只會把原本的視窗叫回前景，不會多開一份。
//!
//! 多開會讓兩份程式搶同一組本地監聽埠（第二份全部顯示「埠已被佔用」），
//! 也會讓使用者誤以為點捷徑是「打開縮在系統匣的視窗」。
//!
//! 目前只在 Windows 實作（具名 Mutex）。macOS 的 `.app` 由系統保證只開一份；
//! Linux 尚未處理，`acquire` 一律回傳 `true`。

/// 嘗試成為唯一的執行個體。
///
/// 回傳 `true` 表示可以繼續啟動；回傳 `false` 表示已經有一份在執行，
/// 這時已經把那一份的視窗（標題為 `window_title`）叫回前景，呼叫端應該直接結束。
#[cfg(not(windows))]
pub fn acquire(_window_title: &str) -> bool {
    true
}

#[cfg(windows)]
pub use windows_impl::acquire;

#[cfg(windows)]
mod windows_impl {
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, HWND,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };

    /// Mutex 名稱。`Local\` 表示只在同一個登入工作階段內互斥，
    /// 不同使用者同時登入同一台電腦時各自可以開一份。
    const MUTEX_NAME: &str = "Local\\RustVPN-app-single-instance";
    /// 找不到原本的視窗時重試的次數與間隔（原本那一份可能還在啟動中，視窗尚未建立）。
    const FIND_ATTEMPTS: u32 = 10;
    const FIND_INTERVAL: Duration = Duration::from_millis(200);

    fn to_wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn acquire(window_title: &str) -> bool {
        let name: Vec<u16> = to_wide(MUTEX_NAME);
        // SAFETY：name 是以 0 結尾的 UTF-16 字串，在呼叫期間有效；安全屬性傳空指標表示使用預設值。
        let (handle, error): (HANDLE, u32) = unsafe {
            let handle: HANDLE = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            (handle, GetLastError())
        };

        // 已存在：有另一份在執行。拒絕存取：另一份以系統管理員身分執行，一樣視為已在執行。
        let already_running: bool = if handle.is_null() {
            error == ERROR_ACCESS_DENIED
        } else {
            error == ERROR_ALREADY_EXISTS
        };
        if !already_running {
            // 取得成功（或發生其他錯誤時寧可照常啟動）。
            // 代碼刻意不關閉：要保留到程式結束，由系統在行程結束時回收。
            return true;
        }

        restore_existing_window(window_title);
        false
    }

    /// 找出原本那一份的主視窗並叫回前景。視窗縮在系統匣（已隱藏）時一樣找得到。
    fn restore_existing_window(window_title: &str) {
        let title: Vec<u16> = to_wide(window_title);
        for _ in 0..FIND_ATTEMPTS {
            // SAFETY：title 是以 0 結尾的 UTF-16 字串；類別名稱傳空指標表示不限類別。
            let hwnd: HWND = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
            if !hwnd.is_null() {
                // SAFETY：hwnd 剛由 FindWindowW 取得；視窗若在這之間關閉，這兩個函式只會回傳失敗。
                unsafe {
                    ShowWindow(hwnd, SW_RESTORE);
                    SetForegroundWindow(hwnd);
                }
                return;
            }
            std::thread::sleep(FIND_INTERVAL);
        }
    }
}
