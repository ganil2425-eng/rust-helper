#![allow(dead_code)] // Full surface consumed across Phases 4-6

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Graphics::Gdi::{
    CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS,
    ENUM_DISPLAY_SETTINGS_MODE, EnumDisplaySettingsExW,
};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::core::{PCWSTR, w};

use crate::acpi::AcpiBackend;
use crate::acpi::constants::{KEY_BRIGHTNESS_DOWN, KEY_BRIGHTNESS_UP, UNIVERSAL_CONTROL};
use crate::features::battery;
use crate::log;
use crate::platform::win32;

pub fn target_rate_for_power(ac_online: bool, min_rate: u32, max_rate: u32) -> u32 {
    if ac_online { max_rate } else { min_rate }
}

pub fn find_laptop_screen() -> Option<String> {
    let (paths, _modes) = query_active_display_config()?;
    for path in paths {
        let mut target: DISPLAYCONFIG_TARGET_DEVICE_NAME = unsafe { std::mem::zeroed() };
        target.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        };

        if unsafe { DisplayConfigGetDeviceInfo(&raw mut target.header) } != 0 {
            continue;
        }
        let tech = target.outputTechnology;
        let is_internal = tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
            || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED;
        if !is_internal {
            continue;
        }

        let mut source: DISPLAYCONFIG_SOURCE_DEVICE_NAME = unsafe { std::mem::zeroed() };
        source.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        };
        if unsafe { DisplayConfigGetDeviceInfo(&raw mut source.header) } == 0 {
            return Some(utf16_slice_to_string(&source.viewGdiDeviceName));
        }
    }
    None
}

pub fn is_external_display_connected() -> bool {
    let Some((paths, _)) = query_active_display_config() else {
        return false;
    };
    for path in paths {
        let mut target: DISPLAYCONFIG_TARGET_DEVICE_NAME = unsafe { std::mem::zeroed() };
        target.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        };
        if unsafe { DisplayConfigGetDeviceInfo(&raw mut target.header) } != 0 {
            continue;
        }
        let tech = target.outputTechnology;
        if tech != DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
            && tech != DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
        {
            return true;
        }
    }
    false
}

pub fn get_refresh_rate(device: Option<&str>) -> Option<u32> {
    let dev = device?;
    let wide = win32::to_wide_null(dev);
    let mut dm = new_devmode();
    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wide.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &raw mut dm,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
    };
    ok.as_bool().then_some(dm.dmDisplayFrequency)
}

pub fn get_max_refresh_rate(device: Option<&str>) -> Option<u32> {
    let dev = device?;
    let wide = win32::to_wide_null(dev);
    let mut dm = new_devmode();
    let mut max_hz = 0u32;
    let mut idx = 0u32;

    while unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wide.as_ptr()),
            ENUM_DISPLAY_SETTINGS_MODE(idx),
            &raw mut dm,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
    }
    .as_bool()
    {
        if dm.dmDisplayFrequency > max_hz {
            max_hz = dm.dmDisplayFrequency;
        }
        idx += 1;
    }

    (max_hz > 0).then_some(max_hz)
}

pub fn set_refresh_rate(device: &str, hz: u32) -> bool {
    let wide = win32::to_wide_null(device);
    let mut dm = new_devmode();
    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wide.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &raw mut dm,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
    };
    if !ok.as_bool() {
        return false;
    }
    if dm.dmDisplayFrequency == hz {
        return true;
    }
    dm.dmDisplayFrequency = hz;
    dm.dmFields |= DM_DISPLAYFREQUENCY;

    let res = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(wide.as_ptr()),
            Some(&raw const dm),
            None,
            CDS_UPDATEREGISTRY,
            None,
        )
    };
    let success = res == DISP_CHANGE_SUCCESSFUL;
    log::write_line(&format!("Screen refresh {device} -> {hz}Hz: {success}"));
    success
}

pub fn auto_screen() {
    let Some(panel) = find_laptop_screen() else {
        return;
    };
    let min_hz = 60u32;
    let max_hz = get_max_refresh_rate(Some(&panel)).unwrap_or(144);
    let target = target_rate_for_power(battery::is_ac_online(), min_hz, max_hz);
    let _ = set_refresh_rate(&panel, target);
}

pub fn adjust_brightness_acpi(acpi: &dyn AcpiBackend, up: bool) {
    let key = if up {
        KEY_BRIGHTNESS_UP
    } else {
        KEY_BRIGHTNESS_DOWN
    };
    let _ = acpi.device_set(UNIVERSAL_CONTROL, key, Some("Brightness"));
}

/// Reads CPU thermal zone temperature in Celsius via Windows PDH (`\_TZ.THRM`),
/// matching `Asus Helper`'s fallback when `ATKACPI` `TEMP_CPU` returns `-65536`.
pub fn read_thermal_zone_cpu_c() -> Option<f32> {
    let mut query = PDH_HQUERY::default();
    if unsafe { PdhOpenQueryW(None, 0, &raw mut query) } != 0 {
        return None;
    }
    struct QueryGuard(PDH_HQUERY);
    impl Drop for QueryGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = PdhCloseQuery(self.0);
            }
        }
    }
    let _guard = QueryGuard(query);

    let mut counter = PDH_HCOUNTER::default();
    if unsafe {
        PdhAddEnglishCounterW(
            query,
            w!(r"\Thermal Zone Information(\_TZ.THRM)\Temperature"),
            0,
            &raw mut counter,
        )
    } != 0
    {
        return None;
    }

    if unsafe { PdhCollectQueryData(query) } != 0 {
        return None;
    }

    let mut val = PDH_FMT_COUNTERVALUE::default();
    if unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &raw mut val) } != 0 {
        return None;
    }

    let kelvin = unsafe { val.Anonymous.doubleValue };
    let celsius = (kelvin - 273.15) as f32;
    (celsius > 0.0 && celsius < 130.0).then_some(celsius)
}

fn query_active_display_config()
-> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    for _ in 0..3 {
        let mut num_paths = 0u32;
        let mut num_modes = 0u32;
        if unsafe {
            GetDisplayConfigBufferSizes(
                QDC_ONLY_ACTIVE_PATHS,
                &raw mut num_paths,
                &raw mut num_modes,
            )
        } != ERROR_SUCCESS
        {
            return None;
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
        let rc = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &raw mut num_paths,
                paths.as_mut_ptr(),
                &raw mut num_modes,
                modes.as_mut_ptr(),
                None,
            )
        };
        if rc == ERROR_SUCCESS {
            paths.truncate(num_paths as usize);
            modes.truncate(num_modes as usize);
            return Some((paths, modes));
        }
        if rc != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
    }
    None
}

fn new_devmode() -> DEVMODEW {
    DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    }
}

fn utf16_slice_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_screen_selects_max_rate_on_ac_and_min_on_battery() {
        assert_eq!(target_rate_for_power(true, 60, 144), 144);
        assert_eq!(target_rate_for_power(false, 60, 144), 60);
    }
}
