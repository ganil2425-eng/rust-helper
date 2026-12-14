#![allow(dead_code)] // Helper surface consumed across Phases 2-7

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, HLOCAL, LocalFree,
    WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::{
    GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesW};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows::Win32::System::Memory::{
    SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcess, OpenEventW,
    OpenProcessToken, SetEvent,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

pub struct OwnedHandle(pub HANDLE);

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub fn is_valid(&self) -> bool {
        !self.0.is_invalid() && !self.0.0.is_null()
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if self.is_valid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct LocalMemGuard(HLOCAL);

impl Drop for LocalMemGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(self.0));
            }
        }
    }
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn enable_trusted_dll_search() {
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}

pub fn is_reparse_point(path: &Path) -> bool {
    let wide = to_wide_null(&path.to_string_lossy());
    let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    if attrs == u32::MAX {
        return false;
    }
    (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
}

pub fn is_admin_owned_dir(dir: &Path) -> bool {
    if !dir.is_dir() || is_reparse_point(dir) {
        return false;
    }
    let wide = to_wide_null(&dir.to_string_lossy());
    let mut owner_sid = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();

    let status: WIN32_ERROR = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner_sid),
            None,
            None,
            None,
            &mut sd,
        )
    };
    let _guard = LocalMemGuard(HLOCAL(sd.0));
    if status != ERROR_SUCCESS || owner_sid.0.is_null() {
        return false;
    }

    unsafe {
        IsWellKnownSid(owner_sid, WinBuiltinAdministratorsSid).as_bool()
            || IsWellKnownSid(owner_sid, WinLocalSystemSid).as_bool()
    }
}

pub fn is_elevated() -> bool {
    let mut raw_token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) }.is_err() {
        return false;
    }
    let token = OwnedHandle(raw_token);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    ok.is_ok() && elevation.TokenIsElevated != 0
}

pub fn is_running_as_system() -> bool {
    let mut raw_token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) }.is_err() {
        return false;
    }
    let token = OwnedHandle(raw_token);
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return false;
    }
    let mut buf = vec![0u8; needed as usize];
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .is_err()
    {
        return false;
    }

    let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    unsafe { IsWellKnownSid(user.User.Sid, WinLocalSystemSid).as_bool() }
}

pub struct SingleInstanceGuard {
    _mutex: OwnedHandle,
    pub show_event: OwnedHandle,
}

pub enum InstanceState {
    Primary(SingleInstanceGuard),
    AlreadyRunning,
}

pub fn try_acquire_single_instance() -> InstanceState {
    let mutex = unsafe { CreateMutexW(None, false, w!("Global\\RustHelperMutex")) };
    let Ok(mutex_handle) = mutex else {
        return InstanceState::AlreadyRunning;
    };
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let guard = OwnedHandle(mutex_handle);

    if already_exists {
        if let Ok(evt) =
            unsafe { OpenEventW(EVENT_MODIFY_STATE, false, w!("Global\\RustHelper-Show")) }
        {
            let evt_guard = OwnedHandle(evt);
            unsafe {
                let _ = SetEvent(evt_guard.0);
            }
        }
        return InstanceState::AlreadyRunning;
    }

    let show_evt = unsafe { CreateEventW(None, false, false, w!("Global\\RustHelper-Show")) }
        .unwrap_or_default();

    InstanceState::Primary(SingleInstanceGuard {
        _mutex: guard,
        show_event: OwnedHandle(show_evt),
    })
}

pub fn shell_open_url(url: &str) {
    let wide = to_wide_null(url);
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

pub fn run_elevated_self(arg: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_w = to_wide_null(&exe.to_string_lossy());
    let arg_w = to_wide_null(arg);
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(arg_w.as_ptr()),
            None,
            SW_SHOWNORMAL,
        )
    };
    (res.0 as isize) > 32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_null_terminates_cleanly() {
        let wide = to_wide_null("FX506HF");
        assert_eq!(wide.last().copied(), Some(0));
        assert_eq!(wide.len(), 8);
    }

    #[test]
    fn admin_check_rejects_missing_dir() {
        assert!(!is_admin_owned_dir(Path::new(
            r"C:\__nonexistent_rust_helper_dir__"
        )));
    }
}
