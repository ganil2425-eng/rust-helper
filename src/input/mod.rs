use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_CONTROL,
    MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, SendInput, UnregisterHotKey, VIRTUAL_KEY, VK_F1,
    VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11, VK_F12, VK_F24,
    VK_LCONTROL, VK_LSHIFT, VK_LWIN, VK_MEDIA_PLAY_PAUSE, VK_O, VK_P, VK_S, VK_VOLUME_DOWN,
    VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetForegroundWindow, SendMessageW};
use windows::core::w;

use crate::config::AppConfig;
use crate::log;

const WM_APPCOMMAND: u32 = 0x0319;
const APPCOMMAND_MICROPHONE_VOLUME_MUTE: usize = 24;

pub const HOTKEY_TOGGLE_APP: i32 = 1;
pub const HOTKEY_CYCLE_PERF: i32 = 2;
pub const HOTKEY_TOGGLE_OVERLAY: i32 = 3;
pub const HOTKEY_FN_BASE: i32 = 100; // 101..=111 for F1..=F11 when software FN-Lock is active

pub struct KeyBindSlot {
    pub config_key: &'static str,
    pub label: &'static str,
    pub default_action: KeyAction,
}

pub const KEYBIND_SLOTS: [KeyBindSlot; 6] = [
    KeyBindSlot {
        config_key: "m1",
        label: "FN + F2 / Vol-",
        default_action: KeyAction::None,
    },
    KeyBindSlot {
        config_key: "m2",
        label: "FN + F3 / Vol+",
        default_action: KeyAction::None,
    },
    KeyBindSlot {
        config_key: "m3",
        label: "FN + F4 / Aura",
        default_action: KeyAction::None,
    },
    KeyBindSlot {
        config_key: "fnc",
        label: "FN + C",
        default_action: KeyAction::None,
    },
    KeyBindSlot {
        config_key: "fnv",
        label: "FN + V",
        default_action: KeyAction::None,
    },
    KeyBindSlot {
        config_key: "fne",
        label: "FN + NmEnt",
        default_action: KeyAction::ToggleApp,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    None,
    ToggleApp,
    CyclePerfMode,
    ToggleGpuEco,
    ToggleScreenHz,
    MuteMic,
    PlayPause,
    MuteSound,
    VolumeDown,
    VolumeUp,
    Screenshot,
    SilentMode,
}

impl KeyAction {
    pub const ALL: [Self; 12] = [
        Self::None,
        Self::ToggleApp,
        Self::CyclePerfMode,
        Self::ToggleGpuEco,
        Self::ToggleScreenHz,
        Self::MuteMic,
        Self::PlayPause,
        Self::MuteSound,
        Self::VolumeDown,
        Self::VolumeUp,
        Self::Screenshot,
        Self::SilentMode,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ToggleApp => "toggle_app",
            Self::CyclePerfMode => "perf_cycle",
            Self::ToggleGpuEco => "gpu_eco",
            Self::ToggleScreenHz => "screen_hz",
            Self::MuteMic => "mute_mic",
            Self::PlayPause => "play_pause",
            Self::MuteSound => "mute_sound",
            Self::VolumeDown => "vol_down",
            Self::VolumeUp => "vol_up",
            Self::Screenshot => "screenshot",
            Self::SilentMode => "silent_mode",
        }
    }

    pub fn from_config_str(s: &str) -> Self {
        match s.trim() {
            "toggle_app" => Self::ToggleApp,
            "perf_cycle" | "performance" => Self::CyclePerfMode,
            "gpu_eco" => Self::ToggleGpuEco,
            "screen_hz" => Self::ToggleScreenHz,
            "mute_mic" | "micmute" => Self::MuteMic,
            "play_pause" | "play" => Self::PlayPause,
            "mute_sound" | "mute" => Self::MuteSound,
            "vol_down" | "voldown" => Self::VolumeDown,
            "vol_up" | "volup" => Self::VolumeUp,
            "screenshot" => Self::Screenshot,
            "silent_mode" | "silent" => Self::SilentMode,
            _ => Self::None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Default / None",
            Self::ToggleApp => "Toggle Rust Helper",
            Self::CyclePerfMode => "Performance Mode",
            Self::ToggleGpuEco => "Toggle GPU Eco",
            Self::ToggleScreenHz => "Toggle 60/144Hz",
            Self::MuteMic => "Mute Microphone",
            Self::PlayPause => "Play / Pause",
            Self::MuteSound => "Mute Audio",
            Self::VolumeDown => "Volume Down",
            Self::VolumeUp => "Volume Up",
            Self::Screenshot => "Screenshot",
            Self::SilentMode => "Silent Mode",
        }
    }

    pub fn for_slot(config_key: &str) -> Self {
        let default = KEYBIND_SLOTS
            .iter()
            .find(|s| s.config_key == config_key)
            .map(|s| s.default_action)
            .unwrap_or(Self::None);
        if let Ok(cfg) = AppConfig::global().lock()
            && let Some(raw) = cfg.get_str(config_key)
        {
            return Self::from_config_str(raw);
        }
        default
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputOutcome {
    None,
    ToggleApp,
    CyclePerfMode,
    SilentMode,
    ToggleGpuEco,
    ToggleScreenHz,
    ToggleOverlay,
    CycleKbMode,
    KbBrightnessStep(i8),
    Toast(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WmiDispatch {
    Ignored,
    CyclePerfMode,
    CycleKbMode,
    KbBrightnessStep(i8),
    KeyBind(&'static str),
    ToggleApp,
    Toast(&'static str),
}

pub fn decode_wmi_event(code: i32) -> WmiDispatch {
    match code {
        // FX506HF Fn+F5 (Fan/Performance key)
        174 | 153 => WmiDispatch::CyclePerfMode,
        // FX506HF Fn+Aura / M-key RGB cycle
        178 | 179 => WmiDispatch::CycleKbMode,
        // FX506HF Fn+Down / Fn+Up (Keyboard backlight brightness)
        196 => WmiDispatch::KbBrightnessStep(-1),
        197 => WmiDispatch::KbBrightnessStep(1),
        // Customizable M / Fn shortcuts routed through KeyAction config
        56 | 134 | 51 => WmiDispatch::KeyBind("m1"),
        78 => WmiDispatch::KeyBind("m2"),
        136 => WmiDispatch::KeyBind("m3"),
        181 => WmiDispatch::KeyBind("fne"),
        // TUF ROG / Helper launch code
        56_000 => WmiDispatch::ToggleApp,
        // Hardware touchpad ACPI notification
        107 | 108 => WmiDispatch::Toast("Touchpad Toggled"),
        _ => WmiDispatch::Ignored,
    }
}

pub fn sync_hotkeys(hwnd: HWND) {
    let fn_lock = AppConfig::global()
        .lock()
        .map(|cfg| cfg.get_bool("fn_lock"))
        .unwrap_or(false);

    unregister_all_hotkeys(hwnd);

    let mods: HOT_KEY_MODIFIERS = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
    unsafe {
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_TOGGLE_APP, mods, u32::from(VK_F12.0));
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_CYCLE_PERF, mods, u32::from(VK_F5.0));
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_TOGGLE_OVERLAY, mods, u32::from(VK_O.0));
    }

    if fn_lock {
        let fkeys = [
            VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11,
        ];
        for (idx, vk) in fkeys.iter().enumerate() {
            let id = HOTKEY_FN_BASE + (idx as i32) + 1;
            let res = unsafe { RegisterHotKey(Some(hwnd), id, MOD_NOREPEAT, u32::from(vk.0)) };
            if let Err(err) = res {
                log::write_line(&format!("RegisterHotKey F{} failed: {err}", idx + 1));
            }
        }
    }
}

pub fn unregister_all_hotkeys(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_TOGGLE_APP);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CYCLE_PERF);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_TOGGLE_OVERLAY);
        for f_num in 1..=11 {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_FN_BASE + f_num);
        }
    }
}

pub fn dispatch_hotkey(id: i32) -> InputOutcome {
    match id {
        HOTKEY_TOGGLE_APP => InputOutcome::ToggleApp,
        HOTKEY_CYCLE_PERF => InputOutcome::CyclePerfMode,
        HOTKEY_TOGGLE_OVERLAY => InputOutcome::ToggleOverlay,
        101 => execute_key_action(KeyAction::MuteSound),
        102 => execute_key_action(KeyAction::VolumeDown),
        103 => execute_key_action(KeyAction::VolumeUp),
        104 => execute_key_action(KeyAction::MuteMic),
        105 => InputOutcome::CyclePerfMode,
        106 => execute_key_action(KeyAction::Screenshot),
        107 => InputOutcome::Toast("Screen Brightness - (Use Fn+F7)"),
        108 => InputOutcome::Toast("Screen Brightness + (Use Fn+F8)"),
        109 => {
            send_vk_combo(&[VK_LWIN, VK_P]);
            InputOutcome::None
        }
        110 => {
            send_vk_combo(&[VK_LWIN, VK_LCONTROL, VK_F24]);
            InputOutcome::Toast("Touchpad Toggled")
        }
        111 => {
            unsafe {
                let _ = SetSuspendState(false, false, false);
            }
            InputOutcome::None
        }
        _ => InputOutcome::None,
    }
}

pub fn execute_key_action(action: KeyAction) -> InputOutcome {
    match action {
        KeyAction::None => InputOutcome::None,
        KeyAction::ToggleApp => InputOutcome::ToggleApp,
        KeyAction::CyclePerfMode => InputOutcome::CyclePerfMode,
        KeyAction::ToggleGpuEco => InputOutcome::ToggleGpuEco,
        KeyAction::ToggleScreenHz => InputOutcome::ToggleScreenHz,
        KeyAction::MuteMic => {
            toggle_mic_mute();
            InputOutcome::Toast("Mic Mute Toggled")
        }
        KeyAction::PlayPause => {
            send_vk(VK_MEDIA_PLAY_PAUSE);
            InputOutcome::None
        }
        KeyAction::MuteSound => {
            send_vk(VK_VOLUME_MUTE);
            InputOutcome::None
        }
        KeyAction::VolumeDown => {
            send_vk(VK_VOLUME_DOWN);
            InputOutcome::None
        }
        KeyAction::VolumeUp => {
            send_vk(VK_VOLUME_UP);
            InputOutcome::None
        }
        KeyAction::Screenshot => {
            send_vk_combo(&[VK_LWIN, VK_LSHIFT, VK_S]);
            InputOutcome::None
        }
        KeyAction::SilentMode => InputOutcome::SilentMode,
    }
}

fn toggle_mic_mute() {
    let mut target = unsafe { GetForegroundWindow() };
    if target.0.is_null() {
        target = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.unwrap_or_default();
    }
    if target.0.is_null() {
        return;
    }
    let lparam = LPARAM((APPCOMMAND_MICROPHONE_VOLUME_MUTE << 16) as isize);
    unsafe {
        let _ = SendMessageW(
            target,
            WM_APPCOMMAND,
            Some(WPARAM(target.0 as usize)),
            Some(lparam),
        );
    }
}

fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    let flags = if key_up {
        KEYEVENTF_KEYUP
    } else {
        Default::default()
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn send_vk(vk: VIRTUAL_KEY) {
    let inputs = [key_input(vk, false), key_input(vk, true)];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_vk_combo(keys: &[VIRTUAL_KEY]) {
    let mut inputs = Vec::with_capacity(keys.len() * 2);
    for &vk in keys {
        inputs.push(key_input(vk, false));
    }
    for &vk in keys.iter().rev() {
        inputs.push(key_input(vk, true));
    }
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_fx506hf_wmi_events_cleanly() {
        assert_eq!(decode_wmi_event(174), WmiDispatch::CyclePerfMode);
        assert_eq!(decode_wmi_event(178), WmiDispatch::CycleKbMode);
        assert_eq!(decode_wmi_event(196), WmiDispatch::KbBrightnessStep(-1));
        assert_eq!(decode_wmi_event(197), WmiDispatch::KbBrightnessStep(1));
        assert_eq!(decode_wmi_event(181), WmiDispatch::KeyBind("fne"));
        assert_eq!(decode_wmi_event(56), WmiDispatch::KeyBind("m1"));
        assert_eq!(decode_wmi_event(9999), WmiDispatch::Ignored);
    }

    #[test]
    fn key_action_round_trips_strings() {
        for action in KeyAction::ALL {
            assert_eq!(KeyAction::from_config_str(action.as_str()), action);
        }
        assert_eq!(KeyAction::from_config_str("unknown"), KeyAction::None);
    }
}
