#![allow(dead_code)] // Full surface consumed in Phases 5-7

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::acpi::constants::{
    FX506HF_FAN_MAX_CPU, FX506HF_FAN_MAX_GPU, INADEQUATE_FAN_MAX, TEMP_CPU, TEMP_GPU,
};
use crate::acpi::{AcpiBackend, FanChannel};
use crate::features::battery::{self, BatteryStatus};
use crate::features::display;
use crate::features::gpu::{self, GpuTelemetry};
use crate::features::nvidia::NvmlBackend;

#[derive(Debug, Clone)]
pub struct SensorSnapshot {
    pub cpu_temp_c: Option<f32>,
    pub gpu: GpuTelemetry,
    pub cpu_fan_raw: i32,
    pub gpu_fan_raw: i32,
    pub cpu_usage_pct: Option<u8>,
    pub ram_pct: Option<u8>,
    pub ram_used_mb: Option<u32>,
    pub battery: BatteryStatus,
}

pub struct CpuUsageTracker {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    initialized: bool,
    last_pct: Option<u8>,
}

impl CpuUsageTracker {
    pub fn new() -> Self {
        let mut tracker = Self {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            initialized: false,
            last_pct: None,
        };
        let _ = tracker.sample();
        tracker
    }

    pub fn sample(&mut self) -> Option<u8> {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe {
            GetSystemTimes(
                Some(&raw mut idle),
                Some(&raw mut kernel),
                Some(&raw mut user),
            )
        }
        .is_err()
        {
            return self.last_pct;
        }

        let i = filetime_to_u64(idle);
        let k = filetime_to_u64(kernel);
        let u = filetime_to_u64(user);

        if !self.initialized {
            self.prev_idle = i;
            self.prev_kernel = k;
            self.prev_user = u;
            self.initialized = true;
            return self.last_pct;
        }

        let delta_idle = i.saturating_sub(self.prev_idle);
        let delta_total = k.saturating_sub(self.prev_kernel) + u.saturating_sub(self.prev_user);

        self.prev_idle = i;
        self.prev_kernel = k;
        self.prev_user = u;

        if delta_total == 0 || delta_idle > delta_total {
            return self.last_pct.or(Some(0));
        }
        let pct = ((1.0 - (delta_idle as f64 / delta_total as f64)) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8;
        self.last_pct = Some(pct);
        self.last_pct
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

pub fn read_ram_info() -> Option<(u8, u32)> {
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&raw mut mem) }.ok()?;
    let used_mb = ((mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys)) / (1024 * 1024)) as u32;
    Some((mem.dwMemoryLoad.min(100) as u8, used_mb))
}

pub fn format_fan_speed(raw_x100: i32, max_x100: i32, show_rpm: bool) -> Option<String> {
    if raw_x100 < 0 {
        return None;
    }
    if show_rpm {
        Some(format!("{} RPM", raw_x100 * 100))
    } else {
        let denom = if max_x100 > 0 && max_x100 <= INADEQUATE_FAN_MAX {
            max_x100
        } else {
            FX506HF_FAN_MAX_CPU
        };
        let pct = ((f32::from(raw_x100 as i16) / f32::from(denom as i16)) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u32;
        Some(format!("{pct}%"))
    }
}

pub fn read_sensors(
    acpi: &dyn AcpiBackend,
    nvml: &dyn NvmlBackend,
    cpu_tracker: &mut CpuUsageTracker,
) -> SensorSnapshot {
    let ec_cpu = acpi.device_get(TEMP_CPU);
    let cpu_temp_c = if (0..125).contains(&ec_cpu) {
        Some(ec_cpu as f32)
    } else {
        display::read_thermal_zone_cpu_c()
    };

    let mode = gpu::read_gpu_mode(acpi);
    let pstate = gpu::read_dgpu_power_state();
    let ec_gpu = acpi.device_get(TEMP_GPU);
    let gpu_tele = gpu::read_gpu_telemetry(mode, pstate, nvml, ec_gpu);

    let cpu_fan_raw = acpi.get_fan(FanChannel::Cpu);
    let gpu_fan_raw = acpi.get_fan(FanChannel::Gpu);

    let _ = (FX506HF_FAN_MAX_CPU, FX506HF_FAN_MAX_GPU);

    let (ram_pct, ram_used_mb) = read_ram_info()
        .map(|(p, u)| (Some(p), Some(u)))
        .unwrap_or((None, None));

    SensorSnapshot {
        cpu_temp_c,
        gpu: gpu_tele,
        cpu_fan_raw,
        gpu_fan_raw,
        cpu_usage_pct: cpu_tracker.sample(),
        ram_pct,
        ram_used_mb,
        battery: battery::read_battery_status(acpi),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_fx506hf_fan_rpm_and_percent_correctly() {
        assert_eq!(
            format_fan_speed(30, FX506HF_FAN_MAX_CPU, true),
            Some("3000 RPM".to_string())
        );
        assert_eq!(
            format_fan_speed(29, FX506HF_FAN_MAX_CPU, false),
            Some("50%".to_string())
        );
        assert_eq!(format_fan_speed(-1, FX506HF_FAN_MAX_GPU, true), None);
    }
}
