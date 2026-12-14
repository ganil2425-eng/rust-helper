#![allow(dead_code)] // Full surface consumed in Phases 5-6

use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

use crate::acpi::AcpiBackend;
use crate::config::AppConfig;
use crate::features::battery;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AuraMode {
    Static = 0,
    Breathe = 1,
    ColorCycle = 2,
    Rainbow = 3,
    Strobe = 10,
}

impl AuraMode {
    pub fn from_i64(v: i64) -> Self {
        match v {
            1 => Self::Breathe,
            2 => Self::ColorCycle,
            3 => Self::Rainbow,
            10 => Self::Strobe,
            _ => Self::Static,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Static => "Static",
            Self::Breathe => "Breathe",
            Self::ColorCycle => "Color Cycle",
            Self::Rainbow => "Rainbow",
            Self::Strobe => "Strobe",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AuraSpeed {
    Slow = 0xE1,
    Normal = 0xEB,
    Fast = 0xF5,
}

impl AuraSpeed {
    pub fn from_i64(v: i64) -> Self {
        match v {
            0 => Self::Slow,
            2 => Self::Fast,
            _ => Self::Normal,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Slow => "Slow",
            Self::Normal => "Med",
            Self::Fast => "Fast",
        }
    }
}

pub fn set_brightness(acpi: &dyn AcpiBackend, level: u8) -> u8 {
    let clamped = level.min(3);
    let prev = AppConfig::global()
        .lock()
        .map(|c| c.get_i64("keyboard_brightness", 3))
        .unwrap_or(3);
    let _ = acpi.tuf_kb_brightness(clamped);
    if let Ok(mut cfg) = AppConfig::global().lock() {
        cfg.set_i64("keyboard_brightness", i64::from(clamped));
        let _ = cfg.flush();
    }
    if prev == 0 && clamped > 0 {
        apply_rgb_from_config(acpi);
    }
    clamped
}

pub fn cycle_brightness(acpi: &dyn AcpiBackend, delta: i8) -> u8 {
    let current = AppConfig::global()
        .lock()
        .map(|c| c.get_i64("keyboard_brightness", 3))
        .unwrap_or(3);
    let next = (current + i64::from(delta)).clamp(0, 3) as u8;
    set_brightness(acpi, next)
}

pub fn apply_rgb_from_config(acpi: &dyn AcpiBackend) {
    let (mode, rgb, speed) = {
        let Ok(cfg) = AppConfig::global().lock() else {
            return;
        };
        let mode = AuraMode::from_i64(cfg.get_i64("aura_mode", 0)) as u8;
        let packed = cfg.get_i64("aura_color", 0x00FF_FFFF) as u32;
        let rgb = [
            ((packed >> 16) & 0xFF) as u8,
            ((packed >> 8) & 0xFF) as u8,
            (packed & 0xFF) as u8,
        ];
        let speed = AuraSpeed::from_i64(cfg.get_i64("aura_speed", 1)) as u8;
        (mode, rgb, speed)
    };
    let _ = acpi.tuf_kb_rgb(mode, rgb, speed);
}

pub fn apply_power_flags_from_config(acpi: &dyn AcpiBackend) {
    let (awake, boot, sleep, shutdown) = {
        let Ok(cfg) = AppConfig::global().lock() else {
            return;
        };
        (
            cfg.get_i64("keyboard_awake", 1) == 1,
            cfg.get_i64("keyboard_boot", 0) == 1,
            cfg.get_i64("keyboard_sleep", 0) == 1,
            cfg.get_i64("keyboard_shutdown", 0) == 1,
        )
    };
    acpi.tuf_kb_power(awake, boot, sleep, shutdown, true);
}

pub struct KeyboardIdleTracker {
    active: bool,
}

impl KeyboardIdleTracker {
    pub fn new() -> Self {
        Self { active: true }
    }

    pub fn tick(&mut self, acpi: &dyn AcpiBackend) {
        let (configured_level, timeout_secs) = {
            let Ok(cfg) = AppConfig::global().lock() else {
                return;
            };
            let level = cfg.get_i64("keyboard_brightness", 3) as u8;
            let timeout = if battery::is_ac_online() {
                cfg.get_i64("keyboard_ac_timeout", 0)
            } else {
                cfg.get_i64("keyboard_timeout", 60)
            };
            (level, timeout)
        };

        if configured_level == 0 || timeout_secs <= 0 {
            if !self.active {
                self.active = true;
                if configured_level > 0 {
                    let _ = acpi.tuf_kb_brightness(configured_level.min(3));
                }
            }
            return;
        }

        let idle_secs = system_idle_seconds();
        if self.active && idle_secs > timeout_secs as u64 {
            self.active = false;
            let _ = acpi.tuf_kb_brightness(0);
        } else if !self.active && idle_secs < timeout_secs as u64 {
            self.active = true;
            let _ = acpi.tuf_kb_brightness(configured_level.min(3));
        }
    }
}

fn system_idle_seconds() -> u64 {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if !unsafe { GetLastInputInfo(&raw mut info) }.as_bool() {
        return 0;
    }
    let now_ticks = unsafe { windows::Win32::System::SystemInformation::GetTickCount() };
    u64::from(now_ticks.wrapping_sub(info.dwTime)) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acpi::constants::{TUF_KB, TUF_KB_BRIGHTNESS};
    use crate::acpi::mock::MockAcpi;

    #[test]
    fn tuf_brightness_clamps_to_three_and_encodes_msb() {
        let mock = MockAcpi::with_devs_response(TUF_KB_BRIGHTNESS, 1);
        let applied = set_brightness(&mock, 5);
        assert_eq!(applied, 3);
        let calls = mock.recorded_devs();
        assert_eq!(calls[0].0, TUF_KB_BRIGHTNESS);
        assert_eq!(calls[0].1, 0x83u32.to_le_bytes().to_vec());
    }

    #[test]
    fn aura_rgb_speed_and_mode_map_cleanly() {
        let mock = MockAcpi::with_devs_response(TUF_KB, 1);
        mock.tuf_kb_rgb(
            AuraMode::from_i64(1) as u8,
            [0x10, 0xD2, 0x91],
            AuraSpeed::from_i64(2) as u8,
        );
        let calls = mock.recorded_devs();
        assert_eq!(calls[0], (TUF_KB, vec![0xB4, 1, 0x10, 0xD2, 0x91, 0xF5]));
    }
}
