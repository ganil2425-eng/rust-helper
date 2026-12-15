use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{INFINITE, SetEvent, WaitForSingleObject};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetMessageW, GetWindowLongPtrW, HTCAPTION, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW,
    MB_ICONWARNING, MB_OK, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SPI_GETWORKAREA, SW_HIDE, SW_SHOW, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, SystemParametersInfoW, TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_HOTKEY, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCLBUTTONDOWN, WM_PAINT,
    WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::acpi::AcpiBackend;
use crate::acpi::constants::{FX506HF_FAN_MAX_CPU, FX506HF_FAN_MAX_GPU};
use crate::acpi::wmi_events::WmiEventWatcher;
use crate::config::AppConfig;
use crate::features::gpu::{self, GpuMode};
use crate::features::keyboard::{AuraMode, AuraSpeed, KeyboardIdleTracker};
use crate::features::nvidia::NvmlBackend;
use crate::features::sensors::{self, CpuUsageTracker, SensorSnapshot};
use crate::features::{battery, clamshell, display, modes};
use crate::input::{self, InputOutcome, KeyAction, WmiDispatch};
use crate::log;
use crate::platform::power_events::{
    PowerEvent, PowerSource, PowerWatcher, decode_power_broadcast,
};
use crate::platform::startup;
use crate::platform::win32::{self, SingleInstanceGuard};
use crate::ui::color_picker;
use crate::ui::d2d::{
    AnimationEngine, D2dShared, HwndCanvas, draw_round_rect, draw_text, fill_round_rect,
};
use crate::ui::extra_window::ExtraWindow;
use crate::ui::overlay::HardwareOverlay;
use crate::ui::overlay_config::OverlayConfigWindow;
use crate::ui::power_window::{PowerWindow, WM_APP_SYNC_FROM_CHILD};
use crate::ui::theme::{current_theme, rgba, with_alpha};
use crate::ui::toast::ToastWindow;
use crate::ui::tray::{
    MENU_BALANCED, MENU_GPU_ECO, MENU_GPU_STANDARD, MENU_OPEN, MENU_QUIT, MENU_SHOW_USAGE,
    MENU_SILENT, MENU_TURBO, TrayController, WM_APP_TRAY,
};
use crate::ui::widgets::{ActionId, ButtonItem, RectF, SliderItem, draw_button, draw_slider};
use crate::worker::{HardwareWorker, HwCommand};

pub const WM_APP_WMI_EVENT: u32 = WM_APP + 10;
const WM_APP_QUIT: u32 = WM_APP + 11;
const WM_APP_SHOW_POPUP: u32 = WM_APP + 12;

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const WM_ENDSESSION_MSG: u32 = 0x0016;
const WM_CAPTURECHANGED_MSG: u32 = 0x0215;
const IDT_SENSOR: usize = 101;
const IDT_ANIM: usize = 102;
const IDT_IDLE: usize = 103;

const CARD_DIP_W: f32 = 420.0;
const CARD_DIP_H: f32 = 578.0;
const DROP_ROW_H: f32 = 24.0;
const BATTERY_STEPS: [i64; 6] = [60, 65, 70, 75, 80, 100];
const KB_BRIGHT_STEPS: [i64; 4] = [0, 1, 2, 3];

#[derive(Clone, Copy, PartialEq, Eq)]
enum KbDropdownKind {
    Mode,
    Speed,
}

struct KbDropdown {
    kind: KbDropdownKind,
    rect: RectF,
    items: Vec<(String, bool)>,
}

const AURA_MODES_ORDERED: [AuraMode; 5] = [
    AuraMode::Static,
    AuraMode::Breathe,
    AuraMode::ColorCycle,
    AuraMode::Rainbow,
    AuraMode::Strobe,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub fn compute_popup_origin(work: RectI, width: i32, height: i32, margin: i32) -> (i32, i32) {
    let x = (work.right - width - margin).max(work.left + margin);
    let y = (work.bottom - height - margin).max(work.top + margin);
    (x, y)
}

struct MainState {
    hwnd: HWND,
    shared: Rc<D2dShared>,
    canvas: HwndCanvas,
    anim: AnimationEngine,
    tray: Option<TrayController>,
    toast: Option<ToastWindow>,
    power_win: Option<Rc<PowerWindow>>,
    extra_win: Option<Rc<ExtraWindow>>,
    overlay_cfg_win: Option<Rc<OverlayConfigWindow>>,
    overlay: Option<Rc<HardwareOverlay>>,
    power_watcher: Option<PowerWatcher>,
    _wmi_watcher: Option<WmiEventWatcher>,
    idle_tracker: KeyboardIdleTracker,
    acpi: Arc<dyn AcpiBackend>,
    nvml: Arc<dyn NvmlBackend>,
    worker: HardwareWorker,
    cpu_tracker: CpuUsageTracker,
    sensors: Option<SensorSnapshot>,
    visible: bool,
    last_shown_ms: u64,
    last_lost_focus_ms: u64,
    last_tray_hover_ms: u64,
    hovered: Option<ActionId>,
    hovered_kb_drop: Option<usize>,
    kb_dropdown: Option<KbDropdown>,
    hover_slider: bool,
    dragging_battery: bool,
    dragging_kb: bool,
    tracking_mouse: bool,
    perf_mode: i32,
    gpu_mode: GpuMode,
    gpu_auto: bool,
    screen_auto: bool,
    screen_hz: u32,
    max_hz: u32,
    kb_mode: AuraMode,
    kb_speed: i64,
    kb_brightness: u8,
    kb_color: u32,
    charge_limit: i64,
    charge_full: bool,
    startup_enabled: bool,
    fn_lock: bool,
    show_usage: bool,
    topmost: bool,
    modal_open: bool,
    buttons: Vec<ButtonItem>,
    kb_slider: SliderItem,
    battery_slider: SliderItem,
    header_rect: RectF,
    cards: Vec<(RectF, String, String)>,
}

impl MainState {
    fn sync_from_hardware_and_config(&mut self) {
        let gpu_mode = gpu::read_gpu_mode(self.acpi.as_ref());
        let panel = display::find_laptop_screen();
        let max_hz = display::get_max_refresh_rate(panel.as_deref()).unwrap_or(144);
        let screen_hz = display::get_refresh_rate(panel.as_deref()).unwrap_or(max_hz);
        let startup_enabled = startup::is_scheduled();

        if let Ok(cfg) = AppConfig::global().lock() {
            self.perf_mode = cfg.get_i64("performance_mode", 0) as i32;
            self.gpu_auto = cfg.get_bool("gpu_auto");
            self.screen_auto = cfg.get_bool("screen_auto");
            self.kb_mode = AuraMode::from_i64(cfg.get_i64("aura_mode", 0));
            self.kb_speed = cfg.get_i64("aura_speed", 1).clamp(0, 2);
            self.kb_brightness = cfg.get_i64("keyboard_brightness", 3).clamp(0, 3) as u8;
            self.kb_color = cfg.get_i64("aura_color", 0x00FF_FFFF) as u32;
            self.charge_limit = cfg.get_i64("charge_limit", 80);
            self.charge_full = cfg.get_bool("charge_full");
            self.fn_lock = cfg.get_bool("fn_lock");
            self.show_usage = cfg.get_i64("show_usage", 1) != 0;
            self.topmost = cfg.get_bool("topmost");
        }
        self.gpu_mode = gpu_mode;
        self.screen_hz = screen_hz;
        self.max_hz = max_hz;
        self.startup_enabled = startup_enabled;
        self.refresh_sensors();
        self.rebuild_layout();
    }

    fn sync_idle_timer(&self) {
        let active = AppConfig::global()
            .lock()
            .map(|c| {
                c.get_i64("keyboard_timeout", 60) > 0 || c.get_i64("keyboard_ac_timeout", 0) > 0
            })
            .unwrap_or(false);
        unsafe {
            if active {
                let _ = SetTimer(Some(self.hwnd), IDT_IDLE, 1000, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), IDT_IDLE);
            }
        }
    }

    fn refresh_sensors(&mut self) {
        self.sensors = Some(sensors::read_sensors(
            self.acpi.as_ref(),
            self.nvml.as_ref(),
            &mut self.cpu_tracker,
        ));
        let tip = self.format_tray_tooltip();
        if let Some(ref mut tray) = self.tray {
            tray.add_or_update(&tip);
        }
    }

    fn rebuild_layout(&mut self) {
        let theme = current_theme();
        let pad = 12.0;
        let inner_w = CARD_DIP_W - pad * 2.0;
        self.header_rect = RectF::new(0.0, 0.0, CARD_DIP_W, 38.0);
        self.buttons.clear();
        self.cards.clear();

        let (cpu_line, gpu_line, bat_line) = self.format_telemetry_lines();

        // Card 1: Performance Mode
        let c1_y = 42.0;
        let c1_h = 88.0;
        self.cards.push((
            RectF::new(pad, c1_y, inner_w, c1_h),
            "Performance Mode".into(),
            cpu_line,
        ));
        let bw4 = (inner_w - 20.0 - 24.0) / 4.0;
        let b1_y = c1_y + 32.0;
        let power_open = self.power_win.as_ref().is_some_and(|p| p.is_visible());
        let perf_specs = [
            (
                ActionId::PerfSilent,
                "Silent",
                self.perf_mode == 2,
                theme.accent_eco,
            ),
            (
                ActionId::PerfBalanced,
                "Balanced",
                self.perf_mode == 0,
                theme.accent_standard,
            ),
            (
                ActionId::PerfTurbo,
                "Turbo",
                self.perf_mode == 1,
                theme.accent_turbo,
            ),
            (
                ActionId::OpenPower,
                "⚙ Power",
                power_open,
                theme.accent_custom,
            ),
        ];
        for (i, (id, label, active, accent)) in perf_specs.into_iter().enumerate() {
            self.buttons.push(ButtonItem {
                id,
                rect: RectF::new(pad + 10.0 + i as f32 * (bw4 + 8.0), b1_y, bw4, 44.0),
                label: label.into(),
                subtitle: None,
                active,
                accent,
                swatch: None,
            });
        }

        // Card 2: GPU Mode (3 balanced buttons; Stop GPU Apps is in Extra)
        let c2_y = c1_y + c1_h + 10.0;
        let c2_h = 80.0;
        let gpu_title = match (self.gpu_auto, self.gpu_mode) {
            (true, GpuMode::Eco) => "GPU Mode: Optimized (Eco)",
            (true, GpuMode::Standard) => "GPU Mode: Optimized (Std)",
            (false, GpuMode::Eco) => "GPU Mode: Eco",
            (false, GpuMode::Standard) => "GPU Mode: Standard",
        };
        self.cards.push((
            RectF::new(pad, c2_y, inner_w, c2_h),
            gpu_title.into(),
            gpu_line,
        ));
        let bw3_gpu = (inner_w - 20.0 - 16.0) / 3.0;
        let b2_y = c2_y + 32.0;
        let gpu_specs = [
            (
                ActionId::GpuEco,
                "Eco",
                !self.gpu_auto && self.gpu_mode == GpuMode::Eco,
                theme.accent_eco,
            ),
            (
                ActionId::GpuStandard,
                "Standard",
                !self.gpu_auto && self.gpu_mode == GpuMode::Standard,
                theme.accent_standard,
            ),
            (
                ActionId::GpuOptimized,
                "Optimized",
                self.gpu_auto,
                theme.accent_eco,
            ),
        ];
        for (i, (id, label, active, accent)) in gpu_specs.into_iter().enumerate() {
            self.buttons.push(ButtonItem {
                id,
                rect: RectF::new(pad + 10.0 + i as f32 * (bw3_gpu + 8.0), b2_y, bw3_gpu, 36.0),
                label: label.into(),
                subtitle: None,
                active,
                accent,
                swatch: None,
            });
        }

        // Card 3: Laptop Screen
        let c3_y = c2_y + c2_h + 10.0;
        let c3_h = 80.0;
        self.cards.push((
            RectF::new(pad, c3_y, inner_w, c3_h),
            format!("Laptop Screen: {}Hz", self.screen_hz),
            String::new(),
        ));
        let bw3 = (inner_w - 20.0 - 16.0) / 3.0;
        let b3_y = c3_y + 32.0;
        let scr_specs = [
            (ActionId::ScreenAuto, "Auto".into(), self.screen_auto),
            (
                ActionId::Screen60,
                "60Hz".into(),
                !self.screen_auto && self.screen_hz == 60,
            ),
            (
                ActionId::Screen144,
                format!("{}Hz", self.max_hz),
                !self.screen_auto && self.screen_hz >= self.max_hz,
            ),
        ];
        for (i, (id, label, active)) in scr_specs.into_iter().enumerate() {
            self.buttons.push(ButtonItem {
                id,
                rect: RectF::new(pad + 10.0 + i as f32 * (bw3 + 8.0), b3_y, bw3, 36.0),
                label,
                subtitle: None,
                active,
                accent: theme.accent_standard,
                swatch: None,
            });
        }

        // Card 4: Laptop Keyboard (Mode / RGB Picker / Speed / Extra + 0..3 Brightness Slider)
        let c4_y = c3_y + c3_h + 10.0;
        let c4_h = 108.0;
        let bright_label = match self.kb_brightness {
            0 => "Backlight: Off (0/3)",
            1 => "Backlight: Low (1/3)",
            2 => "Backlight: Med (2/3)",
            _ => "Backlight: High (3/3)",
        };
        self.cards.push((
            RectF::new(pad, c4_y, inner_w, c4_h),
            "Laptop Keyboard".into(),
            bright_label.into(),
        ));
        let b4_y = c4_y + 32.0;
        let kb_x = pad + 10.0;
        let swatch = packed_rgb_to_d2d(self.kb_color);
        let kb_w_mode = 104.0;
        let kb_w_color = 94.0;
        let kb_w_speed = 86.0;
        let kb_w_extra = inner_w - 20.0 - kb_w_mode - kb_w_color - kb_w_speed - 24.0;

        self.buttons.push(ButtonItem {
            id: ActionId::KbModeCycle,
            rect: RectF::new(kb_x, b4_y, kb_w_mode, 34.0),
            label: format!("{} ▾", self.kb_mode.name()),
            subtitle: None,
            active: self
                .kb_dropdown
                .as_ref()
                .is_some_and(|d| d.kind == KbDropdownKind::Mode),
            accent: theme.accent_standard,
            swatch: None,
        });
        self.buttons.push(ButtonItem {
            id: ActionId::KbColorPick,
            rect: RectF::new(kb_x + kb_w_mode + 8.0, b4_y, kb_w_color, 34.0),
            label: "Color".into(),
            subtitle: None,
            active: false,
            accent: swatch,
            swatch: Some(swatch),
        });
        self.buttons.push(ButtonItem {
            id: ActionId::KbSpeedCycle,
            rect: RectF::new(kb_x + kb_w_mode + kb_w_color + 16.0, b4_y, kb_w_speed, 34.0),
            label: format!("{} ▾", AuraSpeed::from_i64(self.kb_speed).name()),
            subtitle: None,
            active: self
                .kb_dropdown
                .as_ref()
                .is_some_and(|d| d.kind == KbDropdownKind::Speed),
            accent: theme.accent_standard,
            swatch: None,
        });
        let extra_open = self.extra_win.as_ref().is_some_and(|e| e.is_visible());
        self.buttons.push(ButtonItem {
            id: ActionId::OpenExtra,
            rect: RectF::new(
                kb_x + kb_w_mode + kb_w_color + kb_w_speed + 24.0,
                b4_y,
                kb_w_extra,
                34.0,
            ),
            label: "⚙ Extra".into(),
            subtitle: None,
            active: extra_open,
            accent: theme.accent_custom,
            swatch: None,
        });

        self.kb_slider = SliderItem {
            rect: RectF::new(kb_x, c4_y + 72.0, inner_w - 20.0, 28.0),
            min: 0,
            max: 3,
            value: i64::from(self.kb_brightness),
            steps: &KB_BRIGHT_STEPS,
            accent: theme.accent_standard,
        };

        // Card 5: Battery Charge Limit
        let c5_y = c4_y + c4_h + 10.0;
        let c5_h = 84.0;
        let shown_limit = if self.charge_full {
            100
        } else {
            self.charge_limit
        };
        self.cards.push((
            RectF::new(pad, c5_y, inner_w, c5_h),
            format!("Battery Charge Limit: {shown_limit}%"),
            bat_line,
        ));
        let slider_w = inner_w - 20.0 - 92.0;
        self.battery_slider = SliderItem {
            rect: RectF::new(pad + 10.0, c5_y + 38.0, slider_w, 32.0),
            min: 60,
            max: 100,
            value: shown_limit,
            steps: &BATTERY_STEPS,
            accent: theme.accent_standard,
        };
        self.buttons.push(ButtonItem {
            id: ActionId::BatteryFullOnce,
            rect: RectF::new(pad + 10.0 + slider_w + 8.0, c5_y + 36.0, 84.0, 32.0),
            label: if self.charge_full {
                "100% On"
            } else {
                "100% Once"
            }
            .into(),
            subtitle: None,
            active: self.charge_full,
            accent: theme.accent_eco,
            swatch: None,
        });

        // Close button + Footer row (NO Updates button per user preference)
        self.buttons.push(ButtonItem {
            id: ActionId::CloseWindow,
            rect: RectF::new(CARD_DIP_W - 36.0, 6.0, 26.0, 26.0),
            label: "×".into(),
            subtitle: None,
            active: false,
            accent: theme.accent_turbo,
            swatch: None,
        });

        let foot_y = c5_y + c5_h + 12.0;
        self.buttons.push(ButtonItem {
            id: ActionId::ToggleStartup,
            rect: RectF::new(pad, foot_y, 122.0, 30.0),
            label: if self.startup_enabled {
                "✓ Run on Startup"
            } else {
                "Run on Startup"
            }
            .into(),
            subtitle: None,
            active: self.startup_enabled,
            accent: theme.accent_standard,
            swatch: None,
        });
        let overlay_active = self.overlay.as_ref().is_some_and(|o| o.is_visible());
        let overlay_cfg_open = self
            .overlay_cfg_win
            .as_ref()
            .is_some_and(|c| c.is_visible());
        self.buttons.push(ButtonItem {
            id: ActionId::OpenOverlay,
            rect: RectF::new(pad + 128.0, foot_y, 82.0, 30.0),
            label: if overlay_active {
                "✓ Overlay"
            } else {
                "⚙ Overlay"
            }
            .into(),
            subtitle: None,
            active: overlay_active || overlay_cfg_open,
            accent: theme.accent_custom,
            swatch: None,
        });
        self.buttons.push(ButtonItem {
            id: ActionId::ToggleFnLock,
            rect: RectF::new(pad + 216.0, foot_y, 82.0, 30.0),
            label: if self.fn_lock {
                "✓ FN-Lock"
            } else {
                "FN-Lock"
            }
            .into(),
            subtitle: None,
            active: self.fn_lock,
            accent: theme.accent_standard,
            swatch: None,
        });
        self.buttons.push(ButtonItem {
            id: ActionId::QuitApp,
            rect: RectF::new(CARD_DIP_W - pad - 68.0, foot_y, 68.0, 30.0),
            label: "Quit".into(),
            subtitle: None,
            active: false,
            accent: theme.accent_turbo,
            swatch: None,
        });
    }

    fn format_telemetry_lines(&self) -> (String, String, String) {
        let Some(ref s) = self.sensors else {
            return ("CPU: --".into(), "GPU: --".into(), String::new());
        };
        let cpu_pct = if self.show_usage {
            s.cpu_usage_pct
                .map(|p| format!("{p}% · "))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let cpu_t = s
            .cpu_temp_c
            .map(|c| format!("{:.0}°C", c))
            .unwrap_or_else(|| "--".into());
        let cpu_f = sensors::format_fan_speed(s.cpu_fan_raw, FX506HF_FAN_MAX_CPU, true)
            .unwrap_or_else(|| "0 RPM".into());
        let cpu_line = format!("CPU {cpu_pct}{cpu_t} · {cpu_f}");

        let gpu_line = if s.gpu.asleep {
            match sensors::format_fan_speed(s.gpu_fan_raw, FX506HF_FAN_MAX_GPU, true) {
                Some(gf) => format!("GPU: Asleep · {gf}"),
                None => "GPU: Asleep".into(),
            }
        } else {
            let gp = if self.show_usage {
                s.gpu
                    .gpu_util_pct
                    .map(|p| format!("{p}% · "))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let gt = s
                .gpu
                .temp_c
                .map(|c| format!("{c}°C"))
                .unwrap_or_else(|| "--".into());
            let gf = sensors::format_fan_speed(s.gpu_fan_raw, FX506HF_FAN_MAX_GPU, true)
                .unwrap_or_else(|| "0 RPM".into());
            format!("GPU {gp}{gt} · {gf}")
        };

        let bat_pct = s
            .battery
            .percent
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "--".into());
        let src = if s.battery.ac_online { "AC" } else { "Bat" };
        let rate = s
            .battery
            .discharge_watts_x100
            .filter(|&w| w != 0)
            .map(|w| {
                let watts = w as f32 / 100.0;
                if watts > 0.0 {
                    format!(" · +{watts:.1}W")
                } else {
                    format!(" · {watts:.1}W")
                }
            })
            .unwrap_or_default();
        let bat_line = format!("{bat_pct} ({src}){rate}");

        (cpu_line, gpu_line, bat_line)
    }

    fn format_tray_tooltip(&self) -> String {
        let Some(ref s) = self.sensors else {
            return "Rust Helper — FX506HF".into();
        };
        let cpu_pct = if self.show_usage {
            s.cpu_usage_pct
                .map(|p| format!("{p}% "))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let cpu_t = s
            .cpu_temp_c
            .map(|c| format!("{:.0}°C ", c))
            .unwrap_or_default();
        let cpu_f = sensors::format_fan_speed(s.cpu_fan_raw, FX506HF_FAN_MAX_CPU, true)
            .map(|f| format!("Fan: {f}"))
            .unwrap_or_default();

        let gpu_part = if s.gpu.asleep {
            let gf = sensors::format_fan_speed(s.gpu_fan_raw, FX506HF_FAN_MAX_GPU, true)
                .map(|f| format!(" · Fan: {f}"))
                .unwrap_or_default();
            format!("GPU Asleep{gf}")
        } else {
            let gp = if self.show_usage {
                s.gpu
                    .gpu_util_pct
                    .map(|p| format!("{p}% "))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let gt = s.gpu.temp_c.map(|c| format!("{c}°C ")).unwrap_or_default();
            let gf = sensors::format_fan_speed(s.gpu_fan_raw, FX506HF_FAN_MAX_GPU, true)
                .map(|f| format!("Fan: {f}"))
                .unwrap_or_default();
            format!("GPU {gp}{gt}{gf}")
        };

        let bat_part = match s.battery.discharge_watts_x100 {
            Some(w) if w > 0 => format!("Charging: {:.1}W", w as f32 / 100.0),
            Some(w) if w < 0 => format!("Discharging: {:.1}W", (-w) as f32 / 100.0),
            _ => s
                .battery
                .percent
                .map(|p| format!("Battery: {p}%"))
                .unwrap_or_default(),
        };

        if bat_part.is_empty() {
            format!("CPU {cpu_pct}{cpu_t}{cpu_f}\n{gpu_part}")
        } else {
            format!("CPU {cpu_pct}{cpu_t}{cpu_f}\n{gpu_part}\n{bat_part}")
        }
    }

    fn dpi_scale(&self) -> f32 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }

    fn kick_anim(&mut self) {
        unsafe {
            let _ = SetTimer(Some(self.hwnd), IDT_ANIM, 16, None);
        }
    }

    fn execute_action(&mut self, action: ActionId) {
        let now = unsafe { GetTickCount64() };
        match action {
            ActionId::CloseWindow => {}
            ActionId::QuitApp => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_APP_QUIT, WPARAM(0), LPARAM(0));
            },
            ActionId::PerfSilent => self.set_perf_mode(2, now),
            ActionId::PerfBalanced => self.set_perf_mode(0, now),
            ActionId::PerfTurbo => self.set_perf_mode(1, now),
            ActionId::OpenPower => {}
            ActionId::GpuEco => self.set_gpu_mode(GpuMode::Eco, false),
            ActionId::GpuStandard => self.set_gpu_mode(GpuMode::Standard, false),
            ActionId::GpuOptimized => {
                let target = gpu::auto_gpu_target(battery::is_ac_online());
                self.set_gpu_mode(target, true);
            }
            ActionId::StopGpuApps => {
                self.worker.send(HwCommand::StopGpuApps);
                if let Some(ref t) = self.toast {
                    t.show("Stopping GPU Apps", 2);
                }
            }
            ActionId::ScreenAuto => {
                self.screen_auto = true;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64("screen_auto", 1);
                    let _ = cfg.flush();
                }
                self.worker.send(HwCommand::AutoScreen);
                self.screen_hz = if battery::is_ac_online() {
                    self.max_hz
                } else {
                    60
                };
                if let Some(ref t) = self.toast {
                    t.show(&format!("Screen Auto ({}Hz)", self.screen_hz), 1);
                }
            }
            ActionId::Screen60 => self.set_screen_hz(60),
            ActionId::Screen144 => self.set_screen_hz(self.max_hz),
            ActionId::KbModeCycle => self.toggle_kb_dropdown(KbDropdownKind::Mode),
            ActionId::KbSpeedCycle => self.toggle_kb_dropdown(KbDropdownKind::Speed),
            ActionId::KbColorPick | ActionId::OpenExtra => {}
            ActionId::BatteryFullOnce => {
                self.charge_full = !self.charge_full;
                self.worker.send(HwCommand::ToggleChargeFull);
                let target = if self.charge_full {
                    100
                } else {
                    self.charge_limit
                };
                self.anim.start(
                    "bat_slider",
                    self.battery_slider.value as f32,
                    target as f32,
                    160,
                    now,
                );
                self.kick_anim();
            }
            ActionId::ToggleStartup => {
                let next = !self.startup_enabled;
                if startup::set_scheduled(next) {
                    self.startup_enabled = startup::is_scheduled();
                    if let Some(ref t) = self.toast {
                        t.show(
                            if self.startup_enabled {
                                "Run on Startup: On"
                            } else {
                                "Run on Startup: Off"
                            },
                            if self.startup_enabled { 0 } else { 1 },
                        );
                    }
                } else if let Some(ref t) = self.toast {
                    t.show("Startup update failed", 2);
                }
            }
            ActionId::ToggleFnLock => {
                self.fn_lock = !self.fn_lock;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64("fn_lock", i64::from(self.fn_lock));
                    let _ = cfg.flush();
                }
                input::sync_hotkeys(self.hwnd);
                if let Some(ref t) = self.toast {
                    t.show(
                        if self.fn_lock {
                            "FN-Lock: On"
                        } else {
                            "FN-Lock: Off"
                        },
                        if self.fn_lock { 0 } else { 1 },
                    );
                }
            }
            ActionId::OpenOverlay => {}
        }
        self.rebuild_layout();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn cycle_kb_mode(&mut self) {
        let next = match self.kb_mode {
            AuraMode::Static => AuraMode::Breathe,
            AuraMode::Breathe => AuraMode::ColorCycle,
            AuraMode::ColorCycle => AuraMode::Rainbow,
            AuraMode::Rainbow => AuraMode::Strobe,
            AuraMode::Strobe => AuraMode::Static,
        };
        self.set_kb_mode(next);
    }

    fn set_kb_mode(&mut self, mode: AuraMode) {
        self.kb_mode = mode;
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("aura_mode", i64::from(mode as u8));
            let _ = cfg.flush();
        }
        self.worker.send(HwCommand::ApplyTufRgb);
        if let Some(ref t) = self.toast {
            t.show(mode.name(), 1);
        }
    }

    fn set_kb_speed(&mut self, speed: i64) {
        let clamped = speed.clamp(0, 2);
        self.kb_speed = clamped;
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("aura_speed", clamped);
            let _ = cfg.flush();
        }
        self.worker.send(HwCommand::ApplyTufRgb);
        if let Some(ref t) = self.toast {
            t.show(
                &format!("Speed: {}", AuraSpeed::from_i64(clamped).name()),
                1,
            );
        }
    }

    fn toggle_kb_dropdown(&mut self, kind: KbDropdownKind) {
        if self.kb_dropdown.as_ref().is_some_and(|d| d.kind == kind) {
            self.kb_dropdown = None;
            return;
        }
        let target_action = match kind {
            KbDropdownKind::Mode => ActionId::KbModeCycle,
            KbDropdownKind::Speed => ActionId::KbSpeedCycle,
        };
        let Some(btn_rc) = self
            .buttons
            .iter()
            .find(|b| b.id == target_action)
            .map(|b| b.rect)
        else {
            return;
        };
        let items: Vec<(String, bool)> = match kind {
            KbDropdownKind::Mode => AURA_MODES_ORDERED
                .iter()
                .map(|&m| (m.name().into(), self.kb_mode == m))
                .collect(),
            KbDropdownKind::Speed => (0..=2)
                .map(|s| (AuraSpeed::from_i64(s).name().into(), self.kb_speed == s))
                .collect(),
        };
        let drop_h = (items.len() as f32) * DROP_ROW_H + 8.0;
        let drop_w = btn_rc.width().max(114.0);
        let top = (btn_rc.bottom + 2.0).min(CARD_DIP_H - drop_h - 8.0);
        let left = btn_rc.left.min(CARD_DIP_W - drop_w - 12.0);
        self.hovered_kb_drop = None;
        self.kb_dropdown = Some(KbDropdown {
            kind,
            rect: RectF::new(left, top, drop_w, drop_h),
            items,
        });
    }

    fn apply_kb_dropdown_choice(&mut self, kind: KbDropdownKind, idx: usize) {
        match kind {
            KbDropdownKind::Mode => {
                if let Some(&m) = AURA_MODES_ORDERED.get(idx) {
                    self.set_kb_mode(m);
                }
            }
            KbDropdownKind::Speed => {
                self.set_kb_speed(idx as i64);
            }
        }
        self.kb_dropdown = None;
        self.hovered_kb_drop = None;
        self.rebuild_layout();
    }

    fn cycle_perf_mode(&mut self, now: u64) {
        let next = match self.perf_mode {
            0 => 1,
            1 => 2,
            _ => 0,
        };
        self.set_perf_mode(next, now);
    }

    fn step_kb_brightness(&mut self, delta: i8, now: u64) {
        let next = (self.kb_brightness as i8 + delta).clamp(0, 3) as u8;
        self.kb_brightness = next;
        self.kb_slider.value = i64::from(next);
        self.anim
            .start("kb_slider", f32::from(next), f32::from(next), 0, now);
        self.worker
            .send(HwCommand::SetTufBrightness { level: next });
        let label = match next {
            0 => "Keyboard Off (0/3)",
            1 => "Keyboard Low (1/3)",
            2 => "Keyboard Med (2/3)",
            _ => "Keyboard High (3/3)",
        };
        if let Some(ref t) = self.toast {
            t.show(label, 1);
        }
    }

    fn set_perf_mode(&mut self, mode: i32, _now: u64) {
        self.perf_mode = mode;
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("performance_mode", i64::from(mode));
            let _ = cfg.flush();
        }
        let _ = self.worker.send_mode(mode);
        let accent = match mode {
            1 => 2,
            2 => 0,
            _ => 1,
        };
        if let Some(ref t) = self.toast {
            t.show(modes::mode_name(mode), accent);
        }
        if let Some(ref pw) = self.power_win {
            pw.refresh_profile(mode);
        }
    }

    fn set_gpu_mode(&mut self, mode: GpuMode, auto: bool) {
        self.gpu_mode = mode;
        self.gpu_auto = auto;
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("gpu_auto", i64::from(auto));
            let _ = cfg.flush();
        }
        self.worker.send(HwCommand::SetGpuMode { mode });
        let (label, accent) = match (auto, mode) {
            (true, GpuMode::Eco) => ("Optimized (Eco)", 0),
            (true, GpuMode::Standard) => ("Optimized (Standard)", 1),
            (false, GpuMode::Eco) => ("GPU Eco", 0),
            (false, GpuMode::Standard) => ("GPU Standard", 1),
        };
        if let Some(ref t) = self.toast {
            t.show(label, accent);
        }
    }

    fn set_screen_hz(&mut self, hz: u32) {
        self.screen_auto = false;
        self.screen_hz = hz;
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("screen_auto", 0);
            let _ = cfg.flush();
        }
        self.worker.send(HwCommand::SetRefreshRate { hz });
        if let Some(ref t) = self.toast {
            t.show(&format!("Display {hz}Hz"), 1);
        }
    }
}

fn packed_rgb_to_d2d(packed: u32) -> D2D1_COLOR_F {
    rgba(
        ((packed >> 16) & 0xFF) as u8,
        ((packed >> 8) & 0xFF) as u8,
        (packed & 0xFF) as u8,
        1.0,
    )
}

pub fn run_gui(
    guard: SingleInstanceGuard,
    acpi: Arc<dyn AcpiBackend>,
    nvml: Arc<dyn NvmlBackend>,
    worker: HardwareWorker,
    start_minimized: bool,
) {
    let shared = match D2dShared::new() {
        Ok(s) => Rc::new(s),
        Err(err) => {
            let msg = format!("Direct2D/DirectWrite init failed: {err}");
            log::write_line(&msg);
            let wide = win32::to_wide_null(&msg);
            unsafe {
                let _ = MessageBoxW(
                    None,
                    windows::core::PCWSTR(wide.as_ptr()),
                    w!("Rust Helper Error"),
                    MB_OK | MB_ICONWARNING,
                );
            }
            return;
        }
    };
    let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
        log::write_line("GetModuleHandleW failed");
        return;
    };
    let class_name = w!("RustHelperMainClass");
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(main_wndproc),
        hInstance: hinst.into(),
        hCursor: arrow,
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&raw const wc) };

    let toast = ToastWindow::create(Rc::clone(&shared));
    let state = Rc::new(RefCell::new(MainState {
        hwnd: HWND::default(),
        shared,
        canvas: HwndCanvas::new(),
        anim: AnimationEngine::new(),
        tray: None,
        toast,
        power_win: None,
        extra_win: None,
        overlay_cfg_win: None,
        overlay: None,
        power_watcher: None,
        _wmi_watcher: None,
        idle_tracker: KeyboardIdleTracker::new(),
        acpi,
        nvml,
        worker,
        cpu_tracker: CpuUsageTracker::new(),
        sensors: None,
        visible: false,
        last_shown_ms: 0,
        last_lost_focus_ms: 0,
        last_tray_hover_ms: 0,
        hovered: None,
        hovered_kb_drop: None,
        kb_dropdown: None,
        hover_slider: false,
        dragging_battery: false,
        dragging_kb: false,
        tracking_mouse: false,
        perf_mode: 0,
        gpu_mode: GpuMode::Standard,
        gpu_auto: true,
        screen_auto: true,
        screen_hz: 144,
        max_hz: 144,
        kb_mode: AuraMode::Static,
        kb_speed: 1,
        kb_brightness: 3,
        kb_color: 0x00FF_FFFF,
        charge_limit: 80,
        charge_full: false,
        startup_enabled: false,
        fn_lock: false,
        show_usage: true,
        topmost: false,
        modal_open: false,
        buttons: Vec::new(),
        kb_slider: SliderItem {
            rect: RectF::new(0.0, 0.0, 100.0, 20.0),
            min: 0,
            max: 3,
            value: 3,
            steps: &KB_BRIGHT_STEPS,
            accent: rgba(22, 150, 242, 1.0),
        },
        battery_slider: SliderItem {
            rect: RectF::new(0.0, 0.0, 100.0, 20.0),
            min: 60,
            max: 100,
            value: 80,
            steps: &BATTERY_STEPS,
            accent: rgba(22, 150, 242, 1.0),
        },
        header_rect: RectF::new(0.0, 0.0, CARD_DIP_W, 38.0),
        cards: Vec::new(),
    }));

    let raw_ptr = Rc::into_raw(Rc::clone(&state));
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("Rust Helper"),
            WS_POPUP,
            0,
            0,
            420,
            578,
            None,
            None,
            Some(hinst.into()),
            Some(raw_ptr.cast()),
        )
    } {
        Ok(hwnd) => hwnd,
        Err(err) => {
            log::write_line(&format!("CreateWindowExW failed: {err}"));
            unsafe {
                drop(Rc::from_raw(raw_ptr));
            }
            return;
        }
    };

    {
        let mut st = state.borrow_mut();
        st.hwnd = hwnd;
        st.tray = Some(TrayController::new(hwnd));
        st.power_watcher = Some(PowerWatcher::register(hwnd));
        apply_dwm_style(hwnd, current_theme().dark);
        st.sync_from_hardware_and_config();
        let shared_c = Rc::clone(&st.shared);
        let max_hz = st.max_hz;
        st.power_win =
            PowerWindow::create(hwnd, Rc::clone(&shared_c), &st.worker, max_hz).map(Rc::new);
        st.extra_win = ExtraWindow::create(hwnd, Rc::clone(&shared_c), &st.worker).map(Rc::new);
        let ov = HardwareOverlay::create(
            Rc::clone(&shared_c),
            Arc::clone(&st.acpi),
            Arc::clone(&st.nvml),
        )
        .map(Rc::new);
        if let Some(ref ov_rc) = ov {
            ov_rc.set_notify_hwnd(hwnd);
            st.overlay_cfg_win =
                OverlayConfigWindow::create(hwnd, shared_c, Rc::clone(ov_rc)).map(Rc::new);
        }
        st.overlay = ov;
        st._wmi_watcher = Some(WmiEventWatcher::spawn_to_hwnd(hwnd, WM_APP_WMI_EVENT));
        st.sync_idle_timer();
    }
    input::sync_hotkeys(hwnd);
    if !start_minimized {
        show_popup(&state);
    }
    if AppConfig::global()
        .lock()
        .map(|c| c.get_bool("overlay_enabled"))
        .unwrap_or(false)
        && let Some(ov) = state.borrow().overlay.clone()
    {
        ov.show();
    }

    // Apply initial startup hardware policies cleanly without blocking UI startup
    {
        let st = state.borrow();
        let _ = st.worker.send_mode(st.perf_mode);
        st.worker.send(HwCommand::SetBatteryLimit {
            limit: st.charge_limit,
        });
        if st.screen_auto {
            st.worker.send(HwCommand::AutoScreen);
        }
        if st.gpu_auto {
            st.worker.send(HwCommand::AutoGpuMode);
        }
        st.worker.send(HwCommand::SetTufBrightness {
            level: st.kb_brightness,
        });
        st.worker.send(HwCommand::ApplyTufRgb);
        st.worker.send(HwCommand::ApplyTufPowerFlags);
        clamshell::update_lid_action_if_enabled();
    }
    if start_minimized {
        win32::trim_working_set();
    }

    let show_stop = Arc::new(AtomicBool::new(false));
    let show_waiter = if guard.show_event.is_valid() {
        let evt_raw = guard.show_event.0.0 as usize;
        let hwnd_raw = hwnd.0 as usize;
        let stop = Arc::clone(&show_stop);
        std::thread::Builder::new()
            .name("show-waiter".into())
            .spawn(move || {
                let evt = HANDLE(evt_raw as *mut core::ffi::c_void);
                let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                loop {
                    let _ = unsafe { WaitForSingleObject(evt, INFINITE) };
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    unsafe {
                        let _ = PostMessageW(Some(target), WM_APP_SHOW_POPUP, WPARAM(0), LPARAM(0));
                    }
                }
            })
            .ok()
    } else {
        None
    };

    let mut msg = Default::default();
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
    }

    show_stop.store(true, Ordering::Release);
    if guard.show_event.is_valid() {
        unsafe {
            let _ = SetEvent(guard.show_event.0);
        }
    }
    if let Some(h) = show_waiter {
        let _ = h.join();
    }
}

fn show_popup(state: &RefCell<MainState>) {
    let (hwnd, x, y, px_w, px_h) = {
        let mut st = state.borrow_mut();
        st.sync_from_hardware_and_config();
        let scale = st.dpi_scale();
        let px_w = (CARD_DIP_W * scale).round() as i32;
        let px_h = (CARD_DIP_H * scale).round() as i32;

        let mut work = RECT::default();
        let _ = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&raw mut work).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        let (x, y) = compute_popup_origin(
            RectI {
                left: work.left,
                top: work.top,
                right: work.right,
                bottom: work.bottom,
            },
            px_w,
            px_h,
            (12.0 * scale).round() as i32,
        );

        let now = unsafe { GetTickCount64() };
        st.visible = true;
        st.last_shown_ms = now;
        let bat_val = st.battery_slider.value as f32;
        st.anim.start("bat_slider", bat_val, bat_val, 0, now);
        let kb_val = st.kb_slider.value as f32;
        st.anim.start("kb_slider", kb_val, kb_val, 0, now);
        (st.hwnd, x, y, px_w, px_h)
    };

    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, px_w, px_h, SWP_NOZORDER);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetTimer(Some(hwnd), IDT_SENSOR, 1000, None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn hide_popup(state: &RefCell<MainState>) {
    let (hwnd, pwin, ewin, ocfg) = {
        let mut st = state.borrow_mut();
        let pw = st.power_win.clone();
        let ew = st.extra_win.clone();
        let oc = st.overlay_cfg_win.clone();
        if !st.visible {
            return;
        }
        st.visible = false;
        st.dragging_battery = false;
        st.dragging_kb = false;
        st.hover_slider = false;
        st.hovered = None;
        st.kb_dropdown = None;
        st.hovered_kb_drop = None;
        st.canvas.drop_target();
        (st.hwnd, pw, ew, oc)
    };

    if let Some(pw) = pwin {
        pw.hide();
    }
    if let Some(ew) = ewin {
        ew.hide();
    }
    if let Some(oc) = ocfg {
        oc.hide();
    }
    unsafe {
        let _ = KillTimer(Some(hwnd), IDT_SENSOR);
        let _ = KillTimer(Some(hwnd), IDT_ANIM);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    win32::trim_working_set();
}

fn toggle_power_window(state: &RefCell<MainState>) {
    let (hwnd, mode, pwin, ewin, ocfg) = {
        let st = state.borrow();
        (
            st.hwnd,
            st.perf_mode,
            st.power_win.clone(),
            st.extra_win.clone(),
            st.overlay_cfg_win.clone(),
        )
    };
    if let Some(ew) = ewin {
        ew.hide();
    }
    if let Some(oc) = ocfg {
        oc.hide();
    }
    if let Some(pw) = pwin {
        pw.toggle(hwnd, mode);
    }
    let mut st = state.borrow_mut();
    st.rebuild_layout();
    if let Some(ref ocfg) = st.overlay_cfg_win {
        ocfg.sync_and_redraw();
    }
    if st.visible {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn toggle_extra_window(state: &RefCell<MainState>) {
    let (hwnd, pwin, ewin, ocfg) = {
        let st = state.borrow();
        (
            st.hwnd,
            st.power_win.clone(),
            st.extra_win.clone(),
            st.overlay_cfg_win.clone(),
        )
    };
    if let Some(pw) = pwin {
        pw.hide();
    }
    if let Some(oc) = ocfg {
        oc.hide();
    }
    if let Some(ew) = ewin {
        ew.toggle(hwnd);
    }
    let mut st = state.borrow_mut();
    st.rebuild_layout();
    if let Some(ref ocfg) = st.overlay_cfg_win {
        ocfg.sync_and_redraw();
    }
    if st.visible {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn toggle_overlay_config(state: &RefCell<MainState>) {
    let (hwnd, pwin, ewin, ocfg) = {
        let st = state.borrow();
        (
            st.hwnd,
            st.power_win.clone(),
            st.extra_win.clone(),
            st.overlay_cfg_win.clone(),
        )
    };
    if let Some(pw) = pwin {
        pw.hide();
    }
    if let Some(ew) = ewin {
        ew.hide();
    }
    if let Some(oc) = ocfg {
        oc.toggle(hwnd);
    }
    let mut st = state.borrow_mut();
    st.rebuild_layout();
    if let Some(ref ocfg) = st.overlay_cfg_win {
        ocfg.sync_and_redraw();
    }
    if st.visible {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn toggle_overlay(state: &RefCell<MainState>) {
    let ov = state.borrow().overlay.clone();
    let Some(ov) = ov else {
        return;
    };
    let active = ov.toggle();
    if let Ok(mut cfg) = AppConfig::global().lock() {
        cfg.set_i64("overlay_enabled", i64::from(active));
        let _ = cfg.flush();
    }
    let mut st = state.borrow_mut();
    st.rebuild_layout();
    if let Some(ref ocfg) = st.overlay_cfg_win {
        ocfg.sync_and_redraw();
    }
    if let Some(ref t) = st.toast {
        t.show(
            if active {
                "Overlay On (Ctrl+Shift+Drag)"
            } else {
                "Overlay Off"
            },
            if active { 0 } else { 1 },
        );
    }
    if st.visible {
        let hwnd = st.hwnd;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn handle_input_outcome(state: &RefCell<MainState>, outcome: InputOutcome) {
    match outcome {
        InputOutcome::None => {}
        InputOutcome::ToggleApp => {
            let visible = state.borrow().visible;
            if visible {
                hide_popup(state);
            } else {
                show_popup(state);
            }
        }
        InputOutcome::ToggleOverlay => {
            toggle_overlay(state);
        }
        _ => {
            let now = unsafe { GetTickCount64() };
            let mut st = state.borrow_mut();
            match outcome {
                InputOutcome::None | InputOutcome::ToggleApp | InputOutcome::ToggleOverlay => {}
                InputOutcome::CyclePerfMode => st.cycle_perf_mode(now),
                InputOutcome::SilentMode => st.set_perf_mode(2, now),
                InputOutcome::ToggleGpuEco => {
                    let target = if st.gpu_mode == GpuMode::Eco {
                        GpuMode::Standard
                    } else {
                        GpuMode::Eco
                    };
                    st.set_gpu_mode(target, false);
                }
                InputOutcome::ToggleScreenHz => {
                    let hz = if st.screen_hz <= 60 { st.max_hz } else { 60 };
                    st.set_screen_hz(hz);
                }
                InputOutcome::CycleKbMode => st.cycle_kb_mode(),
                InputOutcome::KbBrightnessStep(delta) => st.step_kb_brightness(delta, now),
                InputOutcome::Toast(msg) => {
                    if let Some(ref t) = st.toast {
                        t.show(msg, 1);
                    }
                }
            }
            st.rebuild_layout();
            if st.visible {
                let hwnd = st.hwnd;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
    }
}

fn pick_keyboard_color(state: &RefCell<MainState>) {
    let (hwnd, shared, current_rgb, tx) = {
        let mut st = state.borrow_mut();
        st.modal_open = true;
        (
            st.hwnd,
            Rc::clone(&st.shared),
            st.kb_color,
            st.worker.sender(),
        )
    };

    let picked = color_picker::pick_color(hwnd, shared, current_rgb, move |rgb| {
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("aura_color", i64::from(rgb));
        }
        let _ = tx.send(HwCommand::ApplyTufRgb);
    });

    {
        let mut st = state.borrow_mut();
        st.modal_open = false;
        if let Some(rgb) = picked {
            st.kb_color = rgb;
            if let Ok(mut cfg) = AppConfig::global().lock() {
                cfg.set_i64("aura_color", i64::from(rgb));
                let _ = cfg.flush();
            }
            st.worker.send(HwCommand::ApplyTufRgb);
            if let Some(ref t) = st.toast {
                t.show("Keyboard Color Updated", 1);
            }
            st.rebuild_layout();
        } else {
            if let Ok(mut cfg) = AppConfig::global().lock() {
                cfg.set_i64("aura_color", i64::from(current_rgb));
            }
            st.worker.send(HwCommand::ApplyTufRgb);
        }
    }

    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn apply_dwm_style(hwnd: HWND, dark: bool) {
    let dark_val: u32 = u32::from(dark);
    let round_pref: u32 = 2; // DWMWCP_ROUND
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark_val).cast(),
            4,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const round_pref).cast(),
            4,
        );
    }
}

fn paint_main_window(hwnd: HWND, state: &RefCell<MainState>) {
    let Ok(mut st) = state.try_borrow_mut() else {
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return;
    };
    let theme = current_theme();
    let shared = Rc::clone(&st.shared);
    let hovered = st.hovered;
    let hovered_drop = st.hovered_kb_drop;
    let bat_val = st.anim.value("bat_slider", st.battery_slider.value as f32);
    let kb_val = st.anim.value("kb_slider", st.kb_slider.value as f32);

    let MainState {
        ref mut canvas,
        ref anim,
        ref cards,
        ref buttons,
        ref kb_slider,
        ref battery_slider,
        ref kb_dropdown,
        ..
    } = *st;

    if let Ok((rt, brush)) = canvas.ensure_target(&shared, hwnd) {
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&raw const theme.form_back));
        }

        // Window header + outer subtle border
        draw_text(
            rt,
            brush,
            &shared.text.title,
            RectF::new(14.0, 6.0, 280.0, 28.0).d2d(),
            "Rust Helper — FX506HF",
            theme.fore_main,
        );

        for (rect, title, right_info) in cards {
            fill_round_rect(rt, brush, rect.d2d(), 8.0, theme.card_back);
            draw_round_rect(rt, brush, rect.d2d(), 8.0, 1.0, theme.border_second);
            draw_text(
                rt,
                brush,
                &shared.text.section,
                RectF::new(rect.left + 10.0, rect.top + 8.0, rect.width() * 0.58, 20.0).d2d(),
                title,
                theme.fore_main,
            );
            if !right_info.is_empty() {
                draw_text(
                    rt,
                    brush,
                    &shared.text.small_right,
                    RectF::new(
                        rect.left + rect.width() * 0.45,
                        rect.top + 8.0,
                        rect.width() * 0.55 - 10.0,
                        20.0,
                    )
                    .d2d(),
                    right_info,
                    theme.fore_muted,
                );
            }
        }

        for btn in buttons {
            draw_button(
                rt,
                brush,
                &shared,
                &theme,
                anim,
                btn,
                hovered == Some(btn.id),
            );
        }

        draw_slider(rt, brush, &theme, kb_slider, kb_val);
        draw_slider(rt, brush, &theme, battery_slider, bat_val);

        draw_text(
            rt,
            brush,
            &shared.text.small_right,
            RectF::new(296.0, 9.0, 80.0, 20.0).d2d(),
            concat!("v", env!("CARGO_PKG_VERSION")),
            theme.fore_muted,
        );

        if let Some(drop) = kb_dropdown {
            fill_round_rect(
                rt,
                brush,
                drop.rect.d2d(),
                6.0,
                with_alpha(theme.card_back, 0.99),
            );
            draw_round_rect(rt, brush, drop.rect.d2d(), 6.0, 1.5, theme.accent_standard);
            for (idx, (label, selected)) in drop.items.iter().enumerate() {
                let row_rc = RectF::new(
                    drop.rect.left + 4.0,
                    drop.rect.top + 4.0 + (idx as f32) * DROP_ROW_H,
                    drop.rect.width() - 8.0,
                    DROP_ROW_H - 1.0,
                );
                if hovered_drop == Some(idx) {
                    fill_round_rect(
                        rt,
                        brush,
                        row_rc.d2d(),
                        4.0,
                        with_alpha(theme.accent_standard, 0.30),
                    );
                } else if *selected {
                    fill_round_rect(
                        rt,
                        brush,
                        row_rc.d2d(),
                        4.0,
                        with_alpha(theme.accent_standard, 0.16),
                    );
                }
                draw_text(
                    rt,
                    brush,
                    &shared.text.small,
                    RectF::new(
                        row_rc.left + 8.0,
                        row_rc.top + 3.0,
                        row_rc.width() - 12.0,
                        18.0,
                    )
                    .d2d(),
                    label,
                    if *selected {
                        theme.accent_standard
                    } else {
                        theme.fore_main
                    },
                );
            }
        }

        if unsafe { rt.EndDraw(None, None) }.is_err() {
            canvas.drop_target();
        }
    }
    let _ = unsafe { ValidateRect(Some(hwnd), None) };
}

fn mouse_dip(state: &MainState, lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let scale = state.dpi_scale();
    (x / scale, y / scale)
}

unsafe extern "system" fn main_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<MainState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    let taskbar_msg = state
        .try_borrow()
        .ok()
        .and_then(|st| st.tray.as_ref().map(|t| t.taskbar_created_msg))
        .unwrap_or(0);
    if taskbar_msg != 0 && msg == taskbar_msg {
        handle_taskbar_created(state);
        return LRESULT(0);
    }

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                let hand = state
                    .try_borrow()
                    .map(|st| {
                        st.hovered.is_some()
                            || st.hover_slider
                            || st.dragging_battery
                            || st.dragging_kb
                    })
                    .unwrap_or(false);
                let _ = unsafe {
                    SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok())
                };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SIZE => {
            if let Ok(mut st) = state.try_borrow_mut() {
                st.canvas.resize(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_main_window(hwnd, state);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut st = state.borrow_mut();
            let (dx, dy) = mouse_dip(&st, lparam);
            if !st.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if unsafe { TrackMouseEvent(&raw mut tme) }.is_ok() {
                    st.tracking_mouse = true;
                }
            }

            if st.dragging_battery {
                let snapped = st.battery_slider.value_from_x(dx);
                if snapped != st.battery_slider.value {
                    st.battery_slider.value = snapped;
                    st.charge_limit = snapped;
                    st.charge_full = false;
                    let now = unsafe { GetTickCount64() };
                    st.anim
                        .start("bat_slider", snapped as f32, snapped as f32, 0, now);
                    st.rebuild_layout();
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }

            if st.dragging_kb {
                let snapped = st.kb_slider.value_from_x(dx).clamp(0, 3) as u8;
                if snapped != st.kb_brightness {
                    st.kb_slider.value = i64::from(snapped);
                    st.kb_brightness = snapped;
                    let now = unsafe { GetTickCount64() };
                    st.anim
                        .start("kb_slider", f32::from(snapped), f32::from(snapped), 0, now);
                    st.worker
                        .send(HwCommand::SetTufBrightness { level: snapped });
                    st.rebuild_layout();
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }

            if let Some(ref drop) = st.kb_dropdown {
                let hit_idx = if drop.rect.contains(dx, dy) {
                    let idx = ((dy - drop.rect.top - 4.0) / DROP_ROW_H).floor() as isize;
                    if idx >= 0 && (idx as usize) < drop.items.len() {
                        Some(idx as usize)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let mut redraw = st.hovered_kb_drop != hit_idx;
                st.hovered_kb_drop = hit_idx;
                if st.hovered.is_some() {
                    st.hovered = None;
                    redraw = true;
                }
                if redraw {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                let _ = unsafe {
                    SetCursor(
                        LoadCursorW(
                            None,
                            if hit_idx.is_some() {
                                IDC_HAND
                            } else {
                                IDC_ARROW
                            },
                        )
                        .ok(),
                    )
                };
                return LRESULT(0);
            }

            let over_slider =
                st.battery_slider.rect.contains(dx, dy) || st.kb_slider.rect.contains(dx, dy);
            st.hover_slider = over_slider;

            let hit = st
                .buttons
                .iter()
                .find(|b| b.rect.contains(dx, dy))
                .map(|b| b.id);
            if hit != st.hovered {
                let now = unsafe { GetTickCount64() };
                if let Some(prev) = st.hovered {
                    st.anim.start(prev.anim_key(), 1.0, 0.0, 140, now);
                }
                if let Some(next) = hit {
                    st.anim.start(next.anim_key(), 0.0, 1.0, 140, now);
                }
                st.hovered = hit;
                st.kick_anim();
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            let hand = hit.is_some() || over_slider;
            let _ = unsafe {
                SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok())
            };
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            let mut st = state.borrow_mut();
            st.tracking_mouse = false;
            st.hover_slider = false;
            if let Some(prev) = st.hovered.take() {
                let now = unsafe { GetTickCount64() };
                st.anim.start(prev.anim_key(), 1.0, 0.0, 140, now);
                st.kick_anim();
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (dx, dy) = mouse_dip(&state.borrow(), lparam);
            {
                let mut st = state.borrow_mut();
                if let Some((kind, drop_rc, item_count)) = st
                    .kb_dropdown
                    .as_ref()
                    .map(|d| (d.kind, d.rect, d.items.len()))
                {
                    if drop_rc.contains(dx, dy) {
                        let idx = ((dy - drop_rc.top - 4.0) / DROP_ROW_H).floor() as isize;
                        if idx >= 0 && (idx as usize) < item_count {
                            st.apply_kb_dropdown_choice(kind, idx as usize);
                        }
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        return LRESULT(0);
                    }
                    st.kb_dropdown = None;
                    st.hovered_kb_drop = None;
                    st.rebuild_layout();
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            let hit_kb = state.borrow().kb_slider.rect.contains(dx, dy);
            if hit_kb {
                let mut st = state.borrow_mut();
                st.dragging_kb = true;
                let snapped = st.kb_slider.value_from_x(dx).clamp(0, 3) as u8;
                st.kb_slider.value = i64::from(snapped);
                st.kb_brightness = snapped;
                let now = unsafe { GetTickCount64() };
                st.anim
                    .start("kb_slider", f32::from(snapped), f32::from(snapped), 0, now);
                st.worker
                    .send(HwCommand::SetTufBrightness { level: snapped });
                st.rebuild_layout();
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }

            let hit_slider = state.borrow().battery_slider.rect.contains(dx, dy);
            if hit_slider {
                let mut st = state.borrow_mut();
                st.dragging_battery = true;
                let snapped = st.battery_slider.value_from_x(dx);
                st.battery_slider.value = snapped;
                st.charge_limit = snapped;
                st.charge_full = false;
                let now = unsafe { GetTickCount64() };
                st.anim
                    .start("bat_slider", snapped as f32, snapped as f32, 0, now);
                st.rebuild_layout();
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }

            let hit_btn = state
                .borrow()
                .buttons
                .iter()
                .find(|b| b.rect.contains(dx, dy))
                .map(|b| b.id);
            if let Some(action) = hit_btn {
                if action == ActionId::CloseWindow {
                    hide_popup(state);
                } else if action == ActionId::KbColorPick {
                    pick_keyboard_color(state);
                } else if action == ActionId::OpenPower {
                    toggle_power_window(state);
                } else if action == ActionId::OpenExtra {
                    toggle_extra_window(state);
                } else if action == ActionId::OpenOverlay {
                    toggle_overlay_config(state);
                } else {
                    state.borrow_mut().execute_action(action);
                }
                return LRESULT(0);
            }

            if state.borrow().header_rect.contains(dx, dy) {
                unsafe {
                    let _ = ReleaseCapture();
                    let _ = SendMessageW(
                        hwnd,
                        WM_NCLBUTTONDOWN,
                        Some(WPARAM(HTCAPTION as usize)),
                        Some(LPARAM(0)),
                    );
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut st = state.borrow_mut();
            let was_dragging = st.dragging_kb || st.dragging_battery;
            if st.dragging_kb {
                st.dragging_kb = false;
                let level = st.kb_brightness;
                let label = match level {
                    0 => "Keyboard Off (0/3)",
                    1 => "Keyboard Low (1/3)",
                    2 => "Keyboard Med (2/3)",
                    _ => "Keyboard High (3/3)",
                };
                if let Some(ref t) = st.toast {
                    t.show(label, 1);
                }
            }
            if st.dragging_battery {
                st.dragging_battery = false;
                let limit = st.charge_limit;
                st.worker.send(HwCommand::SetBatteryLimit { limit });
                if let Some(ref t) = st.toast {
                    t.show(&format!("Charge Limit {limit}%"), 1);
                }
            }
            if was_dragging {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == IDT_ANIM {
                let now = unsafe { GetTickCount64() };
                let active = state.borrow_mut().anim.step(now);
                if !active {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), IDT_ANIM);
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            } else if wparam.0 == IDT_SENSOR {
                let mut st = state.borrow_mut();
                if st.visible {
                    st.refresh_sensors();
                    st.rebuild_layout();
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            } else if wparam.0 == IDT_IDLE {
                let mut st = state.borrow_mut();
                let acpi = Arc::clone(&st.acpi);
                st.idle_tracker.tick(acpi.as_ref());
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active_state = (wparam.0 & 0xFFFF) as u32;
            if active_state == WA_INACTIVE {
                let now = unsafe { GetTickCount64() };
                let should_hide = {
                    let Ok(mut st) = state.try_borrow_mut() else {
                        return LRESULT(0);
                    };
                    let power_open = st.power_win.as_ref().is_some_and(|p| p.is_visible());
                    let extra_open = st.extra_win.as_ref().is_some_and(|e| e.is_visible());
                    let ocfg_open = st.overlay_cfg_win.as_ref().is_some_and(|c| c.is_visible());
                    if !st.modal_open
                        && !power_open
                        && !extra_open
                        && !ocfg_open
                        && st.visible
                        && !st.topmost
                        && now.saturating_sub(st.last_shown_ms) >= 250
                    {
                        st.last_lost_focus_ms = now;
                        true
                    } else {
                        false
                    }
                };
                if should_hide {
                    hide_popup(state);
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            clamshell::update_lid_action_if_enabled();
            let mut st = state.borrow_mut();
            if st.visible {
                st.sync_from_hardware_and_config();
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if let Some(evt) = decode_power_broadcast(wparam.0, lparam.0) {
                let mut st = state.borrow_mut();
                match evt {
                    PowerEvent::PowerSourceChanged(src) => {
                        if st.gpu_auto {
                            let target = gpu::auto_gpu_target(src == PowerSource::Ac);
                            st.set_gpu_mode(target, true);
                        }
                        if st.screen_auto {
                            st.worker.send(HwCommand::AutoScreen);
                            st.screen_hz = if src == PowerSource::Ac {
                                st.max_hz
                            } else {
                                60
                            };
                        }
                        st.rebuild_layout();
                    }
                    PowerEvent::Resumed => {
                        let mode = st.perf_mode;
                        let limit = st.charge_limit;
                        let kb_lvl = st.kb_brightness;
                        let _ = st.worker.send_mode(mode);
                        st.worker.send(HwCommand::SetBatteryLimit { limit });
                        if st.screen_auto {
                            st.worker.send(HwCommand::AutoScreen);
                        }
                        st.worker
                            .send(HwCommand::SetTufBrightness { level: kb_lvl });
                        st.worker.send(HwCommand::ApplyTufRgb);
                        st.worker.send(HwCommand::ApplyTufPowerFlags);
                    }
                    PowerEvent::LidStateChanged { .. } => {
                        clamshell::update_lid_action_if_enabled();
                    }
                    _ => {}
                }
            }
            LRESULT(1)
        }
        WM_APP_TRAY => {
            let mouse_msg = (lparam.0 & 0xFFFF) as u32;
            if mouse_msg == WM_MOUSEMOVE {
                let now = unsafe { GetTickCount64() };
                let should_refresh = state
                    .try_borrow()
                    .map(|st| now.saturating_sub(st.last_tray_hover_ms) >= 900)
                    .unwrap_or(false);
                if should_refresh && let Ok(mut st) = state.try_borrow_mut() {
                    st.last_tray_hover_ms = now;
                    st.refresh_sensors();
                }
            } else if mouse_msg == WM_LBUTTONUP || mouse_msg == WM_LBUTTONDBLCLK {
                let now = unsafe { GetTickCount64() };
                let (currently_visible, just_deactivated) = {
                    let st = state.borrow();
                    (st.visible, now.saturating_sub(st.last_lost_focus_ms) < 250)
                };
                if currently_visible {
                    hide_popup(state);
                } else if !just_deactivated {
                    show_popup(state);
                }
            } else if mouse_msg == WM_RBUTTONUP {
                let menu_args = state.try_borrow().ok().map(|st| {
                    (
                        st.hwnd,
                        st.perf_mode,
                        st.gpu_mode == GpuMode::Eco,
                        st.show_usage,
                    )
                });
                if let Some((menu_hwnd, mode, eco, usage)) = menu_args {
                    TrayController::show_context_menu_for(menu_hwnd, mode, eco, usage);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            if cmd == MENU_OPEN {
                show_popup(state);
                return LRESULT(0);
            }
            let now = unsafe { GetTickCount64() };
            let mut st = state.borrow_mut();
            match cmd {
                MENU_SILENT => st.set_perf_mode(2, now),
                MENU_BALANCED => st.set_perf_mode(0, now),
                MENU_TURBO => st.set_perf_mode(1, now),
                MENU_GPU_ECO => st.set_gpu_mode(GpuMode::Eco, false),
                MENU_GPU_STANDARD => st.set_gpu_mode(GpuMode::Standard, false),
                MENU_SHOW_USAGE => {
                    st.show_usage = !st.show_usage;
                    if let Ok(mut cfg) = AppConfig::global().lock() {
                        cfg.set_i64("show_usage", i64::from(st.show_usage));
                        let _ = cfg.flush();
                    }
                    if let Some(ref t) = st.toast {
                        t.show(
                            if st.show_usage {
                                "CPU/GPU Usage %: On"
                            } else {
                                "CPU/GPU Usage %: Off"
                            },
                            1,
                        );
                    }
                }
                MENU_QUIT => unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_QUIT, WPARAM(0), LPARAM(0));
                },
                _ => {}
            }
            st.rebuild_layout();
            if let Some(ref ocfg) = st.overlay_cfg_win {
                ocfg.sync_and_redraw();
            }
            if st.visible {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            let outcome = input::dispatch_hotkey(wparam.0 as i32);
            handle_input_outcome(state, outcome);
            LRESULT(0)
        }
        WM_APP_WMI_EVENT => {
            let code = wparam.0 as i32;
            let outcome = match input::decode_wmi_event(code) {
                WmiDispatch::Ignored => InputOutcome::None,
                WmiDispatch::CyclePerfMode => InputOutcome::CyclePerfMode,
                WmiDispatch::CycleKbMode => InputOutcome::CycleKbMode,
                WmiDispatch::KbBrightnessStep(delta) => InputOutcome::KbBrightnessStep(delta),
                WmiDispatch::KeyBind(slot_key) => {
                    input::execute_key_action(KeyAction::for_slot(slot_key))
                }
                WmiDispatch::ToggleApp => InputOutcome::ToggleApp,
                WmiDispatch::Toast(msg) => InputOutcome::Toast(msg),
            };
            handle_input_outcome(state, outcome);
            LRESULT(0)
        }
        WM_APP_SYNC_FROM_CHILD => {
            let mut st = state.borrow_mut();
            st.sync_from_hardware_and_config();
            st.sync_idle_timer();
            if wparam.0 == 0 {
                st.worker.send(HwCommand::SetBatteryLimit {
                    limit: st.charge_limit,
                });
                if st.screen_auto {
                    st.worker.send(HwCommand::AutoScreen);
                }
                if st.gpu_auto {
                    st.worker.send(HwCommand::AutoGpuMode);
                }
                if let Some(ref t) = st.toast {
                    t.show("FX506HF Defaults Applied", 0);
                }
            }
            if let Some(ref ocfg) = st.overlay_cfg_win {
                ocfg.sync_and_redraw();
            }
            if st.visible {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_ENDSESSION_MSG => {
            if wparam.0 != 0
                && AppConfig::global()
                    .lock()
                    .map(|c| c.get_bool("gpu_enable_shutdown"))
                    .unwrap_or(false)
            {
                let (acpi, nvml) = {
                    let st = state.borrow();
                    (Arc::clone(&st.acpi), Arc::clone(&st.nvml))
                };
                if gpu::read_gpu_mode(acpi.as_ref()) == GpuMode::Eco {
                    let _ = gpu::set_gpu_mode(acpi.as_ref(), nvml.as_ref(), GpuMode::Standard);
                    log::write_line("Re-enabled dGPU before Windows shutdown");
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            hide_popup(state);
            LRESULT(0)
        }
        WM_APP_QUIT => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_SHOW_POPUP => {
            show_popup(state);
            LRESULT(0)
        }
        WM_CAPTURECHANGED_MSG => {
            if let Ok(mut st) = state.try_borrow_mut() {
                if st.dragging_battery {
                    let limit = st.charge_limit;
                    st.worker.send(HwCommand::SetBatteryLimit { limit });
                }
                st.dragging_battery = false;
                st.dragging_kb = false;
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            input::unregister_all_hotkeys(hwnd);
            if let Ok(mut st) = state.try_borrow_mut() {
                if let Some(ov) = st.overlay.take() {
                    ov.hide();
                }
                if let Some(ref t) = st.toast {
                    t.hide_now();
                }
                st.power_win = None;
                st.extra_win = None;
                st.overlay_cfg_win = None;
                st.toast = None;
                st.tray = None;
            }
            unsafe {
                let _ = KillTimer(Some(hwnd), IDT_SENSOR);
                let _ = KillTimer(Some(hwnd), IDT_ANIM);
                let _ = KillTimer(Some(hwnd), IDT_IDLE);
                drop(Rc::from_raw(ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle_taskbar_created(state: &RefCell<MainState>) {
    let mut st = state.borrow_mut();
    if let Some(ref mut tray) = st.tray {
        tray.readd("Rust Helper — FX506HF");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_popup_clamps_inside_work_area() {
        let work = RectI {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let (x, y) = compute_popup_origin(work, 420, 556, 12);
        assert_eq!(x, 1920 - 420 - 12);
        assert_eq!(y, 1032 - 556 - 12);
    }
}
