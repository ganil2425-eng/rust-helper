#![allow(dead_code)] // Full surface consumed in Phases 5-7

use std::thread;
use std::time::Duration;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DEVNODE_STATUS_FLAGS, CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT,
    CM_Get_DevNode_PropertyW, CM_Get_DevNode_Status, CM_Get_Device_ID_List_SizeW,
    CM_Get_Device_ID_ListW, CM_LOCATE_DEVNODE_FLAGS, CM_Locate_DevNodeW, CM_PROB, CR_SUCCESS,
    DN_HAS_PROBLEM,
};
use windows::Win32::Devices::Properties::{DEVPKEY_Device_PowerData, DEVPROPTYPE};
use windows::Win32::System::Power::{CM_POWER_DATA, PowerDeviceD0};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
};
use windows::core::{PCWSTR, PWSTR};

use crate::acpi::AcpiBackend;
use crate::acpi::constants::GPU_ECO_ROG;
use crate::config::AppConfig;
use crate::features::battery;
use crate::features::nvidia::{NvmlBackend, NvmlSnapshot};
use crate::log;
use crate::platform::win32::{self, OwnedHandle};

const GUID_DEVCLASS_DISPLAY: &str = "{4D36E968-E325-11CE-BFC1-08002BE10318}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuMode {
    Eco = 0,
    Standard = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DgpuPowerState {
    ActiveD0,
    D3Cold,
    NotPresent,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct GpuTelemetry {
    pub temp_c: Option<i32>,
    pub power_w: Option<f32>,
    pub gpu_util_pct: Option<u32>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,
    pub asleep: bool,
}

pub fn auto_gpu_target(ac_online: bool) -> GpuMode {
    if ac_online {
        GpuMode::Standard
    } else {
        GpuMode::Eco
    }
}

pub fn read_gpu_mode(acpi: &dyn AcpiBackend) -> GpuMode {
    if acpi.device_get(GPU_ECO_ROG) == 1 {
        GpuMode::Eco
    } else {
        GpuMode::Standard
    }
}

pub fn find_nvidia_devnode() -> Option<u32> {
    let filter = win32::to_wide_null(GUID_DEVCLASS_DISPLAY);
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    let mut len = 0u32;
    if unsafe { CM_Get_Device_ID_List_SizeW(&raw mut len, PCWSTR(filter.as_ptr()), flags) }
        != CR_SUCCESS
        || len <= 1
    {
        return None;
    }

    let mut buf = vec![0u16; len as usize];
    if unsafe { CM_Get_Device_ID_ListW(PCWSTR(filter.as_ptr()), &mut buf, flags) } != CR_SUCCESS {
        return None;
    }

    for part in buf.split(|&c| c == 0).filter(|s| !s.is_empty()) {
        let id = String::from_utf16_lossy(part);
        if id.to_ascii_uppercase().starts_with(r"PCI\VEN_10DE") {
            let wide_id = win32::to_wide_null(&id);
            let mut dev_inst = 0u32;
            if unsafe {
                CM_Locate_DevNodeW(
                    &raw mut dev_inst,
                    PCWSTR(wide_id.as_ptr()),
                    CM_LOCATE_DEVNODE_FLAGS(0),
                )
            } == CR_SUCCESS
            {
                return Some(dev_inst);
            }
        }
    }
    None
}

pub fn read_dgpu_power_state() -> DgpuPowerState {
    let Some(dev_inst) = find_nvidia_devnode() else {
        return DgpuPowerState::NotPresent;
    };

    let mut prop_type = DEVPROPTYPE::default();
    let mut power_data = CM_POWER_DATA::default();
    let mut size = std::mem::size_of::<CM_POWER_DATA>() as u32;

    let pkey = DEVPKEY_Device_PowerData;
    let cr = unsafe {
        CM_Get_DevNode_PropertyW(
            dev_inst,
            &raw const pkey,
            &raw mut prop_type,
            Some((&raw mut power_data).cast()),
            &raw mut size,
            0,
        )
    };
    if cr != CR_SUCCESS {
        return DgpuPowerState::ActiveD0;
    }

    if power_data.PD_MostRecentPowerState == PowerDeviceD0 {
        DgpuPowerState::ActiveD0
    } else {
        DgpuPowerState::D3Cold
    }
}

pub fn read_gpu_error() -> Option<String> {
    let dev_inst = find_nvidia_devnode()?;
    let mut status = CM_DEVNODE_STATUS_FLAGS::default();
    let mut problem = CM_PROB::default();
    if unsafe { CM_Get_DevNode_Status(&raw mut status, &raw mut problem, dev_inst, 0) }
        != CR_SUCCESS
    {
        return None;
    }
    if (status.0 & DN_HAS_PROBLEM.0) == 0 {
        return None;
    }
    Some(format!("NVIDIA GPU Error {}", problem.0))
}

pub fn read_gpu_telemetry(
    mode: GpuMode,
    power_state: DgpuPowerState,
    nvml: &dyn NvmlBackend,
    ec_gpu_temp: i32,
) -> GpuTelemetry {
    let fallback_temp = (ec_gpu_temp > 0 && ec_gpu_temp < 125).then_some(ec_gpu_temp);

    if mode == GpuMode::Eco || power_state != DgpuPowerState::ActiveD0 {
        return GpuTelemetry {
            temp_c: fallback_temp,
            asleep: true,
            ..Default::default()
        };
    }

    match nvml.snapshot() {
        Some(NvmlSnapshot {
            temp_c,
            power_w,
            gpu_util_pct,
            vram_used_mb,
            vram_total_mb,
        }) => GpuTelemetry {
            temp_c: temp_c.or(fallback_temp),
            power_w,
            gpu_util_pct,
            vram_used_mb,
            vram_total_mb,
            asleep: false,
        },
        None => GpuTelemetry {
            temp_c: fallback_temp,
            asleep: true,
            ..Default::default()
        },
    }
}

pub fn set_gpu_mode(acpi: &dyn AcpiBackend, nvml: &dyn NvmlBackend, mode: GpuMode) -> bool {
    let current = read_gpu_mode(acpi);
    if current == mode {
        return true;
    }

    match mode {
        GpuMode::Eco => {
            let kill_apps = AppConfig::global()
                .lock()
                .map(|c| c.get_bool("kill_gpu_apps"))
                .unwrap_or(false);
            if kill_apps {
                stop_gpu_apps(nvml);
            }
            // Release NVML handles first so no open driver handle blocks Eco sleep.
            nvml.shutdown();
            if acpi.device_set(GPU_ECO_ROG, 1, Some("GPUEco")) != 1 {
                return false;
            }
            if let Ok(mut cfg) = AppConfig::global().lock() {
                cfg.set_i64("gpu_mode", 0);
                let _ = cfg.flush();
            }
            true
        }
        GpuMode::Standard => {
            if acpi.device_set(GPU_ECO_ROG, 0, Some("GPUEco")) != 1 {
                return false;
            }
            thread::sleep(Duration::from_millis(500));
            if let Ok(mut cfg) = AppConfig::global().lock() {
                cfg.set_i64("gpu_mode", 1);
                let _ = cfg.flush();
            }
            true
        }
    }
}

pub fn auto_gpu_mode(acpi: &dyn AcpiBackend, nvml: &dyn NvmlBackend) -> bool {
    let auto_enabled = AppConfig::global()
        .lock()
        .map(|c| c.get_bool("gpu_auto"))
        .unwrap_or(false);
    if !auto_enabled {
        return false;
    }
    let target = auto_gpu_target(battery::is_ac_online());
    set_gpu_mode(acpi, nvml, target)
}

pub fn stop_gpu_apps(nvml: &dyn NvmlBackend) -> usize {
    if read_dgpu_power_state() != DgpuPowerState::ActiveD0 {
        return 0;
    }
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut terminated = 0usize;

    for pid in nvml.running_gpu_pids() {
        if pid <= 4 || pid == self_pid || is_protected_system_process(pid) {
            continue;
        }
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }) else {
            continue;
        };
        let owned = OwnedHandle(handle);
        if unsafe { TerminateProcess(owned.0, 1) }.is_ok() {
            terminated += 1;
            log::write_line(&format!("Stopped GPU process PID {pid}"));
        }
    }
    terminated
}

fn is_protected_system_process(pid: u32) -> bool {
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return true;
    };
    let owned = OwnedHandle(handle);
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            owned.0,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
    };
    if ok.is_err() || len == 0 {
        return true;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let exe = full.rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        exe.as_str(),
        "system"
            | "smss.exe"
            | "csrss.exe"
            | "wininit.exe"
            | "winlogon.exe"
            | "services.exe"
            | "lsass.exe"
            | "svchost.exe"
            | "dwm.exe"
            | "explorer.exe"
            | "fontdrvhost.exe"
            | "audiodg.exe"
            | "ctfmon.exe"
            | "conhost.exe"
            | "shellexperiencehost.exe"
            | "startmenuexperiencehost.exe"
            | "searchhost.exe"
            | "nvcontainer.exe"
            | "nvdisplay.container.exe"
            | "rusthelper.exe"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::nvidia::mock::MockNvml;

    #[test]
    fn d3cold_or_eco_skips_nvml_and_uses_ec_temp_fallback() {
        let mock_nvml = MockNvml::new_counting();
        let state = read_gpu_telemetry(GpuMode::Eco, DgpuPowerState::D3Cold, &mock_nvml, 49);
        assert_eq!(mock_nvml.call_count(), 0);
        assert_eq!(state.temp_c, Some(49));
        assert!(state.asleep);
    }

    #[test]
    fn active_standard_mode_reads_nvml_telemetry() {
        let mock_nvml = MockNvml::new_counting();
        let state = read_gpu_telemetry(GpuMode::Standard, DgpuPowerState::ActiveD0, &mock_nvml, -1);
        assert_eq!(mock_nvml.call_count(), 1);
        assert_eq!(state.temp_c, Some(54));
        assert_eq!(state.power_w, Some(12.5));
        assert!(!state.asleep);
    }

    #[test]
    fn optimized_mode_maps_ac_to_standard_and_dc_to_eco() {
        assert_eq!(auto_gpu_target(true), GpuMode::Standard);
        assert_eq!(auto_gpu_target(false), GpuMode::Eco);
    }
}
