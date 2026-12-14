use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::INFINITE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA,
    GetWindowLongPtrW, HTCAPTION, KillTimer, MB_ICONWARNING, MB_OK, MWMO_INPUTAVAILABLE,
    MessageBoxW, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostQuitMessage,
    QS_ALLINPUT, RegisterClassExW, SPI_GETWORKAREA, SW_HIDE, SW_SHOW, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, TranslateMessage,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_ERASEBKGND,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCLBUTTONDOWN,
    WM_PAINT, WM_POWERBROADCAST, WM_QUIT, WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::acpi::AcpiBackend;
use crate::acpi::constants::{FX506HF_FAN_MAX_CPU, FX506HF_FAN_MAX_GPU};
use crate::config::AppConfig;
use crate::features::gpu::{self, GpuMode};
use crate::features::keyboard::AuraMode;
use crate::features::nvidia::NvmlBackend;
use crate::features::sensors::{self, CpuUsageTracker, SensorSnapshot};
use crate::features::{battery, clamshell, display, modes};
use crate::log;
use crate::platform::power_events::{
    PowerEvent, PowerSource, PowerWatcher, decode_power_broadcast,
};
use crate::platform::startup;
use crate::platform::win32::{self, SingleInstanceGuard};
use crate::ui::d2d::{
    AnimationEngine, D2dShared, HwndCanvas, draw_round_rect, draw_text, fill_round_rect,
};
use crate::ui::theme::{current_theme, rgba};
use crate::ui::toast::ToastWindow;
use crate::ui::tray::{
    MENU_BALANCED, MENU_GPU_ECO, MENU_GPU_STANDARD, MENU_OPEN, MENU_QUIT, MENU_SILENT, MENU_TURBO,
    TrayController, WM_APP_TRAY,
};
use crate::ui::widgets::{ActionId, ButtonItem, RectF, SliderItem, draw_button, draw_slider};
use crate::worker::{HardwareWorker, HwCommand};

#[allow(dead_code)] // Connected to WmiEventWatcher in Phase 6
pub const WM_APP_WMI_EVENT: u32 = WM_APP + 10;

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const IDT_SENSOR: usize = 101;
const IDT_ANIM: usize = 102;

const CARD_DIP_W: f32 = 420.0;
const CARD_DIP_H: f32 = 556.0;
const BATTERY_STEPS: [i64; 6] = [60, 65, 70, 75, 80, 100];

const KB_PRESET_COLORS: [u32; 7] = [
    0x00FF_FFFF, // White
    0x0016_96F2, // Blue
    0x0010_D291, // Eco Green
    0x00FF_4757, // Turbo Red
    0x00F5_9E0B, // Amber
    0x0000_E5FF, // Cyan
    0x00A8_55F7, // Purple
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
    power_watcher: Option<PowerWatcher>,
    acpi: Arc<dyn AcpiBackend>,
    nvml: Arc<dyn NvmlBackend>,
    worker: HardwareWorker,
    cpu_tracker: CpuUsageTracker,
    sensors: Option<SensorSnapshot>,
    visible: bool,
    last_shown_ms: u64,
    last_lost_focus_ms: u64,
    hovered: Option<ActionId>,
    dragging_battery: bool,
    tracking_mouse: bool,
    perf_mode: i32,
    gpu_mode: GpuMode,
    gpu_auto: bool,
    screen_auto: bool,
    screen_hz: u32,
    max_hz: u32,
    kb_mode: AuraMode,
    kb_brightness: u8,
    kb_color: u32,
    charge_limit: i64,
    charge_full: bool,
    startup_enabled: bool,
    topmost: bool,
    buttons: Vec<ButtonItem>,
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
            self.kb_brightness = cfg.get_i64("keyboard_brightness", 3).clamp(0, 3) as u8;
            self.kb_color = cfg.get_i64("aura_color", 0x00FF_FFFF) as u32;
            self.charge_limit = cfg.get_i64("charge_limit", 80);
            self.charge_full = cfg.get_bool("charge_full");
            self.topmost = cfg.get_bool("topmost");
        }
        self.gpu_mode = gpu_mode;
        self.screen_hz = screen_hz;
        self.max_hz = max_hz;
        self.startup_enabled = startup_enabled;
        self.refresh_sensors();
        self.rebuild_layout();
    }

    fn refresh_sensors(&mut self) {
        self.sensors = Some(sensors::read_sensors(
            self.acpi.as_ref(),
            self.nvml.as_ref(),
            &mut self.cpu_tracker,
        ));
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
            (ActionId::OpenPower, "Power", false, theme.accent_custom),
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

        // Card 2: GPU Mode
        let c2_y = c1_y + c1_h + 10.0;
        let c2_h = 88.0;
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
        let bw4_gpu = (inner_w - 20.0 - 24.0) / 4.0;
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
            (
                ActionId::StopGpuApps,
                "Stop Apps",
                false,
                theme.accent_turbo,
            ),
        ];
        for (i, (id, label, active, accent)) in gpu_specs.into_iter().enumerate() {
            self.buttons.push(ButtonItem {
                id,
                rect: RectF::new(pad + 10.0 + i as f32 * (bw4_gpu + 8.0), b2_y, bw4_gpu, 44.0),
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

        // Card 4: Laptop Keyboard
        let c4_y = c3_y + c3_h + 10.0;
        let c4_h = 80.0;
        self.cards.push((
            RectF::new(pad, c4_y, inner_w, c4_h),
            "Laptop Keyboard".into(),
            format!("Backlight: {}/3", self.kb_brightness),
        ));
        let b4_y = c4_y + 32.0;
        let kb_x = pad + 10.0;
        let swatch = packed_rgb_to_d2d(self.kb_color);
        let kb_w_mode = 104.0;
        let kb_w_step = 42.0;
        let kb_w_color = 88.0;
        let kb_w_extra = inner_w - 20.0 - kb_w_mode - kb_w_step * 2.0 - kb_w_color - 32.0;

        self.buttons.push(ButtonItem {
            id: ActionId::KbModeCycle,
            rect: RectF::new(kb_x, b4_y, kb_w_mode, 36.0),
            label: self.kb_mode.name().into(),
            subtitle: None,
            active: false,
            accent: theme.accent_standard,
            swatch: None,
        });
        self.buttons.push(ButtonItem {
            id: ActionId::KbBrightnessDown,
            rect: RectF::new(kb_x + kb_w_mode + 8.0, b4_y, kb_w_step, 36.0),
            label: "-".into(),
            subtitle: None,
            active: false,
            accent: theme.accent_standard,
            swatch: None,
        });
        self.buttons.push(ButtonItem {
            id: ActionId::KbBrightnessUp,
            rect: RectF::new(kb_x + kb_w_mode + kb_w_step + 16.0, b4_y, kb_w_step, 36.0),
            label: "+".into(),
            subtitle: None,
            active: false,
            accent: theme.accent_standard,
            swatch: None,
        });
        self.buttons.push(ButtonItem {
            id: ActionId::KbColorCycle,
            rect: RectF::new(
                kb_x + kb_w_mode + kb_w_step * 2.0 + 24.0,
                b4_y,
                kb_w_color,
                36.0,
            ),
            label: "Color".into(),
            subtitle: None,
            active: false,
            accent: swatch,
            swatch: Some(swatch),
        });
        self.buttons.push(ButtonItem {
            id: ActionId::OpenExtra,
            rect: RectF::new(
                kb_x + kb_w_mode + kb_w_step * 2.0 + kb_w_color + 32.0,
                b4_y,
                kb_w_extra,
                36.0,
            ),
            label: "Extra".into(),
            subtitle: None,
            active: false,
            accent: theme.accent_custom,
            swatch: None,
        });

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
            rect: RectF::new(pad, foot_y, 134.0, 30.0),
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
        self.buttons.push(ButtonItem {
            id: ActionId::OpenOverlay,
            rect: RectF::new(pad + 142.0, foot_y, 84.0, 30.0),
            label: "Overlay".into(),
            subtitle: None,
            active: false,
            accent: theme.accent_custom,
            swatch: None,
        });
        self.buttons.push(ButtonItem {
            id: ActionId::QuitApp,
            rect: RectF::new(CARD_DIP_W - pad - 80.0, foot_y, 80.0, 30.0),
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
        let cpu_t = s
            .cpu_temp_c
            .map(|c| format!("{:.0}°C", c))
            .unwrap_or_else(|| "--".into());
        let cpu_f = sensors::format_fan_speed(s.cpu_fan_raw, FX506HF_FAN_MAX_CPU, true)
            .unwrap_or_else(|| "0 RPM".into());
        let cpu_line = format!("CPU: {cpu_t} · {cpu_f}");

        let gpu_line = if s.gpu.asleep {
            "GPU: Asleep".into()
        } else {
            let gt = s
                .gpu
                .temp_c
                .map(|c| format!("{c}°C"))
                .unwrap_or_else(|| "--".into());
            let gf = sensors::format_fan_speed(s.gpu_fan_raw, FX506HF_FAN_MAX_GPU, true)
                .unwrap_or_else(|| "0 RPM".into());
            format!("GPU: {gt} · {gf}")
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
            .map(|w| format!(" · {:.1}W", w as f32 / 100.0))
            .unwrap_or_default();
        let bat_line = format!("{bat_pct} ({src}){rate}");

        (cpu_line, gpu_line, bat_line)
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
            ActionId::QuitApp => unsafe { PostQuitMessage(0) },
            ActionId::PerfSilent => self.set_perf_mode(2, now),
            ActionId::PerfBalanced => self.set_perf_mode(0, now),
            ActionId::PerfTurbo => self.set_perf_mode(1, now),
            ActionId::OpenPower => {
                if let Some(ref t) = self.toast {
                    t.show("Power Window (Phase 6)", 3);
                }
            }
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
            ActionId::KbModeCycle => {
                let next = match self.kb_mode {
                    AuraMode::Static => AuraMode::Breathe,
                    AuraMode::Breathe => AuraMode::ColorCycle,
                    AuraMode::ColorCycle => AuraMode::Rainbow,
                    AuraMode::Rainbow => AuraMode::Strobe,
                    AuraMode::Strobe => AuraMode::Static,
                };
                self.kb_mode = next;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64("aura_mode", i64::from(next as u8));
                    let _ = cfg.flush();
                }
                self.worker.send(HwCommand::ApplyTufRgb);
                if let Some(ref t) = self.toast {
                    t.show(next.name(), 1);
                }
            }
            ActionId::KbBrightnessDown => self.step_kb_brightness(-1),
            ActionId::KbBrightnessUp => self.step_kb_brightness(1),
            ActionId::KbColorCycle => {
                let idx = KB_PRESET_COLORS
                    .iter()
                    .position(|&c| c == self.kb_color)
                    .map(|i| (i + 1) % KB_PRESET_COLORS.len())
                    .unwrap_or(0);
                self.kb_color = KB_PRESET_COLORS[idx];
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64("aura_color", i64::from(self.kb_color));
                    let _ = cfg.flush();
                }
                self.worker.send(HwCommand::ApplyTufRgb);
            }
            ActionId::OpenExtra => {
                if let Some(ref t) = self.toast {
                    t.show("Extra Window (Phase 6)", 3);
                }
            }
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
                    self.startup_enabled = next;
                }
            }
            ActionId::OpenOverlay => {
                if let Some(ref t) = self.toast {
                    t.show("Hardware Overlay (Phase 7)", 3);
                }
            }
        }
        self.rebuild_layout();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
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

    fn step_kb_brightness(&mut self, delta: i8) {
        let next = (i16::from(self.kb_brightness) + i16::from(delta)).clamp(0, 3) as u8;
        self.kb_brightness = next;
        self.worker
            .send(HwCommand::SetTufBrightness { level: next });
        if let Some(ref t) = self.toast {
            t.show(&format!("Keyboard {next}/3"), 1);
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
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(main_wndproc),
        hInstance: hinst.into(),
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
        power_watcher: None,
        acpi,
        nvml,
        worker,
        cpu_tracker: CpuUsageTracker::new(),
        sensors: None,
        visible: false,
        last_shown_ms: 0,
        last_lost_focus_ms: 0,
        hovered: None,
        dragging_battery: false,
        tracking_mouse: false,
        perf_mode: 0,
        gpu_mode: GpuMode::Standard,
        gpu_auto: true,
        screen_auto: true,
        screen_hz: 144,
        max_hz: 144,
        kb_mode: AuraMode::Static,
        kb_brightness: 3,
        kb_color: 0x00FF_FFFF,
        charge_limit: 80,
        charge_full: false,
        startup_enabled: false,
        topmost: false,
        buttons: Vec::new(),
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
            556,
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
    }
    if !start_minimized {
        show_popup(&state);
    }

    // Apply initial startup hardware policies cleanly without blocking UI startup
    {
        let st = state.borrow();
        st.worker.send(HwCommand::SetBatteryLimit {
            limit: st.charge_limit,
        });
        if st.screen_auto {
            st.worker.send(HwCommand::AutoScreen);
        }
        if st.gpu_auto {
            st.worker.send(HwCommand::AutoGpuMode);
        }
        st.worker.send(HwCommand::ApplyTufRgb);
        clamshell::update_lid_action_if_enabled();
    }

    let mut msg = Default::default();
    let show_handles: Vec<_> = if guard.show_event.is_valid() {
        vec![guard.show_event.0]
    } else {
        Vec::new()
    };

    loop {
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return;
            }
            unsafe {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }

        let wait_handles = (!show_handles.is_empty()).then_some(show_handles.as_slice());
        let wait_res = unsafe {
            MsgWaitForMultipleObjectsEx(wait_handles, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if !show_handles.is_empty() && wait_res.0 == 0 {
            show_popup(&state);
        }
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
    let hwnd = {
        let mut st = state.borrow_mut();
        if !st.visible {
            return;
        }
        st.visible = false;
        st.dragging_battery = false;
        st.hovered = None;
        st.canvas.drop_target();
        st.hwnd
    };

    unsafe {
        let _ = KillTimer(Some(hwnd), IDT_SENSOR);
        let _ = KillTimer(Some(hwnd), IDT_ANIM);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    win32::trim_working_set();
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
    let bat_val = st.anim.value("bat_slider", st.battery_slider.value as f32);

    let MainState {
        ref mut canvas,
        ref anim,
        ref cards,
        ref buttons,
        ref battery_slider,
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

        draw_slider(rt, brush, &theme, battery_slider, bat_val);

        draw_text(
            rt,
            brush,
            &shared.text.small,
            RectF::new(244.0, CARD_DIP_H - 36.0, 80.0, 20.0).d2d(),
            concat!("v", env!("CARGO_PKG_VERSION")),
            theme.fore_muted,
        );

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
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            let mut st = state.borrow_mut();
            st.tracking_mouse = false;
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
            if st.dragging_battery {
                st.dragging_battery = false;
                let limit = st.charge_limit;
                st.worker.send(HwCommand::SetBatteryLimit { limit });
                if let Some(ref t) = st.toast {
                    t.show(&format!("Charge Limit {limit}%"), 1);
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
                    if st.visible && !st.topmost && now.saturating_sub(st.last_shown_ms) >= 250 {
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
                        let limit = st.charge_limit;
                        st.worker.send(HwCommand::SetBatteryLimit { limit });
                        if st.screen_auto {
                            st.worker.send(HwCommand::AutoScreen);
                        }
                        st.worker.send(HwCommand::ApplyTufRgb);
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
            if mouse_msg == WM_LBUTTONUP || mouse_msg == WM_LBUTTONDBLCLK {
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
                let menu_args = state
                    .try_borrow()
                    .ok()
                    .map(|st| (st.hwnd, st.perf_mode, st.gpu_mode == GpuMode::Eco));
                if let Some((menu_hwnd, mode, eco)) = menu_args {
                    TrayController::show_context_menu_for(menu_hwnd, mode, eco);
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
                MENU_QUIT => unsafe { PostQuitMessage(0) },
                _ => {}
            }
            st.rebuild_layout();
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), IDT_SENSOR);
                let _ = KillTimer(Some(hwnd), IDT_ANIM);
                drop(Rc::from_raw(ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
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
