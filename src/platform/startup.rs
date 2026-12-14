#![allow(dead_code)] // Consumed in Phase 6

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
    TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST, TASK_RUNLEVEL_LUA, TASK_TRIGGER_LOGON,
    TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Interface, Result as WinResult};

use crate::log;
use crate::platform::win32;

const TASK_NAME: &str = "RustHelper";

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

pub fn is_scheduled() -> bool {
    let Ok((_com, folder)) = connect_root_folder() else {
        return false;
    };
    unsafe { folder.GetTask(&BSTR::from(TASK_NAME)).is_ok() }
}

pub fn set_scheduled(enable: bool) -> bool {
    let result = if enable {
        register_logon_task()
    } else {
        remove_logon_task()
    };
    if let Err(err) = &result {
        log::write_line(&format!("Startup task update failed: {err}"));
    }
    result.is_ok()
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

        let principal = definition.Principal()?;
        principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        principal.SetRunLevel(if win32::is_elevated() {
            TASK_RUNLEVEL_HIGHEST
        } else {
            TASK_RUNLEVEL_LUA
        })?;

        let settings = definition.Settings()?;
        settings.SetDisallowStartIfOnBatteries(windows::Win32::Foundation::VARIANT_FALSE)?;
        settings.SetStopIfGoingOnBatteries(windows::Win32::Foundation::VARIANT_FALSE)?;
        settings.SetExecutionTimeLimit(&BSTR::from("PT0S"))?;

        let triggers = definition.Triggers()?;
        let _trigger = triggers.Create(TASK_TRIGGER_LOGON)?;

        let actions = definition.Actions()?;
        let action = actions.Create(TASK_ACTION_EXEC)?;
        let exec: IExecAction = action.cast()?;
        let exe_path = std::env::current_exe()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        exec.SetPath(&BSTR::from(exe_path))?;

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
