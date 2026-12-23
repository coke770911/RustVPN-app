//! 跨平台判斷目前是否具備系統管理員（Windows Administrator / Unix root）權限。

/// Windows：檢查行程權杖是否已提升（UAC elevated）。
#[cfg(windows)]
pub fn is_elevated() -> bool {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // SAFETY：所有指標都指向本函式內有效的區域變數，權杖代碼用完即關閉。
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation: TOKEN_ELEVATION = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned: u32 = 0;
        let size: u32 = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
        let ok: i32 = GetTokenInformation(
            token,
            TokenElevation,
            std::ptr::addr_of_mut!(elevation).cast::<c_void>(),
            size,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// Unix：有效使用者 id 為 0 即 root。
#[cfg(unix)]
pub fn is_elevated() -> bool {
    // SAFETY：geteuid 沒有前置條件，也不會失敗。
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(any(windows, unix)))]
pub fn is_elevated() -> bool {
    false
}
