use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, GetWindowRect, HTCAPTION, IDC_ARROW, IDC_HAND, LoadCursorW, PostMessageW,
    RegisterClassExW, SPI_GETWORKAREA, SW_HIDE, SW_SHOW, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetCursor, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE,
    WM_NCLBUTTONDOWN, WM_PAINT, WM_SETCURSOR, WM_SIZE, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::acpi::constants::{FX506HF_MAX_GPU_BOOST, FX506HF_MAX_GPU_TEMP, FX506HF_MIN_GPU_TEMP};
use crate::config::AppConfig;
use crate::features::modes;
use crate::ui::d2d::{D2dShared, HwndCanvas, draw_round_rect, draw_text, fill_round_rect};
use crate::ui::theme::{current_theme, rgba, with_alpha};
use crate::ui::widgets::{RectF, SliderItem, draw_slider};
use crate::worker::{HardwareWorker, HwCommand};

pub const WM_APP_SYNC_FROM_CHILD: u32 = WM_APP + 20;

const POWER_W: f32 = 384.0;
const POWER_H: f32 = 464.0;
const DROP_ROW_H: f32 = 26.0;
const WM_CAPTURECHANGED_MSG: u32 = 0x0215;

const GPU_TEMP_STEPS: [i64; 13] = [75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87];
const GPU_BOOST_STEPS: [i64; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

const PROFILE_OPTIONS: [(i32, &str); 3] = [(2, "Silent"), (0, "Balanced"), (1, "Turbo")];
const POWER_MODE_OPTIONS: [(i64, &str); 5] = [
    (-1, "Mode Default"),
    (0, "Best Power Efficiency"),
    (1, "Balanced"),
    (2, "Best Performance"),
    (3, "High Performance Plan"),
];
const BOOST_OPTIONS: [(u32, &str); 7] = [
    (0, "Disabled"),
    (1, "Enabled"),
    (2, "Aggressive"),
    (3, "Efficient Enabled"),
    (4, "Efficient Aggressive"),
    (5, "Aggressive at Guaranteed"),
    (6, "Efficient at Guaranteed"),
];
const GPU_CLOCK_OPTIONS: [(u32, &str); 5] = [
    (0, "Unlocked (Default)"),
    (1350, "1350 MHz"),
    (1500, "1500 MHz"),
    (1650, "1650 MHz"),
    (1800, "1800 MHz"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerAction {
    Close,
    DropProfile,
    TabCpu,
    TabGpu,
    DropPowerMode,
    DropCpuBoost,
    DropGpuClock,
    BestDefaults,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DropdownKind {
    Profile,
    PowerMode,
    CpuBoost,
    GpuClock,
}

struct DropdownMenu {
    kind: DropdownKind,
    rect: RectF,
    items: Vec<(String, bool)>,
}

struct PowerBtn {
    id: PowerAction,
    rect: RectF,
    label: String,
    active: bool,
    is_dropdown: bool,
    accent: D2D1_COLOR_F,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerDrag {
    None,
    GpuTemp,
    GpuBoost,
}

struct PowerState {
    hwnd: HWND,
    parent_hwnd: HWND,
    shared: Rc<D2dShared>,
    canvas: HwndCanvas,
    worker_tx: Sender<HwCommand>,
    worker_gen: Arc<AtomicU64>,
    visible: bool,
    tab_gpu: bool,
    profile: i32,
    power_mode: i64,
    cpu_boost: u32,
    gpu_temp: i64,
    gpu_boost: i64,
    gpu_clock_mhz: u32,
    charge_limit: i64,
    max_hz: u32,
    temp_slider: SliderItem,
    boost_slider: SliderItem,
    buttons: Vec<PowerBtn>,
    cards: Vec<(RectF, String, String)>,
    dropdown: Option<DropdownMenu>,
    hover_drop_idx: Option<usize>,
    hovered: Option<PowerAction>,
    hover_slider: bool,
    drag: PowerDrag,
}

impl PowerState {
    fn load_profile(&mut self, mode: i32) {
        self.profile = mode;
        if let Ok(cfg) = AppConfig::global().lock() {
            self.power_mode = cfg.get_i64(&format!("powermode_{mode}"), -1);
            self.cpu_boost = cfg.get_i64(
                &format!("auto_boost_{mode}"),
                i64::from(modes::default_boost_for_mode(mode)),
            ) as u32;
            self.gpu_temp = cfg
                .get_i64(
                    &format!("gpu_temp_{mode}"),
                    i64::from(modes::default_gpu_temp_for_mode(mode)),
                )
                .clamp(
                    i64::from(FX506HF_MIN_GPU_TEMP),
                    i64::from(FX506HF_MAX_GPU_TEMP),
                );
            self.gpu_boost = cfg
                .get_i64(
                    &format!("gpu_boost_{mode}"),
                    i64::from(modes::default_gpu_boost_for_mode(mode)),
                )
                .clamp(0, i64::from(FX506HF_MAX_GPU_BOOST));
            self.gpu_clock_mhz = cfg.get_i64(&format!("gpu_clock_limit_{mode}"), 0).max(0) as u32;
            self.charge_limit = cfg.get_i64("charge_limit", 80);
        }
        self.rebuild_layout();
    }

    fn apply_if_active(&self) {
        let active_mode = AppConfig::global()
            .lock()
            .map(|c| c.get_i64("performance_mode", 0) as i32)
            .unwrap_or(0);
        if active_mode == self.profile {
            let _ = self.worker_tx.send(HwCommand::ApplyWindowsPower {
                mode: self.profile,
                boost: self.cpu_boost,
            });
            let _ = self
                .worker_tx
                .send(HwCommand::ApplyPowerLimits { mode: self.profile });
            let _ = self.worker_tx.send(HwCommand::ApplyGpuClocks {
                max_mhz: self.gpu_clock_mhz,
            });
        }
    }

    fn dpi_scale(&self) -> f32 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }

    fn rebuild_layout(&mut self) {
        let theme = current_theme();
        let pad = 12.0;
        let inner_w = POWER_W - pad * 2.0;
        self.buttons.clear();
        self.cards.clear();

        self.buttons.push(PowerBtn {
            id: PowerAction::Close,
            rect: RectF::new(POWER_W - 36.0, 6.0, 26.0, 26.0),
            label: "×".into(),
            active: false,
            is_dropdown: false,
            accent: theme.accent_turbo,
        });

        // Profile dropdown bar (matches Asus Helper screenshot)
        let prof_accent = match self.profile {
            1 => theme.accent_turbo,
            2 => theme.accent_eco,
            _ => theme.accent_standard,
        };
        self.buttons.push(PowerBtn {
            id: PowerAction::DropProfile,
            rect: RectF::new(148.0, 42.0, POWER_W - pad - 148.0, 30.0),
            label: format!("{} ▾", modes::mode_name(self.profile)),
            active: self
                .dropdown
                .as_ref()
                .is_some_and(|d| d.kind == DropdownKind::Profile),
            is_dropdown: true,
            accent: prof_accent,
        });

        // CPU / GPU Tabs
        let tw = (inner_w - 8.0) / 2.0;
        self.buttons.push(PowerBtn {
            id: PowerAction::TabCpu,
            rect: RectF::new(pad, 80.0, tw, 30.0),
            label: "CPU".into(),
            active: !self.tab_gpu,
            is_dropdown: false,
            accent: theme.accent_standard,
        });
        self.buttons.push(PowerBtn {
            id: PowerAction::TabGpu,
            rect: RectF::new(pad + tw + 8.0, 80.0, tw, 30.0),
            label: "GPU".into(),
            active: self.tab_gpu,
            is_dropdown: false,
            accent: theme.accent_standard,
        });

        if !self.tab_gpu {
            self.cards.push((
                RectF::new(pad, 120.0, inner_w, 72.0),
                "Windows Power Mode".into(),
                String::new(),
            ));
            self.buttons.push(PowerBtn {
                id: PowerAction::DropPowerMode,
                rect: RectF::new(pad + 10.0, 150.0, inner_w - 20.0, 32.0),
                label: format!("{} ▾", modes::windows_power_mode_name(self.power_mode)),
                active: self
                    .dropdown
                    .as_ref()
                    .is_some_and(|d| d.kind == DropdownKind::PowerMode),
                is_dropdown: true,
                accent: theme.accent_standard,
            });

            self.cards.push((
                RectF::new(pad, 200.0, inner_w, 72.0),
                "CPU Boost (i5-11400H)".into(),
                String::new(),
            ));
            self.buttons.push(PowerBtn {
                id: PowerAction::DropCpuBoost,
                rect: RectF::new(pad + 10.0, 230.0, inner_w - 20.0, 32.0),
                label: format!("{} ▾", modes::cpu_boost_name(self.cpu_boost)),
                active: self
                    .dropdown
                    .as_ref()
                    .is_some_and(|d| d.kind == DropdownKind::CpuBoost),
                is_dropdown: true,
                accent: theme.accent_standard,
            });

            self.cards.push((
                RectF::new(pad, 280.0, inner_w, 114.0),
                String::new(),
                String::new(),
            ));
        } else {
            self.cards.push((
                RectF::new(pad, 120.0, inner_w, 82.0),
                "GPU Thermal Target".into(),
                format!("{}°C", self.gpu_temp),
            ));
            self.temp_slider = SliderItem {
                rect: RectF::new(pad + 10.0, 160.0, inner_w - 20.0, 30.0),
                min: i64::from(FX506HF_MIN_GPU_TEMP),
                max: i64::from(FX506HF_MAX_GPU_TEMP),
                value: self.gpu_temp,
                steps: &GPU_TEMP_STEPS,
                accent: theme.accent_turbo,
            };

            self.cards.push((
                RectF::new(pad, 210.0, inner_w, 82.0),
                "GPU Dynamic Boost".into(),
                format!("+{}W", self.gpu_boost),
            ));
            self.boost_slider = SliderItem {
                rect: RectF::new(pad + 10.0, 250.0, inner_w - 20.0, 30.0),
                min: 0,
                max: i64::from(FX506HF_MAX_GPU_BOOST),
                value: self.gpu_boost,
                steps: &GPU_BOOST_STEPS,
                accent: theme.accent_standard,
            };

            self.cards.push((
                RectF::new(pad, 300.0, inner_w, 94.0),
                "RTX 2050 Core Clock Limit".into(),
                "D3cold-safe".into(),
            ));
            let clk_lbl = if self.gpu_clock_mhz == 0 {
                "Unlocked (Default) ▾".to_string()
            } else {
                format!("{} MHz ▾", self.gpu_clock_mhz)
            };
            self.buttons.push(PowerBtn {
                id: PowerAction::DropGpuClock,
                rect: RectF::new(pad + 10.0, 336.0, inner_w - 20.0, 34.0),
                label: clk_lbl,
                active: self.gpu_clock_mhz > 0
                    || self
                        .dropdown
                        .as_ref()
                        .is_some_and(|d| d.kind == DropdownKind::GpuClock),
                is_dropdown: true,
                accent: theme.accent_custom,
            });
        }

        self.buttons.push(PowerBtn {
            id: PowerAction::BestDefaults,
            rect: RectF::new(pad, POWER_H - 44.0, inner_w, 32.0),
            label: "Apply Best Defaults (FX506HF)".into(),
            active: false,
            is_dropdown: false,
            accent: theme.accent_eco,
        });
    }

    fn open_dropdown(&mut self, kind: DropdownKind, anchor: RectF) {
        if self.dropdown.as_ref().is_some_and(|d| d.kind == kind) {
            self.dropdown = None;
            self.hover_drop_idx = None;
            self.rebuild_layout();
            return;
        }

        let items: Vec<(String, bool)> = match kind {
            DropdownKind::Profile => PROFILE_OPTIONS
                .iter()
                .map(|&(v, s)| (s.to_string(), v == self.profile))
                .collect(),
            DropdownKind::PowerMode => POWER_MODE_OPTIONS
                .iter()
                .map(|&(v, s)| (s.to_string(), v == self.power_mode))
                .collect(),
            DropdownKind::CpuBoost => BOOST_OPTIONS
                .iter()
                .map(|&(v, s)| (s.to_string(), v == self.cpu_boost))
                .collect(),
            DropdownKind::GpuClock => GPU_CLOCK_OPTIONS
                .iter()
                .map(|&(v, s)| (s.to_string(), v == self.gpu_clock_mhz))
                .collect(),
        };

        let h = items.len() as f32 * DROP_ROW_H + 6.0;
        let top = if anchor.bottom + h + 8.0 <= POWER_H {
            anchor.bottom + 2.0
        } else {
            (anchor.top - h - 2.0).max(8.0)
        };
        let rect = RectF::new(anchor.left, top, anchor.width(), h);
        self.dropdown = Some(DropdownMenu { kind, rect, items });
        self.hover_drop_idx = None;
        self.rebuild_layout();
    }

    fn select_dropdown_item(&mut self, kind: DropdownKind, idx: usize) {
        self.dropdown = None;
        self.hover_drop_idx = None;
        match kind {
            DropdownKind::Profile => {
                if let Some(&(mode, _)) = PROFILE_OPTIONS.get(idx) {
                    self.load_profile(mode);
                }
                return;
            }
            DropdownKind::PowerMode => {
                if let Some(&(val, _)) = POWER_MODE_OPTIONS.get(idx) {
                    self.power_mode = val;
                    if let Ok(mut cfg) = AppConfig::global().lock() {
                        if val < 0 {
                            cfg.remove(&format!("powermode_{}", self.profile));
                        } else {
                            cfg.set_i64(&format!("powermode_{}", self.profile), val);
                        }
                        let _ = cfg.flush();
                    }
                    self.apply_if_active();
                }
            }
            DropdownKind::CpuBoost => {
                if let Some(&(val, _)) = BOOST_OPTIONS.get(idx) {
                    self.cpu_boost = val;
                    if let Ok(mut cfg) = AppConfig::global().lock() {
                        cfg.set_i64(&format!("auto_boost_{}", self.profile), i64::from(val));
                        let _ = cfg.flush();
                    }
                    self.apply_if_active();
                }
            }
            DropdownKind::GpuClock => {
                if let Some(&(mhz, _)) = GPU_CLOCK_OPTIONS.get(idx) {
                    self.gpu_clock_mhz = mhz;
                    if let Ok(mut cfg) = AppConfig::global().lock() {
                        cfg.set_i64(&format!("gpu_clock_limit_{}", self.profile), i64::from(mhz));
                        let _ = cfg.flush();
                    }
                    self.apply_if_active();
                }
            }
        }
        self.rebuild_layout();
    }

    fn execute(&mut self, id: PowerAction, rect: RectF) {
        match id {
            PowerAction::Close => {}
            PowerAction::DropProfile => self.open_dropdown(DropdownKind::Profile, rect),
            PowerAction::DropPowerMode => self.open_dropdown(DropdownKind::PowerMode, rect),
            PowerAction::DropCpuBoost => self.open_dropdown(DropdownKind::CpuBoost, rect),
            PowerAction::DropGpuClock => self.open_dropdown(DropdownKind::GpuClock, rect),
            PowerAction::TabCpu => {
                self.dropdown = None;
                self.tab_gpu = false;
                self.rebuild_layout();
            }
            PowerAction::TabGpu => {
                self.dropdown = None;
                self.tab_gpu = true;
                self.rebuild_layout();
            }
            PowerAction::BestDefaults => {
                self.dropdown = None;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.apply_fx506hf_defaults(true);
                    let _ = cfg.flush();
                }
                self.load_profile(self.profile);
                let gen_id = self.worker_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = self.worker_tx.send(HwCommand::ApplyMode {
                    mode: self.profile,
                    generation: gen_id,
                });
                let _ = unsafe {
                    PostMessageW(
                        Some(self.parent_hwnd),
                        WM_APP_SYNC_FROM_CHILD,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            }
        }
    }
}

pub struct PowerWindow {
    hwnd: HWND,
    state: Rc<RefCell<PowerState>>,
}

impl PowerWindow {
    pub fn create(
        parent_hwnd: HWND,
        shared: Rc<D2dShared>,
        worker: &HardwareWorker,
        max_hz: u32,
    ) -> Option<Self> {
        let hinst = unsafe { GetModuleHandleW(None) }.ok()?;
        let class_name = w!("RustHelperPowerClass");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(power_wndproc),
            hInstance: hinst.into(),
            hCursor: arrow,
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&raw const wc) };

        let mode = AppConfig::global()
            .lock()
            .map(|c| c.get_i64("performance_mode", 0) as i32)
            .unwrap_or(0);

        let state = Rc::new(RefCell::new(PowerState {
            hwnd: HWND::default(),
            parent_hwnd,
            shared,
            canvas: HwndCanvas::new(),
            worker_tx: worker.sender(),
            worker_gen: worker.generation_handle(),
            visible: false,
            tab_gpu: false,
            profile: mode,
            power_mode: -1,
            cpu_boost: modes::default_boost_for_mode(mode),
            gpu_temp: i64::from(modes::default_gpu_temp_for_mode(mode)),
            gpu_boost: i64::from(modes::default_gpu_boost_for_mode(mode)),
            gpu_clock_mhz: 0,
            charge_limit: 80,
            max_hz,
            temp_slider: SliderItem {
                rect: RectF::new(0.0, 0.0, 100.0, 20.0),
                min: 75,
                max: 87,
                value: 83,
                steps: &GPU_TEMP_STEPS,
                accent: rgba(255, 71, 87, 1.0),
            },
            boost_slider: SliderItem {
                rect: RectF::new(0.0, 0.0, 100.0, 20.0),
                min: 0,
                max: 15,
                value: 15,
                steps: &GPU_BOOST_STEPS,
                accent: rgba(22, 150, 242, 1.0),
            },
            buttons: Vec::new(),
            cards: Vec::new(),
            dropdown: None,
            hover_drop_idx: None,
            hovered: None,
            hover_slider: false,
            drag: PowerDrag::None,
        }));

        let raw_ptr = Rc::into_raw(Rc::clone(&state));
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name,
                w!("Power — FX506HF"),
                WS_POPUP,
                0,
                0,
                POWER_W as i32,
                POWER_H as i32,
                Some(parent_hwnd),
                None,
                Some(hinst.into()),
                Some(raw_ptr.cast()),
            )
        } {
            Ok(h) => h,
            Err(_) => {
                unsafe {
                    drop(Rc::from_raw(raw_ptr));
                }
                return None;
            }
        };

        {
            let mut st = state.borrow_mut();
            st.hwnd = hwnd;
            st.load_profile(mode);
        }

        let dark_val: u32 = u32::from(current_theme().dark);
        let round_pref: u32 = 2;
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

        Some(Self { hwnd, state })
    }

    pub fn toggle(&self, parent_hwnd: HWND, active_mode: i32) {
        let currently_visible = self.state.borrow().visible;
        if currently_visible {
            hide_power(&self.state);
            return;
        }

        let (px_w, px_h, x, y) = {
            let mut st = self.state.borrow_mut();
            st.dropdown = None;
            st.load_profile(active_mode);
            st.visible = true;
            let scale = st.dpi_scale();
            let pw = (POWER_W * scale).round() as i32;
            let ph = (POWER_H * scale).round() as i32;

            let mut prc = RECT::default();
            let _ = unsafe { GetWindowRect(parent_hwnd, &raw mut prc) };
            let mut work = RECT::default();
            let _ = unsafe {
                SystemParametersInfoW(
                    SPI_GETWORKAREA,
                    0,
                    Some((&raw mut work).cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
            };
            let margin = (10.0 * scale).round() as i32;
            let mut x = prc.left - pw - margin;
            if x < work.left + margin {
                x = (work.right - pw - margin).max(work.left + margin);
            }
            let y = prc.top.clamp(
                work.top + margin,
                (work.bottom - ph - margin).max(work.top + margin),
            );
            (pw, ph, x, y)
        };

        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, px_w, px_h, SWP_NOZORDER);
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    pub fn hide(&self) {
        hide_power(&self.state);
    }

    pub fn refresh_profile(&self, mode: i32) {
        let visible = {
            let mut st = self.state.borrow_mut();
            st.dropdown = None;
            st.load_profile(mode);
            st.visible
        };
        if visible {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }
}

impl Drop for PowerWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn hide_power(state: &RefCell<PowerState>) {
    let (hwnd, parent) = {
        let mut st = state.borrow_mut();
        if !st.visible {
            return;
        }
        st.visible = false;
        st.drag = PowerDrag::None;
        st.dropdown = None;
        st.hover_drop_idx = None;
        st.hovered = None;
        st.canvas.drop_target();
        (st.hwnd, st.parent_hwnd)
    };
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        if !parent.0.is_null() {
            let _ = PostMessageW(Some(parent), WM_APP_SYNC_FROM_CHILD, WPARAM(1), LPARAM(0));
        }
    }
}

fn mouse_dip(st: &PowerState, lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let scale = st.dpi_scale();
    (x / scale, y / scale)
}

fn dropdown_hit_index(drop: &DropdownMenu, dx: f32, dy: f32) -> Option<usize> {
    if !drop.rect.contains(dx, dy) {
        return None;
    }
    let rel_y = dy - (drop.rect.top + 3.0);
    if rel_y < 0.0 {
        return None;
    }
    let idx = (rel_y / DROP_ROW_H) as usize;
    (idx < drop.items.len()).then_some(idx)
}

fn paint_power(hwnd: HWND, state: &RefCell<PowerState>) {
    let Ok(mut st) = state.try_borrow_mut() else {
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return;
    };
    let theme = current_theme();
    let shared = Rc::clone(&st.shared);
    let hovered = st.hovered;
    let hover_drop_idx = st.hover_drop_idx;
    let tab_gpu = st.tab_gpu;
    let profile = st.profile;
    let boost_name = modes::cpu_boost_name(st.cpu_boost);
    let gpu_temp = st.gpu_temp;
    let gpu_boost = st.gpu_boost;
    let charge_limit = st.charge_limit;
    let max_hz = st.max_hz;
    let temp_val = st.temp_slider.value as f32;
    let boost_val = st.boost_slider.value as f32;

    let PowerState {
        ref mut canvas,
        ref cards,
        ref buttons,
        ref temp_slider,
        ref boost_slider,
        ref dropdown,
        ..
    } = *st;

    if let Ok((rt, brush)) = canvas.ensure_target(&shared, hwnd) {
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&raw const theme.form_back));
        }

        draw_text(
            rt,
            brush,
            &shared.text.title,
            RectF::new(14.0, 6.0, 310.0, 28.0).d2d(),
            "Power — i5-11400H + RTX 2050",
            theme.fore_main,
        );

        draw_text(
            rt,
            brush,
            &shared.text.section,
            RectF::new(14.0, 46.0, 120.0, 22.0).d2d(),
            "Profile",
            theme.fore_main,
        );

        for (rect, title, right) in cards {
            fill_round_rect(rt, brush, rect.d2d(), 8.0, theme.card_back);
            draw_round_rect(rt, brush, rect.d2d(), 8.0, 1.0, theme.border_second);
            if !title.is_empty() {
                draw_text(
                    rt,
                    brush,
                    &shared.text.section,
                    RectF::new(rect.left + 10.0, rect.top + 8.0, rect.width() * 0.72, 20.0).d2d(),
                    title,
                    theme.fore_main,
                );
            }
            if !right.is_empty() {
                draw_text(
                    rt,
                    brush,
                    &shared.text.small_right,
                    RectF::new(
                        rect.left + rect.width() * 0.5,
                        rect.top + 8.0,
                        rect.width() * 0.5 - 10.0,
                        20.0,
                    )
                    .d2d(),
                    right,
                    theme.fore_muted,
                );
            }
        }

        if !tab_gpu {
            let accent = match profile {
                1 => theme.accent_turbo,
                2 => theme.accent_eco,
                _ => theme.accent_standard,
            };
            draw_text(
                rt,
                brush,
                &shared.text.section,
                RectF::new(22.0, 290.0, 320.0, 22.0).d2d(),
                &format!("{} · FX506HF Tuned", modes::mode_name(profile)),
                accent,
            );
            let summary = format!(
                "CPU: i5-11400H · Boost: {boost_name}\n\
                 GPU: RTX 2050 70W · {gpu_temp}°C / +{gpu_boost}W\n\
                 Power: {charge_limit}% · {max_hz}Hz AC / 60Hz Bat\n\
                 Fans: BIOS Auto Thermal Control"
            );
            draw_text(
                rt,
                brush,
                &shared.text.small,
                RectF::new(22.0, 314.0, 336.0, 74.0).d2d(),
                &summary,
                theme.fore_muted,
            );
        } else {
            draw_slider(rt, brush, &theme, temp_slider, temp_val);
            draw_slider(rt, brush, &theme, boost_slider, boost_val);
        }

        for b in buttons {
            let is_hov = hovered == Some(b.id);
            let bg = if b.active {
                with_alpha(b.accent, 0.22)
            } else if is_hov {
                with_alpha(b.accent, 0.12)
            } else {
                theme.button_main
            };
            let border = if b.active || is_hov {
                b.accent
            } else {
                theme.border_main
            };
            fill_round_rect(rt, brush, b.rect.d2d(), 6.0, bg);
            draw_round_rect(
                rt,
                brush,
                b.rect.d2d(),
                6.0,
                if b.active { 1.6 } else { 1.0 },
                border,
            );
            let txt_rect = if b.is_dropdown {
                RectF::new(
                    b.rect.left + 10.0,
                    b.rect.top + 6.0,
                    b.rect.width() - 20.0,
                    b.rect.height() - 8.0,
                )
            } else {
                b.rect
            };
            let fmt = if b.is_dropdown {
                &shared.text.body
            } else {
                &shared.text.body_center
            };
            draw_text(rt, brush, fmt, txt_rect.d2d(), &b.label, theme.fore_main);
        }

        draw_text(
            rt,
            brush,
            &shared.text.small,
            RectF::new(14.0, POWER_H - 64.0, POWER_W - 28.0, 18.0).d2d(),
            "FX506HF Tuned · i5-11400H + RTX 2050 70W",
            theme.fore_muted,
        );

        // Render open dropdown menu last (on top of everything)
        if let Some(drop) = dropdown {
            fill_round_rect(rt, brush, drop.rect.d2d(), 7.0, theme.card_back);
            draw_round_rect(rt, brush, drop.rect.d2d(), 7.0, 1.4, theme.accent_standard);
            for (idx, (label, selected)) in drop.items.iter().enumerate() {
                let row = RectF::new(
                    drop.rect.left + 3.0,
                    drop.rect.top + 3.0 + idx as f32 * DROP_ROW_H,
                    drop.rect.width() - 6.0,
                    DROP_ROW_H - 2.0,
                );
                if hover_drop_idx == Some(idx) {
                    fill_round_rect(
                        rt,
                        brush,
                        row.d2d(),
                        5.0,
                        with_alpha(theme.accent_standard, 0.25),
                    );
                } else if *selected {
                    fill_round_rect(
                        rt,
                        brush,
                        row.d2d(),
                        5.0,
                        with_alpha(theme.accent_standard, 0.14),
                    );
                }
                let text_r = RectF::new(
                    row.left + 8.0,
                    row.top + 4.0,
                    row.width() - 16.0,
                    row.height() - 4.0,
                );
                draw_text(
                    rt,
                    brush,
                    &shared.text.body,
                    text_r.d2d(),
                    label,
                    theme.fore_main,
                );
            }
        }

        if unsafe { rt.EndDraw(None, None) }.is_err() {
            canvas.drop_target();
        }
    }
    let _ = unsafe { ValidateRect(Some(hwnd), None) };
}

unsafe extern "system" fn power_wndproc(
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

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PowerState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                let hand = state
                    .try_borrow()
                    .map(|st| {
                        st.hovered.is_some()
                            || st.hover_drop_idx.is_some()
                            || st.hover_slider
                            || st.drag != PowerDrag::None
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
            paint_power(hwnd, state);
            LRESULT(0)
        }
        WM_CLOSE => {
            hide_power(state);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut st = state.borrow_mut();
            let (dx, dy) = mouse_dip(&st, lparam);
            match st.drag {
                PowerDrag::GpuTemp => {
                    let v = st.temp_slider.value_from_x(dx);
                    if v != st.gpu_temp {
                        st.gpu_temp = v;
                        if let Ok(mut cfg) = AppConfig::global().lock() {
                            cfg.set_i64(&format!("gpu_temp_{}", st.profile), v);
                        }
                        st.rebuild_layout();
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    return LRESULT(0);
                }
                PowerDrag::GpuBoost => {
                    let v = st.boost_slider.value_from_x(dx);
                    if v != st.gpu_boost {
                        st.gpu_boost = v;
                        if let Ok(mut cfg) = AppConfig::global().lock() {
                            cfg.set_i64(&format!("gpu_boost_{}", st.profile), v);
                        }
                        st.rebuild_layout();
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    return LRESULT(0);
                }
                PowerDrag::None => {}
            }

            if let Some(ref drop) = st.dropdown {
                let d_hit = dropdown_hit_index(drop, dx, dy);
                if d_hit != st.hover_drop_idx {
                    st.hover_drop_idx = d_hit;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                let _ = unsafe {
                    SetCursor(
                        LoadCursorW(None, if d_hit.is_some() { IDC_HAND } else { IDC_ARROW }).ok(),
                    )
                };
                return LRESULT(0);
            }

            let over_slider = st.tab_gpu
                && (st.temp_slider.rect.contains(dx, dy) || st.boost_slider.rect.contains(dx, dy));
            st.hover_slider = over_slider;
            let hit = st
                .buttons
                .iter()
                .find(|b| b.rect.contains(dx, dy))
                .map(|b| b.id);
            if hit != st.hovered {
                st.hovered = hit;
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
        WM_LBUTTONDOWN => {
            let (dx, dy) = {
                let st = state.borrow();
                mouse_dip(&st, lparam)
            };

            // Handle open dropdown menu clicks first
            {
                let mut st = state.borrow_mut();
                let hit_opt = st
                    .dropdown
                    .as_ref()
                    .map(|drop| (drop.kind, dropdown_hit_index(drop, dx, dy)));
                if let Some((kind, idx_opt)) = hit_opt {
                    if let Some(idx) = idx_opt {
                        st.select_dropdown_item(kind, idx);
                    } else {
                        st.dropdown = None;
                        st.hover_drop_idx = None;
                        st.rebuild_layout();
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                }
            }

            let (tab_gpu, hit_temp, hit_boost, hit_btn) = {
                let st = state.borrow();
                (
                    st.tab_gpu,
                    st.temp_slider.rect.contains(dx, dy),
                    st.boost_slider.rect.contains(dx, dy),
                    st.buttons
                        .iter()
                        .find(|b| b.rect.contains(dx, dy))
                        .map(|b| (b.id, b.rect)),
                )
            };

            if tab_gpu && hit_temp {
                let mut st = state.borrow_mut();
                st.drag = PowerDrag::GpuTemp;
                let v = st.temp_slider.value_from_x(dx);
                st.gpu_temp = v;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64(&format!("gpu_temp_{}", st.profile), v);
                }
                st.rebuild_layout();
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if tab_gpu && hit_boost {
                let mut st = state.borrow_mut();
                st.drag = PowerDrag::GpuBoost;
                let v = st.boost_slider.value_from_x(dx);
                st.gpu_boost = v;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64(&format!("gpu_boost_{}", st.profile), v);
                }
                st.rebuild_layout();
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if let Some((id, rect)) = hit_btn {
                if id == PowerAction::Close {
                    hide_power(state);
                    return LRESULT(0);
                }
                state.borrow_mut().execute(id, rect);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }

            if dy <= 38.0 {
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
            if st.drag != PowerDrag::None {
                st.drag = PowerDrag::None;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    let _ = cfg.flush();
                }
                st.apply_if_active();
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED_MSG => {
            if let Ok(mut st) = state.try_borrow_mut()
                && st.drag != PowerDrag::None
            {
                st.drag = PowerDrag::None;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    let _ = cfg.flush();
                }
                st.apply_if_active();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                drop(Rc::from_raw(ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
