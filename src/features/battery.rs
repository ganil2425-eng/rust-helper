#![allow(dead_code)] // Full surface consumed across Phases 4-6

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::core::{GUID, PCWSTR};

use crate::acpi::AcpiBackend;
use crate::acpi::constants::BATTERY_LIMIT;
use crate::config::AppConfig;
use crate::log;
use crate::platform::win32::{self, OwnedHandle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryStatus {
    pub ac_online: bool,
    pub percent: Option<u8>,
    pub charging: bool,
    pub discharge_watts_x100: Option<i32>,
}

pub fn clamp_fx506hf_charge_limit(limit: i64) -> u8 {
    if limit > 85 {
        100
    } else if limit >= 80 {
        80
    } else if limit < 60 {
        60
    } else {
        limit as u8
    }
}

pub fn set_charge_limit(acpi: &dyn AcpiBackend, requested: Option<i64>) -> Option<u8> {
    let raw = requested.or_else(|| {
        AppConfig::global()
            .lock()
            .ok()
            .map(|c| c.get_i64("charge_limit", 80))
    })?;

    if !(40..=100).contains(&raw) {
        return None;
    }

    let limit = clamp_fx506hf_charge_limit(raw);
    let _ = acpi.device_set(BATTERY_LIMIT, u32::from(limit), Some("BatteryLimit"));

    if let Ok(mut cfg) = AppConfig::global().lock() {
        cfg.set_i64("charge_limit", i64::from(limit));
        cfg.set_i64("charge_full", 0);
        let _ = cfg.flush();
    }

    Some(limit)
}

pub fn toggle_charge_full(acpi: &dyn AcpiBackend) -> bool {
    let currently_full = AppConfig::global()
        .lock()
        .map(|c| c.get_bool("charge_full"))
        .unwrap_or(false);

    if currently_full {
        let _ = set_charge_limit(acpi, None);
        false
    } else {
        let _ = acpi.device_set(BATTERY_LIMIT, 100, Some("BatteryLimitFull"));
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("charge_full", 1);
            let _ = cfg.flush();
        }
        true
    }
}

pub fn read_battery_status(acpi: &dyn AcpiBackend) -> BatteryStatus {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&raw mut sps) }.is_ok();
    if !ok {
        return BatteryStatus {
            ac_online: true,
            percent: None,
            charging: false,
            discharge_watts_x100: None,
        };
    }

    let ac_online = sps.ACLineStatus == 1;
    let percent = (sps.BatteryLifePercent <= 100).then_some(sps.BatteryLifePercent);
    let charging = (sps.BatteryFlag & 8) != 0;
    let discharge_watts_x100 = acpi
        .get_battery_discharge()
        .map(|w| (w * 100.0).round() as i32)
        .or_else(read_native_battery_rate_x100);

    BatteryStatus {
        ac_online,
        percent,
        charging,
        discharge_watts_x100,
    }
}

static GUID_DEVINTERFACE_BATTERY: GUID = GUID::from_u128(0x72631e54_78a4_11d0_bcf7_00aa00b7b32a);
const IOCTL_BATTERY_QUERY_TAG: u32 = 0x0029_4040;
const IOCTL_BATTERY_QUERY_STATUS: u32 = 0x0029_404C;

#[repr(C)]
#[derive(Default)]
struct BatteryWaitStatus {
    battery_tag: u32,
    timeout: u32,
    power_state: u32,
    low_capacity: u32,
    high_capacity: u32,
}

#[repr(C)]
#[derive(Default)]
struct BatteryQueryStatus {
    power_state: u32,
    capacity: u32,
    voltage: i32,
    rate: i32,
}

static BATTERY_PATH_CACHE: OnceLock<Mutex<Option<Vec<u16>>>> = OnceLock::new();

fn find_battery_device_path() -> Option<Vec<u16>> {
    let cache = BATTERY_PATH_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(ref cached) = *guard
    {
        return Some(cached.clone());
    }

    let info = unsafe {
        SetupDiGetClassDevsW(
            Some(&raw const GUID_DEVINTERFACE_BATTERY),
            None,
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }
    .ok()?;
    struct DevInfoGuard(HDEVINFO);
    impl Drop for DevInfoGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }
    let _guard = DevInfoGuard(info);

    let mut did = SP_DEVICE_INTERFACE_DATA {
        cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
        ..Default::default()
    };
    unsafe {
        SetupDiEnumDeviceInterfaces(
            info,
            None,
            &raw const GUID_DEVINTERFACE_BATTERY,
            0,
            &raw mut did,
        )
    }
    .ok()?;

    let mut required = 0u32;
    let _ = unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            info,
            &raw const did,
            None,
            0,
            Some(&raw mut required),
            None,
        )
    };
    if required < 8 {
        return None;
    }

    let words = (required as usize).div_ceil(4);
    let mut raw_buf = vec![0u32; words];
    raw_buf[0] = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
    let detail_ptr = raw_buf
        .as_mut_ptr()
        .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            info,
            &raw const did,
            Some(detail_ptr),
            required,
            None,
            None,
        )
    }
    .ok()?;

    let u16_slice = unsafe {
        std::slice::from_raw_parts(
            raw_buf.as_ptr().cast::<u16>().add(2),
            (required as usize / 2).saturating_sub(2),
        )
    };
    let len = u16_slice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(u16_slice.len());
    let mut wide = u16_slice[..len].to_vec();
    wide.push(0);

    if let Ok(mut guard) = cache.lock() {
        *guard = Some(wide.clone());
    }
    Some(wide)
}

fn read_native_battery_rate_x100() -> Option<i32> {
    let wide = find_battery_device_path()?;
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    let Ok(raw_handle) = handle else {
        if let Some(cache) = BATTERY_PATH_CACHE.get()
            && let Ok(mut guard) = cache.lock()
        {
            *guard = None;
        }
        return None;
    };
    let owned = OwnedHandle(raw_handle);
    if !owned.is_valid() {
        return None;
    }

    let timeout = 0u32;
    let mut tag = 0u32;
    let mut bytes = 0u32;
    unsafe {
        DeviceIoControl(
            owned.0,
            IOCTL_BATTERY_QUERY_TAG,
            Some((&raw const timeout).cast()),
            4,
            Some((&raw mut tag).cast()),
            4,
            Some(&raw mut bytes),
            None,
        )
    }
    .ok()?;
    if tag == 0 {
        return None;
    }

    let wait = BatteryWaitStatus {
        battery_tag: tag,
        ..Default::default()
    };
    let mut status = BatteryQueryStatus::default();
    unsafe {
        DeviceIoControl(
            owned.0,
            IOCTL_BATTERY_QUERY_STATUS,
            Some((&raw const wait).cast()),
            std::mem::size_of::<BatteryWaitStatus>() as u32,
            Some((&raw mut status).cast()),
            std::mem::size_of::<BatteryQueryStatus>() as u32,
            Some(&raw mut bytes),
            None,
        )
    }
    .ok()?;

    if status.rate == i32::MIN || status.rate == 0 {
        return None;
    }
    Some(status.rate / 10)
}

pub fn is_ac_online() -> bool {
    let mut sps = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&raw mut sps) }.is_ok() {
        sps.ACLineStatus == 1
    } else {
        true
    }
}

pub fn open_battery_report() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
        return;
    };
    if !profile.is_dir() || win32::is_reparse_point(&profile) {
        return;
    }
    let report_path = profile.join("battery-report.html");
    if win32::is_reparse_point(&report_path) {
        log::write_line("Battery report blocked: target is a reparse point");
        return;
    }
    let system_dir = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32");
    let powercfg = system_dir.join("powercfg.exe");

    let status = Command::new(powercfg)
        .args(["/batteryreport", "/output"])
        .arg(&report_path)
        .current_dir(&profile)
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    match status {
        Ok(s) if s.success() && report_path.is_file() && !win32::is_reparse_point(&report_path) => {
            win32::shell_open_url(&report_path.to_string_lossy());
        }
        Ok(s) => log::write_line(&format!("powercfg exited with {s}")),
        Err(err) => log::write_line(&format!("Battery report failed: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_limit_snaps_to_supported_fx506hf_steps() {
        assert_eq!(clamp_fx506hf_charge_limit(55), 60);
        assert_eq!(clamp_fx506hf_charge_limit(75), 75);
        assert_eq!(clamp_fx506hf_charge_limit(83), 80);
        assert_eq!(clamp_fx506hf_charge_limit(90), 100);
    }
}
