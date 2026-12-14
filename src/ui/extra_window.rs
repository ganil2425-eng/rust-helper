use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, GetWindowRect, HTCAPTION, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW,
    PostMessageW, RegisterClassExW, SPI_GETWORKAREA, SW_HIDE, SW_SHOW, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCCREATE, WM_NCLBUTTONDOWN,
    WM_PAINT, WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::core::w;

use crate::config::AppConfig;
use crate::features::{battery, clamshell, keyboard::AuraSpeed, modes};
use crate::input::{KEYBIND_SLOTS, KeyAction};
use crate::log;
use crate::platform::{services, win32};
use crate::ui::d2d::{D2dShared, HwndCanvas, draw_round_rect, draw_text, fill_round_rect};
use crate::ui::power_window::WM_APP_SYNC_FROM_CHILD;
use crate::ui::theme::{current_theme, with_alpha};
use crate::ui::widgets::RectF;
use crate::worker::{HardwareWorker, HwCommand};

const EXTRA_W: f32 = 468.0;
const EXTRA_H: f32 = 548.0;
const DROP_ROW_H: f32 = 22.0;
const IDT_SVC_REFRESH: usize = 401;
const WM_APP_SVC_DONE: u32 = WM_APP + 21;

const KB_BAT_TIMEOUTS: [i64; 5] = [0, 15, 30, 60, 120];
const KB_AC_TIMEOUTS: [i64; 4] = [0, 30, 60, 180];
const HIBERNATE_STEPS: [u32; 4] = [0, 15, 30, 60];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtraAction {
    Close,
    ResetKeybinds,
    KeybindDrop(usize),
    ToggleAwake,
    ToggleSleep,
    ToggleBoot,
    DropSpeed,
    StepBatTimeout,
    StepAcTimeout,
    ToggleAspm,
    ToggleStandbyNet,
    ToggleShowUsage,
    ToggleKillGpuApps,
    ToggleTopmost,
    ToggleGpuShutdown,
    StepClamshell,
    StepHibernate,
    ToggleServices,
    StopGpuAppsNow,
    BatteryReport,
    ClearLog,
    OpenLog,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtraDropKind {
    Keybind(usize),
    AnimSpeed,
}

struct ExtraDropdown {
    kind: ExtraDropKind,
    rect: RectF,
    items: Vec<(String, bool)>,
}

struct ExtraBtn {
    id: ExtraAction,
    rect: RectF,
    label: String,
    active: bool,
    checkbox: bool,
    dropdown: bool,
    accent: D2D1_COLOR_F,
}

struct ExtraState {
    hwnd: HWND,
    parent: HWND,
    shared: Rc<D2dShared>,
    canvas: HwndCanvas,
    worker_tx: Sender<HwCommand>,
    visible: bool,
    hovered: Option<ExtraAction>,
    hovered_drop_idx: Option<usize>,
    open_drop: Option<ExtraDropdown>,
    buttons: Vec<ExtraBtn>,
    labels: Vec<(RectF, String, bool)>,
    cards: Vec<(RectF, String)>,

    // State synced from AppConfig / OS
    keybinds: [KeyAction; 6],
    kb_awake: bool,
    kb_sleep: bool,
    kb_boot: bool,
    kb_speed: i64,
    kb_bat_timeout: i64,
    kb_ac_timeout: i64,
    aspm: bool,
    standby_net: bool,
    show_usage: bool,
    kill_gpu_apps: bool,
    topmost: bool,
    gpu_shutdown: bool,
    clamshell: bool,
    hibernate_mins: u32,
    asus_services: usize,
}

pub struct ExtraWindow {
    hwnd: HWND,
    state: Rc<RefCell<ExtraState>>,
}

impl ExtraWindow {
    pub fn create(parent: HWND, shared: Rc<D2dShared>, worker: &HardwareWorker) -> Option<Self> {
        let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
            return None;
        };
        let class_name = w!("RustHelperExtraClass");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(extra_wndproc),
            hInstance: hinst.into(),
            hCursor: arrow,
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&raw const wc) };

        let state = Rc::new(RefCell::new(ExtraState {
            hwnd: HWND::default(),
            parent,
            shared,
            canvas: HwndCanvas::new(),
            worker_tx: worker.sender(),
            visible: false,
            hovered: None,
            hovered_drop_idx: None,
            open_drop: None,
            buttons: Vec::new(),
            labels: Vec::new(),
            cards: Vec::new(),
            keybinds: [KeyAction::None; 6],
            kb_awake: true,
            kb_sleep: true,
            kb_boot: true,
            kb_speed: 1,
            kb_bat_timeout: 60,
            kb_ac_timeout: 0,
            aspm: false,
            standby_net: false,
            show_usage: true,
            kill_gpu_apps: false,
            topmost: false,
            gpu_shutdown: false,
            clamshell: false,
            hibernate_mins: 0,
            asus_services: 0,
        }));

        let raw = Rc::into_raw(Rc::clone(&state));
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class_name,
                w!("Rust Helper Extra"),
                WS_POPUP,
                0,
                0,
                EXTRA_W as i32,
                EXTRA_H as i32,
                Some(parent),
                None,
                Some(hinst.into()),
                Some(raw.cast()),
            )
        } {
            Ok(h) => h,
            Err(_) => {
                unsafe { drop(Rc::from_raw(raw)) };
                return None;
            }
        };

        state.borrow_mut().hwnd = hwnd;
        apply_dwm_style(hwnd, current_theme().dark);
        Some(Self { hwnd, state })
    }

    pub fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    pub fn hide(&self) {
        {
            let mut st = self.state.borrow_mut();
            if !st.visible {
                return;
            }
            st.visible = false;
            st.open_drop = None;
            st.hovered = None;
            st.hovered_drop_idx = None;
            st.canvas.drop_target();
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn toggle(&self, parent: HWND) {
        if self.is_visible() {
            self.hide();
        } else {
            self.show_beside(parent);
        }
    }

    pub fn show_beside(&self, parent: HWND) {
        let scale = unsafe { GetDpiForWindow(parent) }.max(96) as f32 / 96.0;
        let px_w = (EXTRA_W * scale).round() as i32;
        let px_h = (EXTRA_H * scale).round() as i32;

        let mut parent_rc = RECT::default();
        let mut work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        unsafe {
            let _ = GetWindowRect(parent, &raw mut parent_rc);
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&raw mut work).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }

        let gap = (8.0 * scale).round() as i32;
        let x = if parent_rc.left - px_w - gap >= work.left {
            parent_rc.left - px_w - gap
        } else {
            (parent_rc.right + gap).min(work.right - px_w - gap)
        };
        let y = (parent_rc.bottom - px_h)
            .max(work.top + gap)
            .min(work.bottom - px_h - gap);

        {
            let mut st = self.state.borrow_mut();
            st.visible = true;
            st.open_drop = None;
            st.sync_from_config_and_os();
            st.rebuild_layout();
        }

        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, px_w, px_h, SWP_NOZORDER);
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

impl Drop for ExtraWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

impl ExtraState {
    fn dpi_scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0
    }

    fn sync_from_config_and_os(&mut self) {
        for (i, slot) in KEYBIND_SLOTS.iter().enumerate() {
            self.keybinds[i] = KeyAction::for_slot(slot.config_key);
        }
        if let Ok(cfg) = AppConfig::global().lock() {
            self.kb_awake = cfg.get_i64("keyboard_awake", 1) != 0;
            self.kb_sleep = cfg.get_i64("keyboard_sleep", 0) != 0;
            self.kb_boot = cfg.get_i64("keyboard_boot", 0) != 0;
            self.kb_speed = cfg.get_i64("aura_speed", 1).clamp(0, 2);
            self.kb_bat_timeout = cfg.get_i64("keyboard_timeout", 60);
            self.kb_ac_timeout = cfg.get_i64("keyboard_ac_timeout", 0);
            self.show_usage = cfg.get_i64("show_usage", 1) != 0;
            self.kill_gpu_apps = cfg.get_bool("kill_gpu_apps");
            self.topmost = cfg.get_bool("topmost");
            self.standby_net = cfg.get_bool("standby_net");
            self.gpu_shutdown = cfg.get_bool("gpu_enable_shutdown");
            self.clamshell = cfg.get_bool("clamshell");
        }
        self.aspm = modes::get_aspm() == 0;
        self.hibernate_mins = modes::get_hibernate_after_mins();
        self.asus_services = services::asus_services_running();
    }

    fn rebuild_layout(&mut self) {
        let theme = current_theme();
        self.buttons.clear();
        self.labels.clear();
        self.cards.clear();

        let pad = 12.0;
        let full_w = EXTRA_W - pad * 2.0;

        self.buttons.push(ExtraBtn {
            id: ExtraAction::Close,
            rect: RectF::new(EXTRA_W - 36.0, 6.0, 26.0, 26.0),
            label: "×".into(),
            active: false,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_turbo,
        });

        // Card 1: Key Bindings (FX506HF)
        let c1_y = 40.0;
        let c1_h = 152.0;
        self.cards.push((
            RectF::new(pad, c1_y, full_w, c1_h),
            "Key Bindings (FX506HF)".into(),
        ));
        self.buttons.push(ExtraBtn {
            id: ExtraAction::ResetKeybinds,
            rect: RectF::new(pad + full_w - 66.0, c1_y + 6.0, 56.0, 20.0),
            label: "Reset".into(),
            active: false,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_custom,
        });

        let col_w = (full_w - 30.0) * 0.5;
        for (i, slot) in KEYBIND_SLOTS.iter().enumerate() {
            let col = i / 3;
            let row = i % 3;
            let gx = pad + 10.0 + (col as f32) * (col_w + 10.0);
            let gy = c1_y + 34.0 + (row as f32) * 38.0;
            self.labels
                .push((RectF::new(gx, gy, col_w, 14.0), slot.label.into(), true));
            self.buttons.push(ExtraBtn {
                id: ExtraAction::KeybindDrop(i),
                rect: RectF::new(gx, gy + 15.0, col_w, 21.0),
                label: self.keybinds[i].label().into(),
                active: self.keybinds[i] != KeyAction::None,
                checkbox: false,
                dropdown: true,
                accent: theme.accent_standard,
            });
        }

        // Card 2 (Left): Laptop Backlight
        let mid_y = c1_y + c1_h + 10.0;
        let mid_h = 248.0;
        let half_w = (full_w - 10.0) * 0.5;
        self.cards.push((
            RectF::new(pad, mid_y, half_w, mid_h),
            "Keyboard Backlight".into(),
        ));

        let lx = pad + 10.0;
        let lw = half_w - 20.0;
        let flag_rows = [
            (ExtraAction::ToggleAwake, "Awake", self.kb_awake, 0.0),
            (ExtraAction::ToggleSleep, "Sleep", self.kb_sleep, 26.0),
            (
                ExtraAction::ToggleBoot,
                "Boot / Shutdown",
                self.kb_boot,
                52.0,
            ),
        ];
        for (id, label, checked, dy) in flag_rows {
            self.buttons.push(ExtraBtn {
                id,
                rect: RectF::new(lx, mid_y + 32.0 + dy, lw, 22.0),
                label: label.into(),
                active: checked,
                checkbox: true,
                dropdown: false,
                accent: theme.accent_standard,
            });
        }

        self.labels.push((
            RectF::new(lx, mid_y + 114.0, lw, 14.0),
            "Animation Speed".into(),
            true,
        ));
        self.buttons.push(ExtraBtn {
            id: ExtraAction::DropSpeed,
            rect: RectF::new(lx, mid_y + 130.0, lw, 24.0),
            label: AuraSpeed::from_i64(self.kb_speed).name().into(),
            active: false,
            checkbox: false,
            dropdown: true,
            accent: theme.accent_standard,
        });

        self.labels.push((
            RectF::new(lx, mid_y + 162.0, lw, 14.0),
            "KB Idle Timeout (Battery / AC)".into(),
            true,
        ));
        let half_btn = (lw - 6.0) * 0.5;
        self.buttons.push(ExtraBtn {
            id: ExtraAction::StepBatTimeout,
            rect: RectF::new(lx, mid_y + 179.0, half_btn, 28.0),
            label: format_timeout("Bat", self.kb_bat_timeout),
            active: self.kb_bat_timeout > 0,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_eco,
        });
        self.buttons.push(ExtraBtn {
            id: ExtraAction::StepAcTimeout,
            rect: RectF::new(lx + half_btn + 6.0, mid_y + 179.0, half_btn, 28.0),
            label: format_timeout("AC", self.kb_ac_timeout),
            active: self.kb_ac_timeout > 0,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_standard,
        });
        self.labels.push((
            RectF::new(lx, mid_y + 214.0, lw, 24.0),
            "Click timeout pills to cycle delay".into(),
            true,
        ));

        // Card 3 (Right): System & GPU
        let rx_card = pad + half_w + 10.0;
        self.cards.push((
            RectF::new(rx_card, mid_y, half_w, mid_h),
            "System & GPU".into(),
        ));
        let rx = rx_card + 10.0;
        let rw = half_w - 20.0;
        let sys_checks = [
            (
                ExtraAction::ToggleAspm,
                "Disable PCIe ASPM (Balanced)",
                self.aspm,
                0.0,
            ),
            (
                ExtraAction::ToggleStandbyNet,
                "Standby Network",
                self.standby_net,
                26.0,
            ),
            (
                ExtraAction::ToggleShowUsage,
                "Show CPU / GPU Usage (%)",
                self.show_usage,
                52.0,
            ),
            (
                ExtraAction::ToggleKillGpuApps,
                "Auto Stop GPU Apps on Eco",
                self.kill_gpu_apps,
                78.0,
            ),
            (
                ExtraAction::ToggleTopmost,
                "Keep Popup Always on Top",
                self.topmost,
                104.0,
            ),
            (
                ExtraAction::ToggleGpuShutdown,
                "Re-enable dGPU Shutdown",
                self.gpu_shutdown,
                130.0,
            ),
        ];
        for (id, label, active, dy) in sys_checks {
            self.buttons.push(ExtraBtn {
                id,
                rect: RectF::new(rx, mid_y + 32.0 + dy, rw, 22.0),
                label: label.into(),
                active,
                checkbox: true,
                dropdown: false,
                accent: theme.accent_standard,
            });
        }

        let sys_half = (rw - 6.0) * 0.5;
        self.buttons.push(ExtraBtn {
            id: ExtraAction::StepClamshell,
            rect: RectF::new(rx, mid_y + 194.0, sys_half, 36.0),
            label: if self.clamshell {
                "Clamshell: On".into()
            } else {
                "Clamshell: Off".into()
            },
            active: self.clamshell,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_standard,
        });
        self.buttons.push(ExtraBtn {
            id: ExtraAction::StepHibernate,
            rect: RectF::new(rx + sys_half + 6.0, mid_y + 194.0, sys_half, 36.0),
            label: if self.hibernate_mins == 0 {
                "Hibern: Off".into()
            } else {
                format!("Hibern: {}m", self.hibernate_mins)
            },
            active: self.hibernate_mins > 0,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_eco,
        });

        // Card 4 (Bottom): Utilities & ASUS Services
        let bot_y = mid_y + mid_h + 10.0;
        let bot_h = EXTRA_H - bot_y - 12.0;
        self.cards.push((
            RectF::new(pad, bot_y, full_w, bot_h),
            "ASUS Services & Utilities".into(),
        ));

        self.labels.push((
            RectF::new(pad + 10.0, bot_y + 27.0, 170.0, 16.0),
            format!("ASUS Services Running: {}", self.asus_services),
            self.asus_services == 0,
        ));
        self.buttons.push(ExtraBtn {
            id: ExtraAction::ToggleServices,
            rect: RectF::new(pad + 10.0, bot_y + 45.0, 152.0, 26.0),
            label: if self.asus_services > 0 {
                "Stop ASUS Services".into()
            } else {
                "Start ASUS Services".into()
            },
            active: self.asus_services > 0,
            checkbox: false,
            dropdown: false,
            accent: if self.asus_services > 0 {
                theme.accent_turbo
            } else {
                theme.accent_eco
            },
        });

        self.buttons.push(ExtraBtn {
            id: ExtraAction::BatteryReport,
            rect: RectF::new(pad + full_w - 116.0, bot_y + 10.0, 106.0, 24.0),
            label: "Battery Report".into(),
            active: false,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_eco,
        });
        self.buttons.push(ExtraBtn {
            id: ExtraAction::StopGpuAppsNow,
            rect: RectF::new(pad + 174.0, bot_y + 45.0, 96.0, 26.0),
            label: "Stop GPU Apps".into(),
            active: false,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_turbo,
        });
        self.buttons.push(ExtraBtn {
            id: ExtraAction::ClearLog,
            rect: RectF::new(pad + 278.0, bot_y + 45.0, 74.0, 26.0),
            label: "Clear Log".into(),
            active: false,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_custom,
        });
        self.buttons.push(ExtraBtn {
            id: ExtraAction::OpenLog,
            rect: RectF::new(pad + 360.0, bot_y + 45.0, 74.0, 26.0),
            label: "Open Log".into(),
            active: false,
            checkbox: false,
            dropdown: false,
            accent: theme.accent_standard,
        });
    }

    fn open_dropdown(&mut self, kind: ExtraDropKind, btn_rect: RectF) {
        if self.open_drop.as_ref().is_some_and(|d| d.kind == kind) {
            self.open_drop = None;
            return;
        }
        let items: Vec<(String, bool)> = match kind {
            ExtraDropKind::Keybind(slot_idx) => KeyAction::ALL
                .iter()
                .map(|&act| (act.label().into(), self.keybinds[slot_idx] == act))
                .collect(),
            ExtraDropKind::AnimSpeed => (0..=2)
                .map(|s| (AuraSpeed::from_i64(s).name().into(), self.kb_speed == s))
                .collect(),
        };
        let drop_h = (items.len() as f32) * DROP_ROW_H + 8.0;
        let top = (btn_rect.bottom + 2.0).min(EXTRA_H - drop_h - 6.0);
        self.hovered_drop_idx = None;
        self.open_drop = Some(ExtraDropdown {
            kind,
            rect: RectF::new(btn_rect.left, top, btn_rect.width(), drop_h),
            items,
        });
    }

    fn apply_dropdown_choice(&mut self, kind: ExtraDropKind, idx: usize) {
        match kind {
            ExtraDropKind::Keybind(slot_idx) => {
                if let Some(&act) = KeyAction::ALL.get(idx) {
                    self.keybinds[slot_idx] = act;
                    if let Ok(mut cfg) = AppConfig::global().lock() {
                        cfg.set_str(KEYBIND_SLOTS[slot_idx].config_key, act.as_str());
                        let _ = cfg.flush();
                    }
                }
            }
            ExtraDropKind::AnimSpeed => {
                let s = (idx as i64).clamp(0, 2);
                self.kb_speed = s;
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64("aura_speed", s);
                    let _ = cfg.flush();
                }
                let _ = self.worker_tx.send(HwCommand::ApplyTufRgb);
                self.notify_parent();
            }
        }
        self.open_drop = None;
        self.rebuild_layout();
    }

    fn handle_action(&mut self, action: ExtraAction) {
        let mut notify = false;
        match action {
            ExtraAction::Close => {
                self.open_drop = None;
                return;
            }
            ExtraAction::ResetKeybinds => {
                for (i, slot) in KEYBIND_SLOTS.iter().enumerate() {
                    self.keybinds[i] = slot.default_action;
                    if let Ok(mut cfg) = AppConfig::global().lock() {
                        cfg.set_str(slot.config_key, slot.default_action.as_str());
                    }
                }
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    let _ = cfg.flush();
                }
            }
            ExtraAction::KeybindDrop(i) => {
                if let Some(b) = self
                    .buttons
                    .iter()
                    .find(|b| b.id == ExtraAction::KeybindDrop(i))
                {
                    let rect = b.rect;
                    self.open_dropdown(ExtraDropKind::Keybind(i), rect);
                }
                return;
            }
            ExtraAction::DropSpeed => {
                if let Some(b) = self.buttons.iter().find(|b| b.id == ExtraAction::DropSpeed) {
                    let rect = b.rect;
                    self.open_dropdown(ExtraDropKind::AnimSpeed, rect);
                }
                return;
            }
            ExtraAction::ToggleAwake => {
                self.kb_awake = !self.kb_awake;
                save_i64("keyboard_awake", i64::from(self.kb_awake));
                let _ = self.worker_tx.send(HwCommand::ApplyTufPowerFlags);
            }
            ExtraAction::ToggleSleep => {
                self.kb_sleep = !self.kb_sleep;
                save_i64("keyboard_sleep", i64::from(self.kb_sleep));
                let _ = self.worker_tx.send(HwCommand::ApplyTufPowerFlags);
            }
            ExtraAction::ToggleBoot => {
                self.kb_boot = !self.kb_boot;
                let v = i64::from(self.kb_boot);
                save_i64("keyboard_boot", v);
                save_i64("keyboard_shutdown", v);
                let _ = self.worker_tx.send(HwCommand::ApplyTufPowerFlags);
            }
            ExtraAction::StepBatTimeout => {
                self.kb_bat_timeout = next_in_cycle(&KB_BAT_TIMEOUTS, self.kb_bat_timeout);
                save_i64("keyboard_timeout", self.kb_bat_timeout);
                notify = true;
            }
            ExtraAction::StepAcTimeout => {
                self.kb_ac_timeout = next_in_cycle(&KB_AC_TIMEOUTS, self.kb_ac_timeout);
                save_i64("keyboard_ac_timeout", self.kb_ac_timeout);
                notify = true;
            }
            ExtraAction::ToggleAspm => {
                self.aspm = !self.aspm;
                save_i64("aspm", i64::from(self.aspm));
                modes::set_aspm(if self.aspm { 0 } else { 2 });
            }
            ExtraAction::ToggleStandbyNet => {
                self.standby_net = !self.standby_net;
                save_i64("standby_net", i64::from(self.standby_net));
                let val = u32::from(self.standby_net);
                modes::set_connectivity_in_standby(val, val);
            }
            ExtraAction::ToggleShowUsage => {
                self.show_usage = !self.show_usage;
                save_i64("show_usage", i64::from(self.show_usage));
                notify = true;
            }
            ExtraAction::ToggleKillGpuApps => {
                self.kill_gpu_apps = !self.kill_gpu_apps;
                save_i64("kill_gpu_apps", i64::from(self.kill_gpu_apps));
            }
            ExtraAction::ToggleTopmost => {
                self.topmost = !self.topmost;
                save_i64("topmost", i64::from(self.topmost));
                notify = true;
            }
            ExtraAction::ToggleGpuShutdown => {
                self.gpu_shutdown = !self.gpu_shutdown;
                save_i64("gpu_enable_shutdown", i64::from(self.gpu_shutdown));
            }
            ExtraAction::StepClamshell => {
                self.clamshell = !self.clamshell;
                save_i64("clamshell", i64::from(self.clamshell));
                clamshell::apply_clamshell_setting(self.clamshell);
            }
            ExtraAction::StepHibernate => {
                self.hibernate_mins = next_u32_in_cycle(&HIBERNATE_STEPS, self.hibernate_mins);
                modes::set_hibernate_after_mins(self.hibernate_mins);
                self.hibernate_mins = modes::get_hibernate_after_mins();
            }
            ExtraAction::ToggleServices => {
                let enable = self.asus_services == 0;
                if win32::is_elevated() {
                    let target = self.hwnd.0 as usize;
                    std::thread::spawn(move || {
                        let _ = services::set_asus_services_enabled(enable);
                        let h = HWND(target as *mut core::ffi::c_void);
                        unsafe {
                            let _ = PostMessageW(Some(h), WM_APP_SVC_DONE, WPARAM(0), LPARAM(0));
                        }
                    });
                } else {
                    let arg = if enable {
                        "--services-start"
                    } else {
                        "--services-stop"
                    };
                    if win32::run_elevated_self(arg) {
                        unsafe {
                            let _ = SetTimer(Some(self.hwnd), IDT_SVC_REFRESH, 1500, None);
                        }
                    }
                }
            }
            ExtraAction::StopGpuAppsNow => {
                let _ = self.worker_tx.send(HwCommand::StopGpuApps);
            }
            ExtraAction::BatteryReport => {
                std::thread::spawn(battery::open_battery_report);
            }
            ExtraAction::ClearLog => {
                log::clear();
            }
            ExtraAction::OpenLog => {
                let path = log::current_log_path();
                if let Some(parent) = path.parent()
                    && !win32::is_reparse_point(parent)
                    && !win32::is_reparse_point(&path)
                {
                    if !path.exists() {
                        let _ = std::fs::create_dir_all(parent);
                        let _ = std::fs::write(&path, log::snapshot().join("\n"));
                    }
                    win32::shell_open_url(&path.to_string_lossy());
                }
            }
        }
        self.open_drop = None;
        self.rebuild_layout();
        if notify {
            self.notify_parent();
        }
    }

    fn notify_parent(&self) {
        if !self.parent.0.is_null() {
            unsafe {
                let _ = PostMessageW(
                    Some(self.parent),
                    WM_APP_SYNC_FROM_CHILD,
                    WPARAM(1),
                    LPARAM(0),
                );
            }
        }
    }
}

fn save_i64(key: &str, val: i64) {
    if let Ok(mut cfg) = AppConfig::global().lock() {
        cfg.set_i64(key, val);
        let _ = cfg.flush();
    }
}

fn next_in_cycle(steps: &[i64], cur: i64) -> i64 {
    let idx = steps.iter().position(|&v| v == cur).unwrap_or(0);
    steps[(idx + 1) % steps.len()]
}

fn next_u32_in_cycle(steps: &[u32], cur: u32) -> u32 {
    let idx = steps.iter().position(|&v| v == cur).unwrap_or(0);
    steps[(idx + 1) % steps.len()]
}

fn format_timeout(prefix: &str, secs: i64) -> String {
    if secs <= 0 {
        format!("{prefix}: Off")
    } else {
        format!("{prefix}: {secs}s")
    }
}

fn apply_dwm_style(hwnd: HWND, dark: bool) {
    let dark_val: u32 = u32::from(dark);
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
}

fn paint_extra(hwnd: HWND, state: &RefCell<ExtraState>) {
    let Ok(mut st) = state.try_borrow_mut() else {
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return;
    };
    let theme = current_theme();
    let shared = Rc::clone(&st.shared);
    let hovered = st.hovered;
    let hovered_drop = st.hovered_drop_idx;
    let ExtraState {
        ref mut canvas,
        ref cards,
        ref labels,
        ref buttons,
        ref open_drop,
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
            RectF::new(14.0, 7.0, 290.0, 26.0).d2d(),
            "Extra Settings — FX506HF",
            theme.fore_main,
        );

        for (rect, title) in cards {
            fill_round_rect(rt, brush, rect.d2d(), 8.0, theme.card_back);
            draw_round_rect(rt, brush, rect.d2d(), 8.0, 1.0, theme.border_second);
            draw_text(
                rt,
                brush,
                &shared.text.section,
                RectF::new(rect.left + 10.0, rect.top + 7.0, rect.width() - 20.0, 18.0).d2d(),
                title,
                theme.fore_main,
            );
        }

        for (rect, text, muted) in labels {
            let color = if *muted {
                theme.fore_muted
            } else {
                theme.fore_main
            };
            draw_text(rt, brush, &shared.text.small, rect.d2d(), text, color);
        }

        for btn in buttons {
            let is_hov = hovered == Some(btn.id);
            if btn.checkbox {
                let bg = if is_hov {
                    with_alpha(btn.accent, 0.14)
                } else {
                    with_alpha(theme.button_main, 0.0)
                };
                if is_hov {
                    fill_round_rect(rt, brush, btn.rect.d2d(), 5.0, bg);
                }
                let box_rc = RectF::new(btn.rect.left + 2.0, btn.rect.top + 3.0, 15.0, 15.0);
                if btn.active {
                    fill_round_rect(rt, brush, box_rc.d2d(), 4.0, btn.accent);
                    draw_text(
                        rt,
                        brush,
                        &shared.text.small,
                        RectF::new(box_rc.left + 2.0, box_rc.top - 1.0, 14.0, 16.0).d2d(),
                        "✓",
                        theme.fore_main,
                    );
                } else {
                    fill_round_rect(rt, brush, box_rc.d2d(), 4.0, theme.button_main);
                    draw_round_rect(rt, brush, box_rc.d2d(), 4.0, 1.2, theme.border_second);
                }
                draw_text(
                    rt,
                    brush,
                    &shared.text.small,
                    RectF::new(
                        btn.rect.left + 23.0,
                        btn.rect.top + 3.0,
                        btn.rect.width() - 25.0,
                        18.0,
                    )
                    .d2d(),
                    &btn.label,
                    theme.fore_main,
                );
                continue;
            }

            let fill = if btn.active {
                with_alpha(btn.accent, if is_hov { 0.34 } else { 0.24 })
            } else if is_hov {
                with_alpha(btn.accent, 0.14)
            } else {
                theme.button_main
            };
            let border = if btn.active || is_hov {
                btn.accent
            } else {
                theme.border_second
            };
            fill_round_rect(rt, brush, btn.rect.d2d(), 6.0, fill);
            draw_round_rect(
                rt,
                brush,
                btn.rect.d2d(),
                6.0,
                if btn.active { 1.5 } else { 1.0 },
                border,
            );

            if btn.dropdown {
                draw_text(
                    rt,
                    brush,
                    &shared.text.small,
                    RectF::new(
                        btn.rect.left + 8.0,
                        btn.rect.top + 3.0,
                        btn.rect.width() - 24.0,
                        btn.rect.height() - 4.0,
                    )
                    .d2d(),
                    &btn.label,
                    theme.fore_main,
                );
                draw_text(
                    rt,
                    brush,
                    &shared.text.small_right,
                    RectF::new(
                        btn.rect.right - 20.0,
                        btn.rect.top + 3.0,
                        14.0,
                        btn.rect.height() - 4.0,
                    )
                    .d2d(),
                    "▾",
                    theme.fore_muted,
                );
            } else {
                draw_text(
                    rt,
                    brush,
                    &shared.text.body_center,
                    btn.rect.d2d(),
                    &btn.label,
                    theme.fore_main,
                );
            }
        }

        if let Some(drop) = open_drop {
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
                        row_rc.top + 2.0,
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

unsafe extern "system" fn extra_wndproc(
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
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<ExtraState>;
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
                    .map(|st| st.hovered.is_some() || st.hovered_drop_idx.is_some())
                    .unwrap_or(false);
                if let Ok(cur) =
                    unsafe { LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) }
                {
                    unsafe {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SIZE => {
            if let Ok(mut st) = state.try_borrow_mut() {
                st.canvas.drop_target();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_extra(hwnd, state);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == IDT_SVC_REFRESH {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_SVC_REFRESH);
                }
                {
                    let mut st = state.borrow_mut();
                    st.asus_services = services::asus_services_running();
                    st.rebuild_layout();
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_APP_SVC_DONE => {
            {
                let mut st = state.borrow_mut();
                st.asus_services = services::asus_services_running();
                st.rebuild_layout();
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), IDT_SVC_REFRESH);
            }
            if let Ok(mut st) = state.try_borrow_mut() {
                st.visible = false;
                st.open_drop = None;
                st.canvas.drop_target();
                st.notify_parent();
            }
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (dx, dy) = {
                let st = state.borrow();
                let s = st.dpi_scale();
                (
                    (lparam.0 & 0xFFFF) as i16 as f32 / s,
                    ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s,
                )
            };
            let mut changed = false;
            {
                let mut st = state.borrow_mut();
                if let Some(ref drop) = st.open_drop {
                    let hit = if drop.rect.contains(dx, dy) {
                        let idx = ((dy - drop.rect.top - 4.0) / DROP_ROW_H).floor() as isize;
                        if idx >= 0 && (idx as usize) < drop.items.len() {
                            Some(idx as usize)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if st.hovered_drop_idx != hit {
                        st.hovered_drop_idx = hit;
                        changed = true;
                    }
                    if st.hovered.is_some() {
                        st.hovered = None;
                        changed = true;
                    }
                } else {
                    let hit = st
                        .buttons
                        .iter()
                        .find(|b| b.rect.contains(dx, dy))
                        .map(|b| b.id);
                    if st.hovered != hit {
                        st.hovered = hit;
                        changed = true;
                    }
                }
            }
            if changed {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (dx, dy) = {
                let st = state.borrow();
                let s = st.dpi_scale();
                (
                    (lparam.0 & 0xFFFF) as i16 as f32 / s,
                    ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s,
                )
            };

            enum ClickResult {
                CloseWindow,
                DragHeader,
                Redraw,
                None,
            }

            let res = {
                let mut st = state.borrow_mut();
                if let Some((kind, drop_rc, item_count)) = st
                    .open_drop
                    .as_ref()
                    .map(|d| (d.kind, d.rect, d.items.len()))
                {
                    if drop_rc.contains(dx, dy) {
                        let idx = ((dy - drop_rc.top - 4.0) / DROP_ROW_H).floor() as isize;
                        if idx >= 0 && (idx as usize) < item_count {
                            st.apply_dropdown_choice(kind, idx as usize);
                        }
                        ClickResult::Redraw
                    } else {
                        st.open_drop = None;
                        ClickResult::Redraw
                    }
                } else if let Some(action) = st
                    .buttons
                    .iter()
                    .find(|b| b.rect.contains(dx, dy))
                    .map(|b| b.id)
                {
                    if action == ExtraAction::Close {
                        st.visible = false;
                        st.canvas.drop_target();
                        st.notify_parent();
                        ClickResult::CloseWindow
                    } else {
                        st.handle_action(action);
                        ClickResult::Redraw
                    }
                } else if dy <= 38.0 {
                    ClickResult::DragHeader
                } else {
                    ClickResult::None
                }
            };

            match res {
                ClickResult::CloseWindow => unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_SVC_REFRESH);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                },
                ClickResult::DragHeader => unsafe {
                    let _ = SendMessageW(
                        hwnd,
                        WM_NCLBUTTONDOWN,
                        Some(WPARAM(HTCAPTION as usize)),
                        Some(LPARAM(0)),
                    );
                },
                ClickResult::Redraw => unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                },
                ClickResult::None => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), IDT_SVC_REFRESH);
                drop(Rc::from_raw(ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
