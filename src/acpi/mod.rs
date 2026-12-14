#![allow(dead_code)] // Trait methods consumed across Phases 3-6

pub mod constants;
pub mod wmi_events;

use std::collections::HashMap;
use std::sync::{Mutex, RwLock};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::core::PCWSTR;

use crate::log;
use crate::platform::win32::{self, OwnedHandle};
use constants::{
    ATKACPI_PATH, BATTERY_DISCHARGE, CONTROL_CODE, CPU_FAN, DEVS, DSTS, GPU_FAN, INIT, TUF_KB,
    TUF_KB_BRIGHTNESS, TUF_KB_STATE, TUF_KB2, WDOG,
};

const ASUS_WMI_KEYBOARD_POWER_BOOT: u32 = 0x03 << 16;
const ASUS_WMI_KEYBOARD_POWER_AWAKE: u32 = 0x0C << 16;
const ASUS_WMI_KEYBOARD_POWER_SLEEP: u32 = 0x30 << 16;
const ASUS_WMI_KEYBOARD_POWER_SHUTDOWN: u32 = 0xC0 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanChannel {
    Cpu,
    Gpu,
}

pub trait AcpiBackend: Send + Sync {
    fn is_connected(&self) -> bool;
    fn device_init(&self) -> [u8; 16];
    fn device_watchdog(&self) -> [u8; 16];
    fn device_get(&self, device_id: u32) -> i32;
    fn device_get_buf(&self, device_id: u32, status: u32) -> [u8; 16];
    fn device_set(&self, device_id: u32, status: u32, log_name: Option<&str>) -> i32;
    fn device_set_buf(&self, device_id: u32, params: &[u8], log_name: Option<&str>) -> i32;
    fn is_supported(&self, device_id: u32) -> bool;

    fn get_fan(&self, fan: FanChannel) -> i32 {
        let endpoint = match fan {
            FanChannel::Cpu => CPU_FAN,
            FanChannel::Gpu => GPU_FAN,
        };
        let raw = self.device_get(endpoint);
        let speed = raw & 0xFFFF;
        if speed > 120 || (speed == 0 && raw < 0) {
            -1
        } else {
            speed
        }
    }

    fn get_battery_discharge(&self) -> Option<f32> {
        let buf = self.device_get_buf(BATTERY_DISCHARGE, 0);
        decode_battery_discharge(&buf)
    }

    fn tuf_kb_brightness(&self, brightness: u8) -> i32 {
        let param = 0x80 | u32::from(brightness & 0x7F);
        self.device_set(TUF_KB_BRIGHTNESS, param, Some("TUF Backlight"))
    }

    fn tuf_kb_rgb(&self, mode: u8, rgb: [u8; 3], speed: u8) -> i32 {
        let mut setting = [0xB4, mode, rgb[0], rgb[1], rgb[2], speed];
        let result = self.device_set_buf(TUF_KB, &setting, Some("TUF RGB"));
        if result != 1 {
            setting[0] = 0xB3;
            let _ = self.device_set_buf(TUF_KB2, &setting, Some("TUF RGB2"));
            setting[0] = 0xB4;
            return self.device_set_buf(TUF_KB2, &setting, Some("TUF RGB2"));
        }
        result
    }

    fn tuf_kb_power(&self, awake: bool, boot: bool, sleep: bool, shutdown: bool, save: bool) {
        let mut state: u32 = 0xBD;
        if boot {
            state |= ASUS_WMI_KEYBOARD_POWER_BOOT;
        }
        if awake {
            state |= ASUS_WMI_KEYBOARD_POWER_AWAKE;
        }
        if sleep {
            state |= ASUS_WMI_KEYBOARD_POWER_SLEEP;
        }
        if shutdown {
            state |= ASUS_WMI_KEYBOARD_POWER_SHUTDOWN;
        }
        if save {
            state |= 0x01 << 8;
        }
        if self.device_set(TUF_KB_STATE, state, Some("TUF_KB")) == 0 {
            let _ = self.device_set(TUF_KB_STATE, state & !(0x01 << 8), Some("TUF_KB"));
        }
    }
}

pub struct AtkAcpi {
    handle: Mutex<Option<OwnedHandle>>,
    support_cache: RwLock<HashMap<u32, bool>>,
}

impl AtkAcpi {
    pub fn connect_with_retry(max_attempts: u32, delay_ms: u64) -> Self {
        let mut connected = None;
        for attempt in 1..=max_attempts.max(1) {
            if let Some(handle) = try_open_acpi_handle() {
                connected = Some(handle);
                break;
            }
            if attempt < max_attempts {
                log::write_line(&format!(
                    "Waiting for ASUS ACPI interface ({attempt}/{max_attempts})..."
                ));
                thread::sleep(Duration::from_millis(delay_ms));
            }
        }

        Self {
            handle: Mutex::new(connected),
            support_cache: RwLock::new(HashMap::new()),
        }
    }

    fn call_method(&self, method_id: u32, args: &[u8]) -> [u8; 16] {
        let in_buf = build_acpi_call_buf(method_id, args);
        let mut out_buf = [0u8; 16];

        let Ok(guard) = self.handle.lock() else {
            return out_buf;
        };
        let Some(ref owned) = *guard else {
            return out_buf;
        };

        let mut returned = 0u32;
        let _ = unsafe {
            DeviceIoControl(
                owned.0,
                CONTROL_CODE,
                Some(in_buf.as_ptr().cast()),
                in_buf.len() as u32,
                Some(out_buf.as_mut_ptr().cast()),
                out_buf.len() as u32,
                Some(&mut returned),
                None,
            )
        };
        out_buf
    }
}

impl AcpiBackend for AtkAcpi {
    fn is_connected(&self) -> bool {
        self.handle
            .lock()
            .map(|g| g.as_ref().is_some_and(OwnedHandle::is_valid))
            .unwrap_or(false)
    }

    fn device_init(&self) -> [u8; 16] {
        self.call_method(INIT, &[0u8; 8])
    }

    fn device_watchdog(&self) -> [u8; 16] {
        self.call_method(WDOG, &[0u8; 8])
    }

    fn device_get(&self, device_id: u32) -> i32 {
        let out = self.device_get_buf(device_id, 0);
        decode_dsts_i32(&out)
    }

    fn device_get_buf(&self, device_id: u32, status: u32) -> [u8; 16] {
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&device_id.to_le_bytes());
        args[4..8].copy_from_slice(&status.to_le_bytes());
        self.call_method(DSTS, &args)
    }

    fn device_set(&self, device_id: u32, status: u32, log_name: Option<&str>) -> i32 {
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&device_id.to_le_bytes());
        args[4..8].copy_from_slice(&status.to_le_bytes());
        let out = self.call_method(DEVS, &args);
        let result = i32::from_le_bytes([out[0], out[1], out[2], out[3]]);
        if let Some(name) = log_name {
            let outcome = if result == 1 {
                "OK".to_string()
            } else {
                result.to_string()
            };
            log::write_line(&format!("{name} = {status} : {outcome}"));
        }
        result
    }

    fn device_set_buf(&self, device_id: u32, params: &[u8], log_name: Option<&str>) -> i32 {
        let mut args = Vec::with_capacity(4 + params.len());
        args.extend_from_slice(&device_id.to_le_bytes());
        args.extend_from_slice(params);
        let out = self.call_method(DEVS, &args);
        let result = i32::from_le_bytes([out[0], out[1], out[2], out[3]]);
        if let Some(name) = log_name {
            let outcome = if result == 1 {
                "OK".to_string()
            } else {
                result.to_string()
            };
            log::write_line(&format!("{name} = {params:02X?} : {outcome}"));
        }
        result
    }

    fn is_supported(&self, device_id: u32) -> bool {
        let cached = self
            .support_cache
            .read()
            .ok()
            .and_then(|c| c.get(&device_id).copied());
        if let Some(supported) = cached {
            return supported;
        }
        let supported = self.device_get(device_id) >= 0;
        if let Ok(mut cache) = self.support_cache.write() {
            cache.insert(device_id, supported);
        }
        supported
    }
}

fn try_open_acpi_handle() -> Option<OwnedHandle> {
    let wide = win32::to_wide_null(ATKACPI_PATH);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;
    let owned = OwnedHandle(handle);
    owned.is_valid().then_some(owned)
}

pub fn build_acpi_call_buf(method_id: u32, args: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + args.len());
    buf.extend_from_slice(&method_id.to_le_bytes());
    buf.extend_from_slice(&(args.len() as u32).to_le_bytes());
    buf.extend_from_slice(args);
    buf
}

pub fn decode_dsts_i32(out_buf: &[u8]) -> i32 {
    if out_buf.len() < 4 {
        return -1;
    }
    i32::from_le_bytes([out_buf[0], out_buf[1], out_buf[2], out_buf[3]]).wrapping_sub(65_536)
}

pub fn decode_battery_discharge(buf: &[u8]) -> Option<f32> {
    if buf.len() < 3 || buf[2] == 0 {
        return None;
    }
    let raw = i16::from_le_bytes([buf[0], buf[1]]);
    Some(f32::from(raw) / 100.0)
}

#[cfg(test)]
pub mod mock {
    use super::*;

    pub struct MockAcpi {
        pub connected: bool,
        pub get_responses: Mutex<HashMap<u32, i32>>,
        pub devs_responses: Mutex<HashMap<u32, i32>>,
        pub recorded_devs: Mutex<Vec<(u32, Vec<u8>)>>,
    }

    impl MockAcpi {
        pub fn with_devs_response(device_id: u32, result: i32) -> Self {
            let mut devs = HashMap::new();
            devs.insert(device_id, result);
            Self {
                connected: true,
                get_responses: Mutex::new(HashMap::new()),
                devs_responses: Mutex::new(devs),
                recorded_devs: Mutex::new(Vec::new()),
            }
        }

        pub fn recorded_devs(&self) -> Vec<(u32, Vec<u8>)> {
            self.recorded_devs.lock().unwrap().clone()
        }
    }

    impl AcpiBackend for MockAcpi {
        fn is_connected(&self) -> bool {
            self.connected
        }

        fn device_init(&self) -> [u8; 16] {
            [0u8; 16]
        }

        fn device_watchdog(&self) -> [u8; 16] {
            [0u8; 16]
        }

        fn device_get(&self, device_id: u32) -> i32 {
            self.get_responses
                .lock()
                .unwrap()
                .get(&device_id)
                .copied()
                .unwrap_or(-65_536)
        }

        fn device_get_buf(&self, _device_id: u32, _status: u32) -> [u8; 16] {
            [0u8; 16]
        }

        fn device_set(&self, device_id: u32, status: u32, _log_name: Option<&str>) -> i32 {
            self.recorded_devs
                .lock()
                .unwrap()
                .push((device_id, status.to_le_bytes().to_vec()));
            self.devs_responses
                .lock()
                .unwrap()
                .get(&device_id)
                .copied()
                .unwrap_or(1)
        }

        fn device_set_buf(&self, device_id: u32, params: &[u8], _log_name: Option<&str>) -> i32 {
            self.recorded_devs
                .lock()
                .unwrap()
                .push((device_id, params.to_vec()));
            self.devs_responses
                .lock()
                .unwrap()
                .get(&device_id)
                .copied()
                .unwrap_or(1)
        }

        fn is_supported(&self, device_id: u32) -> bool {
            self.device_get(device_id) >= 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockAcpi;
    use super::*;

    #[test]
    fn builds_dsts_and_devs_ioctl_frames_correctly() {
        let frame = build_acpi_call_buf(DSTS, &0x0009_0020u32.to_le_bytes());
        assert_eq!(frame.len(), 12);
        assert_eq!(&frame[0..4], &DSTS.to_le_bytes());
        assert_eq!(&frame[4..8], &4u32.to_le_bytes());
        assert_eq!(&frame[8..12], &0x0009_0020u32.to_le_bytes());
        assert_eq!(decode_dsts_i32(&0x0001_0001u32.to_le_bytes()), 1);
        assert_eq!(decode_dsts_i32(&0u32.to_le_bytes()), -65_536);
    }

    #[test]
    fn tuf_rgb_falls_back_to_tuf_kb2_when_primary_returns_zero() {
        let mock = MockAcpi::with_devs_response(TUF_KB, 0);
        mock.tuf_kb_rgb(1, [255, 16, 32], 0xEB);
        let calls = mock.recorded_devs();
        assert_eq!(calls[0], (TUF_KB, vec![0xB4, 1, 255, 16, 32, 0xEB]));
        assert_eq!(calls[1], (TUF_KB2, vec![0xB3, 1, 255, 16, 32, 0xEB]));
        assert_eq!(calls[2], (TUF_KB2, vec![0xB4, 1, 255, 16, 32, 0xEB]));
    }
}
