#![allow(dead_code)] // Full surface consumed across Phases 4-6

use std::path::PathBuf;
use std::process::Command;

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::acpi::AcpiBackend;
use crate::acpi::constants::BATTERY_LIMIT;
use crate::config::AppConfig;
use crate::log;
use crate::platform::win32;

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
    let discharge_watts_x100 = acpi.get_battery_discharge().map(|w| (w * 100.0) as i32);

    BatteryStatus {
        ac_online,
        percent,
        charging,
        discharge_watts_x100,
    }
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
    let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
        return;
    };
    let report_path = profile.join("battery-report.html");
    let system_dir = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32");
    let powercfg = system_dir.join("powercfg.exe");

    let status = Command::new(powercfg)
        .args(["/batteryreport", "/output"])
        .arg(&report_path)
        .current_dir(&profile)
        .status();

    match status {
        Ok(s) if s.success() && report_path.is_file() => {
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
