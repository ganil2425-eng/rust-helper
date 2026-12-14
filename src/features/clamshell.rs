#![allow(dead_code)] // Consumed when WM_POWERBROADCAST / Extra toggles connect in Phases 5-6

use windows::Win32::System::Power::{
    PowerSetActiveScheme, PowerWriteACValueIndex, PowerWriteDCValueIndex,
};
use windows::core::GUID;

use crate::config::AppConfig;
use crate::features::{display, modes};
use crate::log;

// 4F971E89-EEBD-4455-A8DE-9E59040E7347
static GUID_SYSTEM_BUTTON_SUBGROUP: GUID = GUID::from_u128(0x4f971e89_eebd_4455_a8de_9e59040e7347);
// 5CA83367-6E45-459F-A27B-476B1D01C936
static GUID_LIDACTION: GUID = GUID::from_u128(0x5ca83367_6e45_459f_a27b_476b1d01c936);

pub fn update_lid_action_if_enabled() {
    let enabled = AppConfig::global()
        .lock()
        .map(|c| c.get_bool("clamshell") || c.get_bool("toggle_clamshell_mode"))
        .unwrap_or(false);
    if !enabled {
        return;
    }

    apply_clamshell_setting(true);
}

pub fn apply_clamshell_setting(enabled: bool) {
    let external = if enabled {
        display::is_external_display_connected()
    } else {
        false
    };
    // 0 = Do nothing when Clamshell active + external display connected, 1 = Sleep otherwise
    let action = u32::from(!(enabled && external));
    let Some(scheme) = modes::get_active_scheme() else {
        return;
    };

    let _ = unsafe {
        PowerWriteACValueIndex(
            None,
            &raw const scheme,
            Some(&raw const GUID_SYSTEM_BUTTON_SUBGROUP),
            Some(&raw const GUID_LIDACTION),
            action,
        )
    };
    let _ = unsafe {
        PowerWriteDCValueIndex(
            None,
            &raw const scheme,
            Some(&raw const GUID_SYSTEM_BUTTON_SUBGROUP),
            Some(&raw const GUID_LIDACTION),
            action,
        )
    };
    let _ = unsafe { PowerSetActiveScheme(None, Some(&raw const scheme)) };
    log::write_line(&format!(
        "Clamshell lid action -> {} (enabled={enabled}, external={external})",
        if action == 0 { "DoNothing" } else { "Sleep" }
    ));
}
