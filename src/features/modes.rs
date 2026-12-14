#![allow(dead_code)] // Full surface consumed across Phases 4-6

use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;

use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Power::{
    PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex, PowerSetActiveScheme,
    PowerWriteACValueIndex, PowerWriteDCValueIndex,
};
use windows::core::{GUID, PCSTR, w};

use crate::acpi::AcpiBackend;
use crate::acpi::constants::{
    FX506HF_MAX_GPU_BOOST, FX506HF_MAX_GPU_TEMP, FX506HF_MAX_TOTAL_WATTS, FX506HF_MIN_GPU_TEMP,
    FX506HF_MIN_TOTAL_WATTS, PERF_BALANCED, PERF_SILENT, PERF_TURBO, PERFORMANCE_MODE, PPT_APU_A0,
    PPT_APU_A3, PPT_APU_C1, PPT_GPU_C0, PPT_GPU_C2,
};
use crate::config::AppConfig;
use crate::log;
use crate::worker::cancellable_sleep_ms;

// 54533251-82BE-4824-96C1-47B60B740D00
pub static GUID_CPU_SUBGROUP: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
// BE337238-0D82-4146-A960-4F3749D470C7
pub static GUID_CPU_BOOST: GUID = GUID::from_u128(0xbe337238_0d82_4146_a960_4f3749d470c7);
static GUID_SUB_PCIEXPRESS: GUID = GUID::from_u128(0x501a4d13_42af_4429_9fd1_a8218c268e20);
static GUID_PCI_EXPRESS_ASPM: GUID = GUID::from_u128(0xee12f906_d277_404b_b6da_e5fa1a576df5);
static GUID_SUB_NONE: GUID = GUID::from_u128(0xfea3413e_7e05_4911_9a71_700331f1c294);
static GUID_CONNECTIVITY_IN_STANDBY: GUID = GUID::from_u128(0xf15576e8_98b7_4186_b944_eafa664402d9);
static GUID_SLEEP_SUBGROUP: GUID = GUID::from_u128(0x238c9fa8_0aad_41ed_83f4_97be242c8f20);
static GUID_HIBERNATE_IDLE: GUID = GUID::from_u128(0x9d7815a6_7ee4_497e_8888_515a05f02364);

// Windows Power Plans
pub const PLAN_BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
pub const PLAN_HIGH_PERFORMANCE: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);

// Windows Power Overlays
pub const OVERLAY_BALANCED: GUID = GUID::from_u128(0x00000000_0000_0000_0000_000000000000);
pub const OVERLAY_SILENT: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
pub const OVERLAY_TURBO: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

pub fn mode_name(mode: i32) -> &'static str {
    match base_mode(mode) {
        1 => "Turbo",
        2 => "Silent",
        _ => "Balanced",
    }
}

pub fn windows_power_mode_name(val: i64) -> &'static str {
    match val {
        0 => "Best Power Efficiency",
        1 => "Balanced",
        2 => "Best Performance",
        3 => "High Performance Plan",
        _ => "Mode Default",
    }
}

pub fn cpu_boost_name(val: u32) -> &'static str {
    match val {
        0 => "Disabled",
        1 => "Enabled",
        2 => "Aggressive",
        3 => "Efficient Enabled",
        4 => "Efficient Aggressive",
        5 => "Aggressive at Guaranteed",
        6 => "Efficient at Guaranteed",
        _ => "Efficient Aggressive",
    }
}

pub fn base_mode(mode: i32) -> u32 {
    match mode {
        1 => PERF_TURBO,
        2 => PERF_SILENT,
        _ => PERF_BALANCED,
    }
}

pub fn default_boost_for_mode(mode: i32) -> u32 {
    match base_mode(mode) {
        1 => 2, // Aggressive
        2 => 0, // Disabled
        _ => 4, // Efficient Aggressive (prevents 95C spikes on i5-11400H)
    }
}

pub fn default_gpu_temp_for_mode(mode: i32) -> u32 {
    match base_mode(mode) {
        1 => 87,
        2 => 78,
        _ => 83,
    }
}

pub fn default_gpu_boost_for_mode(mode: i32) -> u32 {
    match base_mode(mode) {
        2 => 0,
        _ => 15,
    }
}

pub fn get_active_scheme() -> Option<GUID> {
    let mut ptr: *mut GUID = std::ptr::null_mut();
    let rc = unsafe { PowerGetActiveScheme(None, &raw mut ptr) };
    if rc != ERROR_SUCCESS || ptr.is_null() {
        return None;
    }
    let guid = unsafe { *ptr };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(ptr.cast())));
    }
    Some(guid)
}

pub fn get_cpu_boost(ac: bool) -> Option<u32> {
    let scheme = get_active_scheme()?;
    let mut val = 0u32;
    if ac {
        let rc = unsafe {
            PowerReadACValueIndex(
                None,
                Some(&raw const scheme),
                Some(&raw const GUID_CPU_SUBGROUP),
                Some(&raw const GUID_CPU_BOOST),
                &raw mut val,
            )
        };
        (rc == ERROR_SUCCESS).then_some(val)
    } else {
        let rc = unsafe {
            PowerReadDCValueIndex(
                None,
                Some(&raw const scheme),
                Some(&raw const GUID_CPU_SUBGROUP),
                Some(&raw const GUID_CPU_BOOST),
                &raw mut val,
            )
        };
        (rc == 0).then_some(val)
    }
}

pub fn set_cpu_boost(boost: u32) {
    let Some(scheme) = get_active_scheme() else {
        return;
    };
    let ac_changed = get_cpu_boost(true) != Some(boost);
    let dc_changed = get_cpu_boost(false) != Some(boost);
    if !ac_changed && !dc_changed {
        return;
    }

    if ac_changed {
        let _ = unsafe {
            PowerWriteACValueIndex(
                None,
                &raw const scheme,
                Some(&raw const GUID_CPU_SUBGROUP),
                Some(&raw const GUID_CPU_BOOST),
                boost,
            )
        };
    }
    if dc_changed {
        let _ = unsafe {
            PowerWriteDCValueIndex(
                None,
                &raw const scheme,
                Some(&raw const GUID_CPU_SUBGROUP),
                Some(&raw const GUID_CPU_BOOST),
                boost,
            )
        };
    }
    let _ = unsafe { PowerSetActiveScheme(None, Some(&raw const scheme)) };
    log::write_line(&format!("CPU Boost = {boost}"));
}

pub fn set_power_plan(plan: GUID) {
    if get_active_scheme() == Some(plan) {
        return;
    }
    let rc = unsafe { PowerSetActiveScheme(None, Some(&raw const plan)) };
    log::write_line(&format!("PowerPlan -> {:?} ({})", plan, rc.0));
}

type SetOverlayFn = unsafe extern "system" fn(*const GUID) -> u32;

fn resolve_power_overlay_fn() -> Option<SetOverlayFn> {
    static OVERLAY_FN: OnceLock<Option<usize>> = OnceLock::new();
    let addr = *OVERLAY_FN.get_or_init(|| {
        let module =
            unsafe { LoadLibraryExW(w!("powrprof.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .ok()?;
        let proc = unsafe {
            GetProcAddress(
                module,
                PCSTR(c"PowerSetActiveOverlayScheme".as_ptr().cast()),
            )
        }?;
        Some(proc as usize)
    });
    addr.map(|p| unsafe { std::mem::transmute::<usize, SetOverlayFn>(p) })
}

pub fn set_power_overlay(mode: i32) {
    let custom = AppConfig::global()
        .lock()
        .map(|cfg| cfg.get_i64(&format!("powermode_{mode}"), -1))
        .unwrap_or(-1);

    if custom == 3 {
        set_power_plan(PLAN_HIGH_PERFORMANCE);
        return;
    }

    let overlay = match custom {
        0 => OVERLAY_SILENT,
        1 => OVERLAY_BALANCED,
        2 => OVERLAY_TURBO,
        _ => match base_mode(mode) {
            1 => OVERLAY_TURBO,
            2 => OVERLAY_SILENT,
            _ => OVERLAY_BALANCED,
        },
    };

    set_power_plan(PLAN_BALANCED);

    if let Some(func) = resolve_power_overlay_fn() {
        let rc = unsafe { func(&raw const overlay) };
        log::write_line(&format!("PowerOverlay ({}) = {rc}", mode_name(mode)));
    }
}

pub fn get_aspm() -> i32 {
    let Some(scheme) = get_active_scheme() else {
        return -1;
    };
    let mut val = 0u32;
    let rc = unsafe {
        PowerReadACValueIndex(
            None,
            Some(&raw const scheme),
            Some(&raw const GUID_SUB_PCIEXPRESS),
            Some(&raw const GUID_PCI_EXPRESS_ASPM),
            &raw mut val,
        )
    };
    if rc == ERROR_SUCCESS { val as i32 } else { -1 }
}

pub fn set_aspm(status: u32) {
    let Some(scheme) = get_active_scheme() else {
        return;
    };
    if get_aspm() == status as i32 {
        return;
    }
    let _ = unsafe {
        PowerWriteACValueIndex(
            None,
            &raw const scheme,
            Some(&raw const GUID_SUB_PCIEXPRESS),
            Some(&raw const GUID_PCI_EXPRESS_ASPM),
            status,
        )
    };
    let _ = unsafe { PowerSetActiveScheme(None, Some(&raw const scheme)) };
    log::write_line(&format!("PCIe AC ASPM -> {status}"));
}

pub fn set_balanced_aspm_if_enabled() {
    let enabled = AppConfig::global()
        .lock()
        .map(|c| c.get_bool("aspm"))
        .unwrap_or(false);
    if enabled && get_active_scheme() == Some(PLAN_BALANCED) {
        set_aspm(0);
    }
}

pub fn set_connectivity_in_standby(ac: u32, dc: u32) {
    let Some(scheme) = get_active_scheme() else {
        return;
    };
    let _ = unsafe {
        PowerWriteACValueIndex(
            None,
            &raw const scheme,
            Some(&raw const GUID_SUB_NONE),
            Some(&raw const GUID_CONNECTIVITY_IN_STANDBY),
            ac,
        )
    };
    let _ = unsafe {
        PowerWriteDCValueIndex(
            None,
            &raw const scheme,
            Some(&raw const GUID_SUB_NONE),
            Some(&raw const GUID_CONNECTIVITY_IN_STANDBY),
            dc,
        )
    };
    let _ = unsafe { PowerSetActiveScheme(None, Some(&raw const scheme)) };
    log::write_line(&format!("Modern Standby connectivity -> {ac}/{dc}"));
}

pub fn get_hibernate_after_mins() -> u32 {
    let Some(scheme) = get_active_scheme() else {
        return 0;
    };
    let mut seconds = 0u32;
    let rc = unsafe {
        PowerReadDCValueIndex(
            None,
            Some(&raw const scheme),
            Some(&raw const GUID_SLEEP_SUBGROUP),
            Some(&raw const GUID_HIBERNATE_IDLE),
            &raw mut seconds,
        )
    };
    if rc == 0 { seconds / 60 } else { 0 }
}

pub fn set_hibernate_after_mins(minutes: u32) {
    let Some(scheme) = get_active_scheme() else {
        return;
    };
    let seconds = minutes.saturating_mul(60);
    let _ = unsafe {
        PowerWriteDCValueIndex(
            None,
            &raw const scheme,
            Some(&raw const GUID_SLEEP_SUBGROUP),
            Some(&raw const GUID_HIBERNATE_IDLE),
            seconds,
        )
    };
    let _ = unsafe { PowerSetActiveScheme(None, Some(&raw const scheme)) };
    log::write_line(&format!("Hibernate on battery -> {minutes} min"));
}

pub fn apply_power_limits(acpi: &dyn AcpiBackend, mode: i32) {
    let (pl1, pl2, apply_power, gpu_temp, gpu_boost) = {
        let Ok(cfg) = AppConfig::global().lock() else {
            return;
        };
        let apply = cfg.get_bool(&format!("auto_apply_power_{mode}"));
        let pl1 = cfg.get_i64(&format!("powermode_total_{mode}"), 45) as i32;
        let pl2 = cfg.get_i64(&format!("powermode_slow_{mode}"), pl1 as i64) as i32;
        let gt = cfg.get_i64(
            &format!("gpu_temp_{mode}"),
            i64::from(default_gpu_temp_for_mode(mode)),
        ) as i32;
        let gb = cfg.get_i64(
            &format!("gpu_boost_{mode}"),
            i64::from(default_gpu_boost_for_mode(mode)),
        ) as i32;
        (pl1, pl2, apply, gt, gb)
    };

    if apply_power {
        let clamped_pl1 = pl1.clamp(FX506HF_MIN_TOTAL_WATTS, FX506HF_MAX_TOTAL_WATTS) as u32;
        let clamped_pl2 = pl2.clamp(FX506HF_MIN_TOTAL_WATTS, FX506HF_MAX_TOTAL_WATTS) as u32;
        let _ = acpi.device_set(PPT_APU_A3, clamped_pl1, Some("PL1"));
        let _ = acpi.device_set(PPT_APU_A0, clamped_pl2, Some("PL2"));
        if acpi.is_supported(PPT_APU_C1) {
            let _ = acpi.device_set(PPT_APU_C1, clamped_pl2, Some("fPPT"));
        }
    }

    let clamped_temp = gpu_temp.clamp(FX506HF_MIN_GPU_TEMP, FX506HF_MAX_GPU_TEMP) as u32;
    let clamped_boost = gpu_boost.clamp(0, FX506HF_MAX_GPU_BOOST) as u32;
    let _ = acpi.device_set(PPT_GPU_C2, clamped_temp, Some("GPUTempTarget"));
    let _ = acpi.device_set(PPT_GPU_C0, clamped_boost, Some("GPUDynamicBoost"));
}

pub fn apply_performance_mode(
    acpi: &dyn AcpiBackend,
    mode: i32,
    gen_counter: &AtomicU64,
    my_gen: u64,
) {
    let base = base_mode(mode);
    let _ = acpi.device_set(PERFORMANCE_MODE, base, Some("Mode"));

    if !cancellable_sleep_ms(100, gen_counter, my_gen) {
        return;
    }

    set_power_overlay(mode);
    set_balanced_aspm_if_enabled();

    let boost = AppConfig::global()
        .lock()
        .map(|cfg| {
            cfg.get_i64(
                &format!("auto_boost_{mode}"),
                i64::from(default_boost_for_mode(mode)),
            ) as u32
        })
        .unwrap_or_else(|_| default_boost_for_mode(mode));
    set_cpu_boost(boost);

    if !cancellable_sleep_ms(200, gen_counter, my_gen) {
        return;
    }

    apply_power_limits(acpi, mode);
    log::write_line(&format!("Applied Performance Mode: {}", mode_name(mode)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_balanced_turbo_map_to_expected_defaults() {
        assert_eq!(default_boost_for_mode(0), 4);
        assert_eq!(default_boost_for_mode(1), 2);
        assert_eq!(default_boost_for_mode(2), 0);
        assert_eq!(default_gpu_temp_for_mode(0), 83);
        assert_eq!(default_gpu_temp_for_mode(1), 87);
        assert_eq!(default_gpu_temp_for_mode(2), 78);
        assert_eq!(default_gpu_boost_for_mode(0), 15);
        assert_eq!(default_gpu_boost_for_mode(1), 15);
        assert_eq!(default_gpu_boost_for_mode(2), 0);
    }
}
