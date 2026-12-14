#![allow(dead_code)] // Consumed in Phase 6

use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
    SC_HANDLE, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_CONTROL_STOP,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_PROCESS,
    SERVICE_STOP, StartServiceW,
};
use windows::core::PCWSTR;

use crate::log;
use crate::platform::win32;

pub const ASUS_SERVICES: &[&str] = &[
    "ASUSOptimization",
    "ASUSSystemAnalysis",
    "ASUSSwitch",
    "ASUSSoftwareManager",
    "ArmouryCrateControlInterface",
    "ArmouryCrateService",
];

struct ScHandle(SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

pub fn asus_services_running() -> usize {
    let Ok(scm) = (unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }) else {
        return 0;
    };
    let scm = ScHandle(scm);

    ASUS_SERVICES
        .iter()
        .filter(|name| is_service_running(scm.0, name))
        .count()
}

pub fn is_asus_optimization_running() -> bool {
    let Ok(scm) = (unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }) else {
        return false;
    };
    let scm = ScHandle(scm);
    is_service_running(scm.0, "ASUSOptimization")
}

pub fn set_asus_services_enabled(enable: bool) -> usize {
    let Ok(scm) = (unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }) else {
        log::write_line("SCM connect failed");
        return 0;
    };
    let scm = ScHandle(scm);
    let mut changed = 0;

    for &name in ASUS_SERVICES {
        let wide = win32::to_wide_null(name);
        let access = SERVICE_QUERY_STATUS | if enable { SERVICE_START } else { SERVICE_STOP };
        let Ok(svc) = (unsafe { OpenServiceW(scm.0, PCWSTR(wide.as_ptr()), access) }) else {
            continue;
        };
        let svc = ScHandle(svc);

        if enable {
            if unsafe { StartServiceW(svc.0, None) }.is_ok() {
                changed += 1;
                log::write_line(&format!("Started service {name}"));
            }
        } else {
            let mut status = SERVICE_STATUS::default();
            if unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) }.is_ok() {
                changed += 1;
                log::write_line(&format!("Stopped service {name}"));
            }
        }
    }
    changed
}

fn is_service_running(scm: SC_HANDLE, name: &str) -> bool {
    let wide = win32::to_wide_null(name);
    let Ok(svc) = (unsafe { OpenServiceW(scm, PCWSTR(wide.as_ptr()), SERVICE_QUERY_STATUS) })
    else {
        return false;
    };
    let svc = ScHandle(svc);

    let mut ssp = SERVICE_STATUS_PROCESS::default();
    let mut bytes_needed = 0u32;
    let ok = unsafe {
        QueryServiceStatusEx(
            svc.0,
            SC_STATUS_PROCESS_INFO,
            Some(std::slice::from_raw_parts_mut(
                (&raw mut ssp).cast::<u8>(),
                std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
            )),
            &mut bytes_needed,
        )
    };
    ok.is_ok() && ssp.dwCurrentState == SERVICE_RUNNING
}
