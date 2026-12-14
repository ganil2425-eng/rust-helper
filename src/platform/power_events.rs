#![allow(dead_code)] // Consumed in Phases 3-6

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Power::{
    HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification,
    UnregisterPowerSettingNotification,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, REGISTER_NOTIFICATION_FLAGS,
};
use windows::core::GUID;

// 5D3E9A59-E9D5-4B00-A6BD-FF34FF516548
pub const GUID_ACDC_POWER_SOURCE: GUID = GUID::from_u128(0x5d3e9a59_e9d5_4b00_a6bd_ff34ff516548);
// BA3E0F4D-B817-4094-A2D1-D56379E6A0F3
pub const GUID_LIDSWITCH_STATE_CHANGE: GUID =
    GUID::from_u128(0xba3e0f4d_b817_4094_a2d1_d56379e6a0f3);
// 6FE69556-704A-47A0-8F24-C28D936FDA47
pub const GUID_CONSOLE_DISPLAY_STATE: GUID =
    GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSource {
    Battery,
    Ac,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    PowerSourceChanged(PowerSource),
    LidStateChanged { open: bool },
    MonitorPowerChanged { on: bool },
    Suspending,
    Resumed,
}

pub struct PowerWatcher {
    handles: Vec<HPOWERNOTIFY>,
}

impl PowerWatcher {
    pub fn register(hwnd: HWND) -> Self {
        let guids = [
            GUID_ACDC_POWER_SOURCE,
            GUID_LIDSWITCH_STATE_CHANGE,
            GUID_CONSOLE_DISPLAY_STATE,
        ];
        let mut handles = Vec::with_capacity(guids.len());
        for guid in guids {
            if let Ok(h) = unsafe {
                RegisterPowerSettingNotification(
                    windows::Win32::Foundation::HANDLE(hwnd.0),
                    &guid,
                    REGISTER_NOTIFICATION_FLAGS(0),
                )
            } {
                handles.push(h);
            }
        }
        Self { handles }
    }
}

impl Drop for PowerWatcher {
    fn drop(&mut self) {
        for h in self.handles.drain(..) {
            unsafe {
                let _ = UnregisterPowerSettingNotification(h);
            }
        }
    }
}

pub fn decode_power_broadcast(wparam: usize, lparam: isize) -> Option<PowerEvent> {
    let event = wparam as u32;
    match event {
        PBT_APMSUSPEND => Some(PowerEvent::Suspending),
        PBT_APMRESUMEAUTOMATIC => Some(PowerEvent::Resumed),
        PBT_POWERSETTINGCHANGE if lparam != 0 => {
            let setting = unsafe { &*(lparam as *const POWERBROADCAST_SETTING) };
            let data = if setting.DataLength >= 4 {
                u32::from_le(unsafe {
                    std::ptr::read_unaligned(setting.Data.as_ptr().cast::<u32>())
                })
            } else if setting.DataLength >= 1 {
                u32::from(setting.Data[0])
            } else {
                return None;
            };
            decode_setting_guid(setting.PowerSetting, data)
        }
        _ => None,
    }
}

pub fn decode_setting_guid(guid: GUID, data: u32) -> Option<PowerEvent> {
    if guid == GUID_ACDC_POWER_SOURCE {
        // 0 = AC, 1 = DC Battery, 2 = Short-term DC
        let src = if data == 0 {
            PowerSource::Ac
        } else {
            PowerSource::Battery
        };
        Some(PowerEvent::PowerSourceChanged(src))
    } else if guid == GUID_LIDSWITCH_STATE_CHANGE {
        Some(PowerEvent::LidStateChanged { open: data != 0 })
    } else if guid == GUID_CONSOLE_DISPLAY_STATE {
        Some(PowerEvent::MonitorPowerChanged { on: data != 0 })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_ac_dc_and_lid_power_settings() {
        assert_eq!(
            decode_setting_guid(GUID_ACDC_POWER_SOURCE, 0),
            Some(PowerEvent::PowerSourceChanged(PowerSource::Ac))
        );
        assert_eq!(
            decode_setting_guid(GUID_ACDC_POWER_SOURCE, 1),
            Some(PowerEvent::PowerSourceChanged(PowerSource::Battery))
        );
        assert_eq!(
            decode_setting_guid(GUID_LIDSWITCH_STATE_CHANGE, 0),
            Some(PowerEvent::LidStateChanged { open: false })
        );
        assert_eq!(
            decode_setting_guid(GUID_CONSOLE_DISPLAY_STATE, 1),
            Some(PowerEvent::MonitorPowerChanged { on: true })
        );
    }
}
