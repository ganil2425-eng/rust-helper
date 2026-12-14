#![allow(dead_code)] // Helper surface consumed across Phases 5-6

use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree, VARIANT_FALSE,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ILogonTrigger, ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
    TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST, TASK_RUNLEVEL_LUA, TASK_TRIGGER_LOGON,
    TaskScheduler,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Interface, PCWSTR, PWSTR, Result as WinResult, w};

use crate::log;
use crate::platform::win32;

const TASK_NAME: &str = "RustHelper";
const HKCU_RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const HKCU_RUN_VALUE: PCWSTR = w!("RustHelper");

struct ComGuard(bool);

impl ComGuard {
    fn init_sta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn connect_root_folder() -> WinResult<(ComGuard, ITaskFolder)> {
    let com = ComGuard::init_sta();
    let service: ITaskService =
        unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)? };
    unsafe {
        service.Connect(
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
        )?;
    }
    let folder = unsafe { service.GetFolder(&BSTR::from("\\"))? };
    Ok((com, folder))
}

fn current_user_sid_string() -> Option<String> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) }.ok()?;
    struct TokenGuard(HANDLE);
    impl Drop for TokenGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _guard = TokenGuard(token);

    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return None;
    }

    let mut buf = vec![0u8; needed as usize];
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .ok()?;

    let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_pwstr = PWSTR::null();
    unsafe { ConvertSidToStringSidW(PSID(user.User.Sid.0), &raw mut sid_pwstr) }.ok()?;
    if sid_pwstr.is_null() {
        return None;
    }

    let sid = unsafe { sid_pwstr.to_string() }.ok();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sid_pwstr.0.cast())));
    }
    sid
}

fn current_user_identifier() -> Option<String> {
    if let Some(sid) = current_user_sid_string() {
        return Some(sid);
    }
    let user = std::env::var("USERNAME").ok()?;
    match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => Some(format!(r"{domain}\{user}")),
        _ => Some(user),
    }
}

fn is_task_scheduled() -> bool {
    let Ok((_com, folder)) = connect_root_folder() else {
        return false;
    };
    unsafe { folder.GetTask(&BSTR::from(TASK_NAME)).is_ok() }
}

fn is_registry_run_set() -> bool {
    let mut size = 0u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            HKCU_RUN_SUBKEY,
            HKCU_RUN_VALUE,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&raw mut size),
        )
    };
    rc == ERROR_SUCCESS && size > 2
}

pub fn is_scheduled() -> bool {
    is_task_scheduled() || is_registry_run_set()
}

pub fn set_scheduled(enable: bool) -> bool {
    if enable {
        let task_ok = match register_logon_task() {
            Ok(()) => true,
            Err(err) => {
                log::write_line(&format!(
                    "Task Scheduler startup failed ({err}); using HKCU Run fallback"
                ));
                false
            }
        };
        if task_ok {
            let _ = remove_registry_run();
            return true;
        }
        return set_registry_run();
    }

    let task_removed = match remove_logon_task() {
        Ok(()) => true,
        Err(err) => {
            if is_task_scheduled() {
                log::write_line(&format!("Startup task removal failed: {err}"));
                false
            } else {
                true
            }
        }
    };
    let reg_removed = remove_registry_run();
    task_removed && reg_removed && !is_scheduled()
}

fn set_registry_run() -> bool {
    let Ok(exe_path) = std::env::current_exe() else {
        return false;
    };
    let cmd = format!("\"{}\" --minimized", exe_path.to_string_lossy());
    let wide = win32::to_wide_null(&cmd);
    let rc = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            HKCU_RUN_SUBKEY,
            HKCU_RUN_VALUE,
            REG_SZ.0,
            Some(wide.as_ptr().cast()),
            (wide.len() * std::mem::size_of::<u16>()) as u32,
        )
    };
    if rc == ERROR_SUCCESS {
        log::write_line("HKCU Run startup entry registered");
        true
    } else {
        log::write_line(&format!("HKCU Run startup registration failed: {:?}", rc));
        false
    }
}

fn remove_registry_run() -> bool {
    let mut hkey = HKEY::default();
    let open_rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            HKCU_RUN_SUBKEY,
            None,
            KEY_WRITE,
            &raw mut hkey,
        )
    };
    if open_rc != ERROR_SUCCESS {
        return true;
    }
    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
    let _guard = KeyGuard(hkey);
    let del_rc = unsafe { RegDeleteValueW(hkey, HKCU_RUN_VALUE) };
    del_rc == ERROR_SUCCESS || !is_registry_run_set()
}

fn register_logon_task() -> WinResult<()> {
    let com = ComGuard::init_sta();
    let service: ITaskService =
        unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)? };
    unsafe {
        service.Connect(
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
        )?;
    }
    let folder = unsafe { service.GetFolder(&BSTR::from("\\"))? };
    let definition = unsafe { service.NewTask(0)? };

    unsafe {
        let reg_info = definition.RegistrationInfo()?;
        reg_info.SetDescription(&BSTR::from("Rust Helper FX506HF Control"))?;

        let user_id = current_user_identifier();
        let principal = definition.Principal()?;
        principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        if let Some(ref uid) = user_id {
            principal.SetUserId(&BSTR::from(uid.as_str()))?;
        }
        principal.SetRunLevel(if win32::is_elevated() {
            TASK_RUNLEVEL_HIGHEST
        } else {
            TASK_RUNLEVEL_LUA
        })?;

        let settings = definition.Settings()?;
        settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE)?;
        settings.SetStopIfGoingOnBatteries(VARIANT_FALSE)?;
        settings.SetExecutionTimeLimit(&BSTR::from("PT0S"))?;

        let triggers = definition.Triggers()?;
        let trigger = triggers.Create(TASK_TRIGGER_LOGON)?;
        if let Ok(logon) = trigger.cast::<ILogonTrigger>() {
            if let Some(ref uid) = user_id {
                let _ = logon.SetUserId(&BSTR::from(uid.as_str()));
            }
            let _ = logon.SetDelay(&BSTR::from("PT3S"));
        }

        let actions = definition.Actions()?;
        let action = actions.Create(TASK_ACTION_EXEC)?;
        let exec: IExecAction = action.cast()?;
        let exe_path = std::env::current_exe()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        exec.SetPath(&BSTR::from(exe_path))?;
        exec.SetArguments(&BSTR::from("--minimized"))?;

        folder.RegisterTaskDefinition(
            &BSTR::from(TASK_NAME),
            &definition,
            TASK_CREATE_OR_UPDATE.0,
            &VARIANT::default(),
            &VARIANT::default(),
            TASK_LOGON_INTERACTIVE_TOKEN,
            &VARIANT::default(),
        )?;
    }
    drop(com);
    log::write_line("Startup task registered");
    Ok(())
}

fn remove_logon_task() -> WinResult<()> {
    let (_com, folder) = connect_root_folder()?;
    unsafe { folder.DeleteTask(&BSTR::from(TASK_NAME), 0)? };
    log::write_line("Startup task removed");
    Ok(())
}
