use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{
    COLORREF, CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GWLP_USERDATA,
    GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_SIZEALL, KillTimer, LWA_ALPHA,
    LoadCursorW, PostMessageW, RegisterClassExW, SPI_GETWORKAREA, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursor,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
    ShowWindow, SystemParametersInfoW, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT, WM_SETCURSOR, WM_SIZE,
    WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PWSTR, w};

use crate::acpi::AcpiBackend;
use crate::acpi::constants::{FX506HF_FAN_MAX_CPU, FX506HF_FAN_MAX_GPU};
use crate::config::AppConfig;
use crate::features::nvidia::NvmlBackend;
use crate::features::sensors::{self, CpuUsageTracker, SensorSnapshot};
use crate::ui::d2d::{
    D2dShared, HwndCanvas, TextStyles, draw_round_rect, draw_text, fill_round_rect,
};
use crate::ui::etw_fps::EtwFpsMonitor;
use crate::ui::power_window::WM_APP_SYNC_FROM_CHILD;
use crate::ui::theme::{rgba, with_alpha};
use crate::ui::widgets::RectF;

const IDT_OVERLAY: usize = 301;
const IDT_DRAG_POLL: usize = 302;
const HISTORY_LEN: usize = 48;
const WM_CAPTURECHANGED_MSG: u32 = 0x0215;

pub const DEFAULT_CPU_COLOR: u32 = 0x003C_DCFF;
pub const DEFAULT_GPU_COLOR: u32 = 0x0000_FF50;
pub const DEFAULT_ALPHA: u8 = 216;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    Default = 0,
    Light = 1,
    Full = 2,
    Complete = 3,
}

impl OverlayMode {
    pub fn from_i64(v: i64) -> Self {
        match v {
            1 => Self::Light,
            2 => Self::Full,
            3 => Self::Complete,
            _ => Self::Default,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Light => Self::Default,
            Self::Default => Self::Full,
            Self::Full => Self::Complete,
            Self::Complete => Self::Light,
        }
    }
}

#[derive(Clone, Copy)]
pub struct OverlayBlocks {
    pub fps: bool,
    pub temp: bool,
    pub fans: bool,
    pub chart: bool,
    pub power: bool,
    pub usage: bool,
    pub ram: bool,
    pub battery: bool,
    pub labels: bool,
    pub inline: bool,
}

pub fn mode_key(base: &str, mode: OverlayMode) -> String {
    let idx = mode as i32;
    if idx == 0 {
        base.to_string()
    } else {
        format!("{base}_{idx}")
    }
}

pub fn default_block_for_mode(key: &str, mode: OverlayMode) -> bool {
    match (mode, key) {
        (_, "overlay_show_fps") => true,
        (_, "overlay_show_temp") => true,
        (_, "overlay_show_power") => true,
        (OverlayMode::Light, _) => false,
        (OverlayMode::Default, "overlay_show_fans" | "overlay_show_chart") => true,
        (OverlayMode::Default, _) => false,
        (OverlayMode::Full, "overlay_show_fans" | "overlay_show_chart" | "overlay_show_usage") => {
            true
        }
        (OverlayMode::Full, _) => false,
        (OverlayMode::Complete, _) => true,
    }
}

pub fn is_block_shown(key: &str, mode: OverlayMode) -> bool {
    if key == "overlay_names" || key == "overlay_inline" {
        return AppConfig::global()
            .lock()
            .map(|c| {
                let def = i64::from(key == "overlay_names" && mode == OverlayMode::Complete);
                c.get_i64(&mode_key(key, mode), def) != 0
            })
            .unwrap_or(false);
    }
    let def = default_block_for_mode(key, mode);
    AppConfig::global()
        .lock()
        .map(|c| c.get_i64(&mode_key(key, mode), i64::from(def)) != 0)
        .unwrap_or(def)
}

impl OverlayBlocks {
    pub fn load(mode: OverlayMode) -> Self {
        Self {
            fps: is_block_shown("overlay_show_fps", mode),
            temp: is_block_shown("overlay_show_temp", mode),
            fans: is_block_shown("overlay_show_fans", mode),
            chart: is_block_shown("overlay_show_chart", mode),
            power: is_block_shown("overlay_show_power", mode),
            usage: is_block_shown("overlay_show_usage", mode),
            ram: is_block_shown("overlay_show_ram", mode),
            battery: is_block_shown("overlay_show_battery", mode),
            labels: is_block_shown("overlay_names", mode),
            inline: is_block_shown("overlay_inline", mode),
        }
    }
}

fn format_inline_segments(
    blocks: OverlayBlocks,
    fps: f64,
    snap: Option<&SensorSnapshot>,
) -> (
    Option<String>,
    String,
    String,
    Option<String>,
    Option<String>,
) {
    let fps_seg = blocks.fps.then(|| {
        if fps >= 1.0 {
            format!("{:.0} FPS", fps.round())
        } else {
            "-- FPS".into()
        }
    });

    let Some(s) = snap else {
        return (fps_seg, "CPU --".into(), "GPU --".into(), None, None);
    };

    let mut cpu_parts = Vec::new();
    cpu_parts.push(if blocks.labels { "i5-11400H" } else { "CPU" }.to_string());
    if blocks.usage
        && let Some(u) = s.cpu_usage_pct
    {
        cpu_parts.push(format!("{u}%"));
    }
    if blocks.temp
        && let Some(t) = s.cpu_temp_c
    {
        cpu_parts.push(format!("{t:.0}°"));
    }
    if blocks.fans
        && let Some(f) = sensors::format_fan_speed(s.cpu_fan_raw, FX506HF_FAN_MAX_CPU, true)
    {
        cpu_parts.push(f);
    }

    let mut gpu_parts = Vec::new();
    gpu_parts.push(if blocks.labels { "RTX 2050" } else { "GPU" }.to_string());
    if s.gpu.asleep {
        gpu_parts.push("Asleep".into());
    } else {
        if blocks.usage
            && let Some(u) = s.gpu.gpu_util_pct
        {
            gpu_parts.push(format!("{u}%"));
        }
        if blocks.temp
            && let Some(t) = s.gpu.temp_c
        {
            gpu_parts.push(format!("{t}°"));
        }
        if blocks.power
            && let Some(w) = s.gpu.power_w
        {
            gpu_parts.push(format!("{w:.1}W"));
        }
        if blocks.fans
            && let Some(f) = sensors::format_fan_speed(s.gpu_fan_raw, FX506HF_FAN_MAX_GPU, true)
        {
            gpu_parts.push(f);
        }
    }

    let ram_seg = blocks.ram.then(|| {
        s.ram_pct
            .map(|p| format!("RAM {p}%"))
            .unwrap_or_else(|| "RAM --".into())
    });

    let bat_seg = blocks.battery.then(|| {
        let p = s
            .battery
            .percent
            .map(|pct| format!("Bat {pct}%"))
            .unwrap_or_else(|| "Bat --".into());
        match s.battery.discharge_watts_x100 {
            Some(w) if w > 0 => format!("{p} +{:.1}W", w as f32 / 100.0),
            Some(w) if w < 0 => format!("{p} -{:.1}W", (-w) as f32 / 100.0),
            _ => p,
        }
    });

    (
        fps_seg,
        cpu_parts.join(" "),
        gpu_parts.join(" "),
        ram_seg,
        bat_seg,
    )
}

pub fn overlay_dip_size(
    blocks: OverlayBlocks,
    scale_pct: i64,
    snap: Option<&SensorSnapshot>,
    fps: f64,
) -> (f32, f32) {
    let scale = (scale_pct.clamp(50, 180) as f32) / 100.0;
    if blocks.inline {
        let (fps_s, cpu_s, gpu_s, ram_s, bat_s) = format_inline_segments(blocks, fps, snap);
        let mut w = 22.0f32;
        if let Some(ref f) = fps_s {
            w += (f.chars().count() as f32) * 7.2 + 14.0;
        }
        w += (cpu_s.chars().count() as f32) * 6.8 + 14.0;
        w += (gpu_s.chars().count() as f32) * 6.8 + 14.0;
        if blocks.chart {
            w += 94.0;
        }
        if let Some(ref r) = ram_s {
            w += (r.chars().count() as f32) * 7.0 + 14.0;
        }
        if let Some(ref b) = bat_s {
            w += (b.chars().count() as f32) * 7.0 + 10.0;
        }
        return ((w.max(180.0) * scale).round(), (32.0 * scale).round());
    }

    let mut base_w = 24.0f32; // left 12 + right 12 padding
    if blocks.fps {
        base_w += 54.0;
    }
    if blocks.labels {
        base_w += 84.0;
    }
    if blocks.temp || blocks.fans {
        base_w += match (blocks.temp, blocks.fans) {
            (true, true) => 136.0,
            (false, true) => 106.0,
            _ => 72.0,
        };
    }
    if blocks.chart {
        base_w += 120.0;
    }
    if blocks.power {
        base_w += 58.0;
    }
    if blocks.usage {
        base_w += 50.0;
    }
    if blocks.ram {
        base_w += 78.0;
    }
    if blocks.battery {
        base_w += 68.0;
    }
    base_w = base_w.max(156.0);
    ((base_w * scale).round(), (54.0 * scale).round())
}

struct OverlayState {
    hwnd: HWND,
    notify_hwnd: HWND,
    shared: Rc<D2dShared>,
    scaled_text: Option<(i64, TextStyles)>,
    canvas: HwndCanvas,
    acpi: Arc<dyn AcpiBackend>,
    nvml: Arc<dyn NvmlBackend>,
    cpu_tracker: CpuUsageTracker,
    etw: EtwFpsMonitor,
    visible: bool,
    auto_hidden: bool,
    interactive: bool,
    dragging: bool,
    drag_cursor_start: POINT,
    drag_win_start: POINT,
    mode: OverlayMode,
    blocks: OverlayBlocks,
    game_only: bool,
    scale_pct: i64,
    alpha: u8,
    cpu_color: u32,
    gpu_color: u32,
    cpu_history: VecDeque<f32>,
    gpu_history: VecDeque<f32>,
    fps: f64,
    etw_available: bool,
    snapshot: Option<SensorSnapshot>,
}

pub struct HardwareOverlay {
    hwnd: HWND,
    state: Rc<RefCell<OverlayState>>,
}

impl HardwareOverlay {
    pub fn create(
        shared: Rc<D2dShared>,
        acpi: Arc<dyn AcpiBackend>,
        nvml: Arc<dyn NvmlBackend>,
    ) -> Option<Self> {
        let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
            return None;
        };
        let class_name = w!("RustHelperOverlayClass");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_wndproc),
            hInstance: hinst.into(),
            hCursor: arrow,
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&raw const wc) };

        let state = Rc::new(RefCell::new(OverlayState {
            hwnd: HWND::default(),
            notify_hwnd: HWND::default(),
            shared,
            scaled_text: None,
            canvas: HwndCanvas::new(),
            acpi,
            nvml,
            cpu_tracker: CpuUsageTracker::new(),
            etw: EtwFpsMonitor::new(),
            visible: false,
            auto_hidden: false,
            interactive: false,
            dragging: false,
            drag_cursor_start: POINT::default(),
            drag_win_start: POINT::default(),
            mode: OverlayMode::Default,
            blocks: OverlayBlocks::load(OverlayMode::Default),
            game_only: false,
            scale_pct: 100,
            alpha: DEFAULT_ALPHA,
            cpu_color: DEFAULT_CPU_COLOR,
            gpu_color: DEFAULT_GPU_COLOR,
            cpu_history: VecDeque::from(vec![0.0; HISTORY_LEN]),
            gpu_history: VecDeque::from(vec![0.0; HISTORY_LEN]),
            fps: 0.0,
            etw_available: false,
            snapshot: None,
        }));

        let raw = Rc::into_raw(Rc::clone(&state));
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                class_name,
                w!("Rust Helper Overlay"),
                WS_POPUP,
                16,
                16,
                390,
                54,
                None,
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

        let round_pref: u32 = 2;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const round_pref).cast(),
                4,
            );
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), DEFAULT_ALPHA, LWA_ALPHA);
        }

        state.borrow_mut().hwnd = hwnd;
        Some(Self { hwnd, state })
    }

    pub fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    pub fn set_notify_hwnd(&self, hwnd: HWND) {
        self.state.borrow_mut().notify_hwnd = hwnd;
    }

    pub fn refresh_settings(&self) {
        let (visible, alpha, px_w, px_h, auto_hidden) = {
            let mut st = self.state.borrow_mut();
            st.reload_config();
            st.canvas.drop_target();
            let (pw, ph) = st.compute_pixel_size();
            (st.visible, st.alpha, pw, ph, st.auto_hidden)
        };
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
            if visible {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    px_w,
                    px_h,
                    SWP_NOACTIVATE | SWP_NOMOVE,
                );
                let _ = ShowWindow(
                    self.hwnd,
                    if auto_hidden {
                        SW_HIDE
                    } else {
                        SW_SHOWNOACTIVATE
                    },
                );
                if !auto_hidden {
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
            }
        }
    }

    pub fn show(&self) {
        let (x, y, px_w, px_h, alpha, should_show_now) = {
            let mut st = self.state.borrow_mut();
            if st.visible {
                return;
            }
            st.reload_config();
            st.visible = true;
            st.interactive = false;
            st.dragging = false;
            let pid = foreground_pid();
            st.etw_available = st.etw.start(pid);
            st.refresh_tick();
            st.canvas.drop_target();
            let rect = st.compute_window_rect();
            (rect.0, rect.1, rect.2, rect.3, st.alpha, !st.auto_hidden)
        };

        set_click_through(self.hwnd, true);
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                px_w,
                px_h,
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(
                self.hwnd,
                if should_show_now {
                    SW_SHOWNOACTIVATE
                } else {
                    SW_HIDE
                },
            );
            let _ = SetTimer(Some(self.hwnd), IDT_OVERLAY, 1000, None);
            let _ = SetTimer(Some(self.hwnd), IDT_DRAG_POLL, 120, None);
            if should_show_now {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    pub fn hide(&self) {
        {
            let mut st = self.state.borrow_mut();
            if !st.visible {
                return;
            }
            st.visible = false;
            st.auto_hidden = false;
            st.dragging = false;
            st.interactive = false;
            st.fps = 0.0;
            st.etw.stop();
            st.canvas.drop_target();
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), IDT_OVERLAY);
            let _ = KillTimer(Some(self.hwnd), IDT_DRAG_POLL);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn toggle(&self) -> bool {
        if self.is_visible() {
            self.hide();
            false
        } else {
            self.show();
            true
        }
    }
}

impl Drop for HardwareOverlay {
    fn drop(&mut self) {
        self.hide();
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

impl OverlayState {
    fn reload_config(&mut self) {
        if let Ok(cfg) = AppConfig::global().lock() {
            self.mode = OverlayMode::from_i64(cfg.get_i64("overlay_mode", 0));
            self.game_only = cfg.get_bool("overlay_game_only");
            self.scale_pct = cfg.get_i64("overlay_scale", 100).clamp(50, 180);
            self.alpha = cfg
                .get_i64("overlay_alpha", i64::from(DEFAULT_ALPHA))
                .clamp(60, 255) as u8;
            self.cpu_color = cfg.get_i64("overlay_color_cpu", i64::from(DEFAULT_CPU_COLOR)) as u32;
            self.gpu_color = cfg.get_i64("overlay_color_gpu", i64::from(DEFAULT_GPU_COLOR)) as u32;
        }
        self.blocks = OverlayBlocks::load(self.mode);
    }

    fn dpi_scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0
    }

    fn compute_pixel_size(&self) -> (i32, i32) {
        let (dip_w, dip_h) = overlay_dip_size(
            self.blocks,
            self.scale_pct,
            self.snapshot.as_ref(),
            self.fps,
        );
        let dpi = self.dpi_scale();
        ((dip_w * dpi).round() as i32, (dip_h * dpi).round() as i32)
    }

    fn compute_window_rect(&self) -> (i32, i32, i32, i32) {
        let (px_w, px_h) = self.compute_pixel_size();
        let mut work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&raw mut work).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
        let (saved_x, saved_y) = AppConfig::global()
            .lock()
            .map(|c| {
                (
                    c.get_i64("overlay_x", 16) as i32,
                    c.get_i64("overlay_y", 16) as i32,
                )
            })
            .unwrap_or((16, 16));
        let x = saved_x.clamp(work.left + 4, (work.right - px_w - 4).max(work.left + 4));
        let y = saved_y.clamp(work.top + 4, (work.bottom - px_h - 4).max(work.top + 4));
        (x, y, px_w, px_h)
    }

    fn refresh_tick(&mut self) {
        let pid = foreground_pid();
        let is_desktop = self.game_only && is_desktop_process(pid);
        self.auto_hidden = is_desktop;

        if self.etw_available {
            self.etw.set_target_pid(if is_desktop { 0 } else { pid });
            if !is_desktop {
                self.etw.flush();
                self.fps = self.etw.sample_fps();
            } else {
                self.fps = 0.0;
            }
        } else {
            self.fps = 0.0;
        }

        if is_desktop {
            return;
        }

        let snap = sensors::read_sensors(
            self.acpi.as_ref(),
            self.nvml.as_ref(),
            &mut self.cpu_tracker,
        );
        let cpu_v = snap.cpu_usage_pct.unwrap_or(0) as f32;
        let gpu_v = if snap.gpu.asleep {
            0.0
        } else {
            snap.gpu.gpu_util_pct.unwrap_or(0) as f32
        };
        push_history(&mut self.cpu_history, cpu_v);
        push_history(&mut self.gpu_history, gpu_v);
        self.snapshot = Some(snap);
    }
}

pub fn push_history(ring: &mut VecDeque<f32>, val: f32) {
    if ring.len() >= HISTORY_LEN {
        ring.pop_front();
    }
    ring.push_back(val.clamp(0.0, 100.0));
}

fn foreground_pid() -> u32 {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return 0;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
    }
    pid
}

fn is_desktop_process(pid: u32) -> bool {
    if pid <= 4 {
        return true;
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok.is_err() {
        return false;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let exe = full
        .rsplit('\\')
        .next()
        .unwrap_or("")
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE");
    matches!(
        exe.to_ascii_lowercase().as_str(),
        "explorer"
            | "chrome"
            | "msedge"
            | "brave"
            | "firefox"
            | "windowsterminal"
            | "powershell"
            | "pwsh"
            | "cmd"
            | "code"
            | "notepad"
            | "taskmgr"
            | "systemsettings"
            | "shellexperiencehost"
            | "searchhost"
            | "rusthelper"
    )
}

fn drag_keys_down() -> bool {
    unsafe {
        GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0 && GetAsyncKeyState(i32::from(VK_SHIFT.0)) < 0
    }
}

fn set_click_through(hwnd: HWND, click_through: bool) {
    let cur = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    let next = if click_through {
        cur | WS_EX_TRANSPARENT.0 as i32
    } else {
        cur & !(WS_EX_TRANSPARENT.0 as i32)
    };
    if next != cur {
        unsafe {
            SetWindowLongW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

fn packed_to_d2d(packed: u32) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
    rgba(
        ((packed >> 16) & 0xFF) as u8,
        ((packed >> 8) & 0xFF) as u8,
        (packed & 0xFF) as u8,
        1.0,
    )
}

fn paint_overlay(hwnd: HWND, state: &RefCell<OverlayState>) {
    let Ok(mut st) = state.try_borrow_mut() else {
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return;
    };

    let shared = Rc::clone(&st.shared);
    let blocks = st.blocks;
    let interactive = st.interactive;
    let fps = st.fps;
    let scale_pct = st.scale_pct.clamp(50, 180);
    let scale = (scale_pct as f32) / 100.0;
    if scale_pct == 100 {
        st.scaled_text = None;
    } else if st
        .scaled_text
        .as_ref()
        .is_none_or(|(cached, _)| *cached != scale_pct)
        && let Ok(styles) = shared.build_scaled_styles(scale)
    {
        st.scaled_text = Some((scale_pct, styles));
    }
    let text_styles: TextStyles = match st.scaled_text {
        Some((_, ref s)) => TextStyles {
            title: s.title.clone(),
            section: s.section.clone(),
            body: s.body.clone(),
            body_center: s.body_center.clone(),
            small: s.small.clone(),
            small_right: s.small_right.clone(),
        },
        None => TextStyles {
            title: shared.text.title.clone(),
            section: shared.text.section.clone(),
            body: shared.text.body.clone(),
            body_center: shared.text.body_center.clone(),
            small: shared.text.small.clone(),
            small_right: shared.text.small_right.clone(),
        },
    };
    let snap = st.snapshot.clone();
    let (base_w, base_h) = overlay_dip_size(blocks, st.scale_pct, snap.as_ref(), fps);
    let cpu_hist: Vec<f32> = st.cpu_history.iter().copied().collect();
    let gpu_hist: Vec<f32> = st.gpu_history.iter().copied().collect();
    let cpu_col = packed_to_d2d(st.cpu_color);
    let gpu_col = packed_to_d2d(st.gpu_color);

    if let Ok((rt, brush)) = st.canvas.ensure_target(&shared, hwnd) {
        let bg = if interactive {
            rgba(18, 26, 40, 0.96)
        } else {
            rgba(10, 12, 18, 0.95)
        };
        let border = if interactive {
            rgba(56, 189, 248, 0.92)
        } else {
            rgba(60, 72, 92, 0.85)
        };
        let text_col = rgba(241, 245, 249, 1.0);
        let muted_col = rgba(148, 163, 184, 1.0);

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&raw const bg));
        }

        let box_rc = RectF::new(1.0, 1.0, base_w - 2.0, base_h - 2.0);
        draw_round_rect(rt, brush, box_rc.d2d(), 6.0 * scale, 1.2, border);

        if blocks.inline {
            let (fps_s, cpu_s, gpu_s, ram_s, bat_s) =
                format_inline_segments(blocks, fps, snap.as_ref());
            let mut x = 11.0 * scale;
            let y = 7.0 * scale;
            let h = 18.0 * scale;

            if let Some(f) = fps_s {
                let w = ((f.chars().count() as f32) * 7.2 + 8.0) * scale;
                let fps_col = if fps >= 30.0 { gpu_col } else { text_col };
                draw_text(
                    rt,
                    brush,
                    &text_styles.small,
                    RectF::new(x, y, w, h).d2d(),
                    &f,
                    fps_col,
                );
                x += w + 6.0 * scale;
            }

            let cpu_w = ((cpu_s.chars().count() as f32) * 6.8 + 8.0) * scale;
            draw_text(
                rt,
                brush,
                &text_styles.small,
                RectF::new(x, y, cpu_w, h).d2d(),
                &cpu_s,
                cpu_col,
            );
            x += cpu_w + 6.0 * scale;

            let gpu_w = ((gpu_s.chars().count() as f32) * 6.8 + 8.0) * scale;
            draw_text(
                rt,
                brush,
                &text_styles.small,
                RectF::new(x, y, gpu_w, h).d2d(),
                &gpu_s,
                gpu_col,
            );
            x += gpu_w + 6.0 * scale;

            if blocks.chart {
                let cw = 84.0 * scale;
                let ch = 18.0 * scale;
                let crc = RectF::new(x, y, cw, ch);
                fill_round_rect(
                    rt,
                    brush,
                    crc.d2d(),
                    3.0,
                    with_alpha(rgba(255, 255, 255, 1.0), 0.05),
                );
                draw_sparkline(rt, brush, crc, &cpu_hist, cpu_col);
                draw_sparkline(rt, brush, crc, &gpu_hist, gpu_col);
                x += cw + 10.0 * scale;
            }

            if let Some(r) = ram_s {
                let rw = ((r.chars().count() as f32) * 7.0 + 8.0) * scale;
                draw_text(
                    rt,
                    brush,
                    &text_styles.small,
                    RectF::new(x, y, rw, h).d2d(),
                    &r,
                    text_col,
                );
                x += rw + 6.0 * scale;
            }

            if let Some(b) = bat_s {
                let bw = ((b.chars().count() as f32) * 7.0 + 8.0) * scale;
                draw_text(
                    rt,
                    brush,
                    &text_styles.small,
                    RectF::new(x, y, bw, h).d2d(),
                    &b,
                    muted_col,
                );
            }
        } else {
            let mut x = 12.0 * scale;
            let row1_y = 8.0 * scale;
            let row2_y = 28.0 * scale;

            if blocks.fps {
                let fps_str = if fps >= 1.0 {
                    format!("{:.0}", fps.round())
                } else {
                    "--".into()
                };
                let fps_col = if fps >= 30.0 { gpu_col } else { text_col };
                draw_text(
                    rt,
                    brush,
                    &text_styles.section,
                    RectF::new(x, row1_y, 44.0 * scale, 18.0 * scale).d2d(),
                    &fps_str,
                    fps_col,
                );
                draw_text(
                    rt,
                    brush,
                    &text_styles.small,
                    RectF::new(x, row2_y, 44.0 * scale, 16.0 * scale).d2d(),
                    "FPS",
                    muted_col,
                );
                x += 54.0 * scale;
            }

            if blocks.labels {
                draw_text(
                    rt,
                    brush,
                    &text_styles.small,
                    RectF::new(x, row1_y, 80.0 * scale, 18.0 * scale).d2d(),
                    "i5-11400H",
                    cpu_col,
                );
                draw_text(
                    rt,
                    brush,
                    &text_styles.small,
                    RectF::new(x, row2_y, 80.0 * scale, 18.0 * scale).d2d(),
                    "RTX 2050",
                    gpu_col,
                );
                x += 84.0 * scale;
            }

            if let Some(ref s) = snap {
                if blocks.temp || blocks.fans {
                    let col_w = match (blocks.temp, blocks.fans) {
                        (true, true) => 128.0,
                        (false, true) => 98.0,
                        _ => 64.0,
                    } * scale;
                    let cpu_t = if blocks.temp {
                        s.cpu_temp_c
                            .map(|c| format!("{:.0}°", c))
                            .unwrap_or_else(|| "--°".into())
                    } else {
                        String::new()
                    };
                    let cpu_f = if blocks.fans {
                        sensors::format_fan_speed(s.cpu_fan_raw, FX506HF_FAN_MAX_CPU, true)
                            .map(|f| format!(" {f}"))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let cpu_str = format!("CPU {cpu_t}{cpu_f}");

                    let gpu_str = if s.gpu.asleep {
                        "GPU Asleep".into()
                    } else {
                        let gt = if blocks.temp {
                            s.gpu
                                .temp_c
                                .map(|c| format!("{c}°"))
                                .unwrap_or_else(|| "--°".into())
                        } else {
                            String::new()
                        };
                        let gf = if blocks.fans {
                            sensors::format_fan_speed(s.gpu_fan_raw, FX506HF_FAN_MAX_GPU, true)
                                .map(|f| format!(" {f}"))
                                .unwrap_or_default()
                        } else {
                            String::new()
                        };
                        format!("GPU {gt}{gf}")
                    };

                    draw_text(
                        rt,
                        brush,
                        &text_styles.small,
                        RectF::new(x, row1_y, col_w, 18.0 * scale).d2d(),
                        &cpu_str,
                        cpu_col,
                    );
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small,
                        RectF::new(x, row2_y, col_w, 18.0 * scale).d2d(),
                        &gpu_str,
                        gpu_col,
                    );
                    x += col_w + 8.0 * scale;
                }

                if blocks.chart {
                    let chart_w = 110.0 * scale;
                    let chart_rc = RectF::new(x, 9.0 * scale, chart_w, 36.0 * scale);
                    fill_round_rect(
                        rt,
                        brush,
                        chart_rc.d2d(),
                        4.0,
                        with_alpha(rgba(255, 255, 255, 1.0), 0.05),
                    );
                    draw_sparkline(rt, brush, chart_rc, &cpu_hist, cpu_col);
                    draw_sparkline(rt, brush, chart_rc, &gpu_hist, gpu_col);
                    x += chart_w + 10.0 * scale;
                }

                if blocks.power {
                    let gpu_pw = if s.gpu.asleep {
                        "--".into()
                    } else {
                        s.gpu
                            .power_w
                            .map(|w| format!("{w:.1}W"))
                            .unwrap_or_else(|| "--".into())
                    };
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small_right,
                        RectF::new(x, row1_y, 50.0 * scale, 18.0 * scale).d2d(),
                        "dGPU",
                        muted_col,
                    );
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small_right,
                        RectF::new(x, row2_y, 50.0 * scale, 18.0 * scale).d2d(),
                        &gpu_pw,
                        gpu_col,
                    );
                    x += 58.0 * scale;
                }

                if blocks.usage {
                    let cu = s
                        .cpu_usage_pct
                        .map(|p| format!("{p:>3}%"))
                        .unwrap_or_else(|| " --%".into());
                    let gu = if s.gpu.asleep {
                        "  0%".into()
                    } else {
                        s.gpu
                            .gpu_util_pct
                            .map(|p| format!("{p:>3}%"))
                            .unwrap_or_else(|| " --%".into())
                    };
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small_right,
                        RectF::new(x, row1_y, 42.0 * scale, 18.0 * scale).d2d(),
                        &cu,
                        cpu_col,
                    );
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small_right,
                        RectF::new(x, row2_y, 42.0 * scale, 18.0 * scale).d2d(),
                        &gu,
                        gpu_col,
                    );
                    x += 50.0 * scale;
                }

                if blocks.ram {
                    let ram_top = s
                        .ram_pct
                        .map(|p| format!("RAM {p}%"))
                        .unwrap_or_else(|| "RAM --".into());
                    let ram_bot = s
                        .ram_used_mb
                        .map(|mb| format!("{:.1} GB", mb as f32 / 1024.0))
                        .unwrap_or_default();
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small,
                        RectF::new(x, row1_y, 70.0 * scale, 18.0 * scale).d2d(),
                        &ram_top,
                        text_col,
                    );
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small,
                        RectF::new(x, row2_y, 70.0 * scale, 18.0 * scale).d2d(),
                        &ram_bot,
                        muted_col,
                    );
                    x += 78.0 * scale;
                }

                if blocks.battery {
                    let bat_pct = s
                        .battery
                        .percent
                        .map(|p| format!("Bat {p}%"))
                        .unwrap_or_else(|| "Bat --".into());
                    let bat_w = match s.battery.discharge_watts_x100 {
                        Some(w) if w > 0 => format!("+{:.1}W", w as f32 / 100.0),
                        Some(w) if w < 0 => format!("-{:.1}W", (-w) as f32 / 100.0),
                        _ => if s.battery.ac_online { "AC" } else { "DC" }.into(),
                    };
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small,
                        RectF::new(x, row1_y, 60.0 * scale, 18.0 * scale).d2d(),
                        &bat_pct,
                        text_col,
                    );
                    draw_text(
                        rt,
                        brush,
                        &text_styles.small,
                        RectF::new(x, row2_y, 60.0 * scale, 18.0 * scale).d2d(),
                        &bat_w,
                        muted_col,
                    );
                }
            } else {
                draw_text(
                    rt,
                    brush,
                    &text_styles.small,
                    RectF::new(x, row1_y, 120.0 * scale, 18.0 * scale).d2d(),
                    "Reading sensors...",
                    muted_col,
                );
            }
        }

        if unsafe { rt.EndDraw(None, None) }.is_err() {
            st.canvas.drop_target();
        }
    }
    let _ = unsafe { ValidateRect(Some(hwnd), None) };
}

fn draw_sparkline(
    rt: &windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    rect: RectF,
    values: &[f32],
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
) {
    if values.is_empty() {
        return;
    }
    let step = rect.width() / values.len() as f32;
    let bar_w = (step - 0.6).max(1.2);
    let fill_col = with_alpha(color, 0.25);
    let usable_h = (rect.height() - 4.0).max(4.0);
    for (i, &val) in values.iter().enumerate() {
        let h = (val.clamp(0.0, 100.0) / 100.0) * usable_h;
        let x = rect.left + (i as f32) * step;
        let top = rect.bottom - 2.0 - h;
        if h >= 1.0 {
            let area = RectF::new(x, top, bar_w, h).d2d();
            unsafe {
                brush.SetColor(&raw const fill_col);
                rt.FillRectangle(&raw const area, brush);
            }
        }
        let cap = RectF::new(x, top, bar_w, 1.8).d2d();
        unsafe {
            brush.SetColor(&raw const color);
            rt.FillRectangle(&raw const cap, brush);
        }
    }
}

unsafe extern "system" fn overlay_wndproc(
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
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<OverlayState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                let dragging = state.try_borrow().map(|s| s.dragging).unwrap_or(false);
                let cur = if dragging { IDC_SIZEALL } else { IDC_HAND };
                if let Ok(c) = unsafe { LoadCursorW(None, cur) } {
                    unsafe {
                        SetCursor(Some(c));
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
            paint_overlay(hwnd, state);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == IDT_OVERLAY {
                let (visible, auto_hidden, px_w, px_h, need_resize) = {
                    let mut st = state.borrow_mut();
                    let was_inline = st.blocks.inline;
                    if st.visible {
                        st.refresh_tick();
                    }
                    let (pw, ph) = st.compute_pixel_size();
                    let mut rc = RECT::default();
                    let resized = if unsafe { GetWindowRect(hwnd, &raw mut rc) }.is_ok() {
                        (rc.right - rc.left) != pw || (rc.bottom - rc.top) != ph
                    } else {
                        was_inline
                    };
                    if resized || st.auto_hidden {
                        st.canvas.drop_target();
                    }
                    (st.visible, st.auto_hidden, pw, ph, resized)
                };
                if visible {
                    unsafe {
                        if need_resize && !auto_hidden {
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                0,
                                0,
                                px_w,
                                px_h,
                                SWP_NOACTIVATE | SWP_NOMOVE,
                            );
                        }
                        let _ = ShowWindow(
                            hwnd,
                            if auto_hidden {
                                SW_HIDE
                            } else {
                                SW_SHOWNOACTIVATE
                            },
                        );
                        if !auto_hidden {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
            } else if wparam.0 == IDT_DRAG_POLL {
                let keys = drag_keys_down();
                let changed = {
                    let mut st = state.borrow_mut();
                    let next = keys || st.dragging;
                    if st.interactive != next {
                        st.interactive = next;
                        Some(next)
                    } else {
                        None
                    }
                };
                if let Some(interactive) = changed {
                    set_click_through(hwnd, !interactive);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            if drag_keys_down() {
                let (pw, ph, notify_target) = {
                    let mut st = state.borrow_mut();
                    st.scale_pct = 100;
                    if let Ok(mut cfg) = AppConfig::global().lock() {
                        cfg.set_i64("overlay_scale", 100);
                        let _ = cfg.flush();
                    }
                    st.canvas.drop_target();
                    let (pw, ph) = st.compute_pixel_size();
                    let notify = (!st.notify_hwnd.0.is_null()).then_some(st.notify_hwnd);
                    (pw, ph, notify)
                };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        pw,
                        ph,
                        SWP_NOACTIVATE | SWP_NOMOVE,
                    );
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    if let Some(target) = notify_target {
                        let _ = PostMessageW(
                            Some(target),
                            WM_APP_SYNC_FROM_CHILD,
                            WPARAM(1),
                            LPARAM(0),
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut cursor = POINT::default();
            let mut win_rc = RECT::default();
            unsafe {
                let _ = GetCursorPos(&raw mut cursor);
                let _ = GetWindowRect(hwnd, &raw mut win_rc);
            }
            {
                let mut st = state.borrow_mut();
                st.dragging = true;
                st.drag_cursor_start = cursor;
                st.drag_win_start = POINT {
                    x: win_rc.left,
                    y: win_rc.top,
                };
            }
            unsafe {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let move_pos = {
                let st = state.borrow();
                if st.dragging {
                    let mut cur = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&raw mut cur);
                    }
                    Some((
                        st.drag_win_start.x + (cur.x - st.drag_cursor_start.x),
                        st.drag_win_start.y + (cur.y - st.drag_cursor_start.y),
                    ))
                } else {
                    None
                }
            };
            if let Some((nx, ny)) = move_pos {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOSIZE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut cursor = POINT::default();
            unsafe {
                let _ = GetCursorPos(&raw mut cursor);
            }
            let (was_dragging, resize_dims, notify_target) = {
                let mut st = state.borrow_mut();
                let was = st.dragging;
                st.dragging = false;
                let mut dims = None;
                let mut notify = None;
                if was {
                    let clicked = (cursor.x - st.drag_cursor_start.x).abs() <= 4
                        && (cursor.y - st.drag_cursor_start.y).abs() <= 4;
                    if clicked {
                        st.mode = st.mode.next();
                        let mode_val = st.mode as i64;
                        if let Ok(mut cfg) = AppConfig::global().lock() {
                            cfg.set_i64("overlay_mode", mode_val);
                            let _ = cfg.flush();
                        }
                        st.blocks = OverlayBlocks::load(st.mode);
                        st.canvas.drop_target();
                        dims = Some(st.compute_pixel_size());
                        if !st.notify_hwnd.0.is_null() {
                            notify = Some(st.notify_hwnd);
                        }
                    } else {
                        let mut rc = RECT::default();
                        unsafe {
                            let _ = GetWindowRect(hwnd, &raw mut rc);
                        }
                        if let Ok(mut cfg) = AppConfig::global().lock() {
                            cfg.set_i64("overlay_x", i64::from(rc.left));
                            cfg.set_i64("overlay_y", i64::from(rc.top));
                            let _ = cfg.flush();
                        }
                    }
                }
                (was, dims, notify)
            };
            if was_dragging {
                unsafe {
                    let _ = ReleaseCapture();
                    if let Some((pw, ph)) = resize_dims {
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            pw,
                            ph,
                            SWP_NOACTIVATE | SWP_NOMOVE,
                        );
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    if let Some(target) = notify_target {
                        let _ = PostMessageW(
                            Some(target),
                            WM_APP_SYNC_FROM_CHILD,
                            WPARAM(1),
                            LPARAM(0),
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let (pw, ph, notify_target) = {
                let mut st = state.borrow_mut();
                let step = if delta > 0 { 10 } else { -10 };
                st.scale_pct = (st.scale_pct + step).clamp(50, 180);
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64("overlay_scale", st.scale_pct);
                    let _ = cfg.flush();
                }
                st.canvas.drop_target();
                let (pw, ph) = st.compute_pixel_size();
                let notify = (!st.notify_hwnd.0.is_null()).then_some(st.notify_hwnd);
                (pw, ph, notify)
            };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    pw,
                    ph,
                    SWP_NOACTIVATE | SWP_NOMOVE,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
                if let Some(target) = notify_target {
                    let _ =
                        PostMessageW(Some(target), WM_APP_SYNC_FROM_CHILD, WPARAM(1), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED_MSG => {
            if let Ok(mut st) = state.try_borrow_mut() {
                st.dragging = false;
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), IDT_OVERLAY);
                let _ = KillTimer(Some(hwnd), IDT_DRAG_POLL);
                drop(Rc::from_raw(ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_size_adapts_to_enabled_blocks_and_scale() {
        let blocks = OverlayBlocks {
            fps: true,
            temp: true,
            fans: true,
            chart: true,
            power: true,
            usage: false,
            ram: false,
            battery: false,
            labels: false,
            inline: false,
        };
        let (w1, h1) = overlay_dip_size(blocks, 100, None, 0.0);
        let (w2, h2) = overlay_dip_size(blocks, 150, None, 0.0);
        assert!(w1 > 300.0 && h1 == 54.0);
        assert_eq!((w2, h2), ((w1 * 1.5).round(), (h1 * 1.5).round()));

        let inline = OverlayBlocks {
            inline: true,
            ..blocks
        };
        let (_, hi) = overlay_dip_size(inline, 100, None, 60.0);
        assert_eq!(hi, 32.0);
    }

    #[test]
    fn mode_cycles_in_ghelper_order() {
        assert_eq!(OverlayMode::Light.next(), OverlayMode::Default);
        assert_eq!(OverlayMode::Default.next(), OverlayMode::Full);
        assert_eq!(OverlayMode::Full.next(), OverlayMode::Complete);
        assert_eq!(OverlayMode::Complete.next(), OverlayMode::Light);
    }

    #[test]
    fn push_history_caps_length_and_clamps() {
        let mut ring = VecDeque::new();
        for i in 0..60 {
            push_history(&mut ring, (i * 3) as f32);
        }
        assert_eq!(ring.len(), HISTORY_LEN);
        assert_eq!(ring.back().copied(), Some(100.0));
    }
}
