use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GWLP_USERDATA,
    GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_SIZEALL, KillTimer, LWA_ALPHA,
    LoadCursorW, RegisterClassExW, SPI_GETWORKAREA, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursor, SetLayeredWindowAttributes, SetTimer,
    SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow, SystemParametersInfoW, WM_DESTROY,
    WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE,
    WM_PAINT, WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::acpi::AcpiBackend;
use crate::acpi::constants::{FX506HF_FAN_MAX_CPU, FX506HF_FAN_MAX_GPU};
use crate::config::AppConfig;
use crate::features::nvidia::NvmlBackend;
use crate::features::sensors::{self, CpuUsageTracker, SensorSnapshot};
use crate::ui::d2d::{D2dShared, HwndCanvas, draw_round_rect, draw_text, fill_round_rect};
use crate::ui::etw_fps::EtwFpsMonitor;
use crate::ui::theme::{rgba, with_alpha};
use crate::ui::widgets::RectF;

const IDT_OVERLAY: usize = 301;
const IDT_DRAG_POLL: usize = 302;
const HISTORY_LEN: usize = 48;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    Light = 0,
    Default = 1,
    Full = 2,
}

impl OverlayMode {
    pub fn from_i64(v: i64) -> Self {
        match v {
            0 => Self::Light,
            2 => Self::Full,
            _ => Self::Default,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Light => Self::Default,
            Self::Default => Self::Full,
            Self::Full => Self::Light,
        }
    }
}

pub fn overlay_dip_size(mode: OverlayMode, scale_pct: i64) -> (f32, f32) {
    let base_w = match mode {
        OverlayMode::Light => 260.0,
        OverlayMode::Default => 390.0,
        OverlayMode::Full => 480.0,
    };
    let base_h = 56.0;
    let s = (scale_pct.clamp(70, 180) as f32) / 100.0;
    ((base_w * s).round(), (base_h * s).round())
}

struct OverlayState {
    hwnd: HWND,
    shared: Rc<D2dShared>,
    canvas: HwndCanvas,
    acpi: Arc<dyn AcpiBackend>,
    nvml: Arc<dyn NvmlBackend>,
    cpu_tracker: CpuUsageTracker,
    etw: EtwFpsMonitor,
    visible: bool,
    interactive: bool,
    dragging: bool,
    drag_cursor_start: POINT,
    drag_win_start: POINT,
    mode: OverlayMode,
    scale_pct: i64,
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
            shared,
            canvas: HwndCanvas::new(),
            acpi,
            nvml,
            cpu_tracker: CpuUsageTracker::new(),
            etw: EtwFpsMonitor::new(),
            visible: false,
            interactive: false,
            dragging: false,
            drag_cursor_start: POINT::default(),
            drag_win_start: POINT::default(),
            mode: OverlayMode::Default,
            scale_pct: 100,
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
                56,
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
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 224, LWA_ALPHA);
        }

        state.borrow_mut().hwnd = hwnd;
        Some(Self { hwnd, state })
    }

    pub fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    pub fn show(&self) {
        let (x, y, px_w, px_h) = {
            let mut st = self.state.borrow_mut();
            if st.visible {
                return;
            }
            if let Ok(cfg) = AppConfig::global().lock() {
                st.mode = OverlayMode::from_i64(cfg.get_i64("overlay_mode", 1));
                st.scale_pct = cfg.get_i64("overlay_scale", 100).clamp(70, 180);
            }
            st.visible = true;
            st.interactive = false;
            st.dragging = false;
            let pid = foreground_pid();
            st.etw_available = st.etw.start(pid);
            st.refresh_tick();
            st.compute_window_rect()
        };

        set_click_through(self.hwnd, true);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                px_w,
                px_h,
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = SetTimer(Some(self.hwnd), IDT_OVERLAY, 1000, None);
            let _ = SetTimer(Some(self.hwnd), IDT_DRAG_POLL, 120, None);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hide(&self) {
        {
            let mut st = self.state.borrow_mut();
            if !st.visible {
                return;
            }
            st.visible = false;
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
    fn dpi_scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0
    }

    fn effective_scale(&self) -> f32 {
        self.dpi_scale() * (self.scale_pct.clamp(70, 180) as f32 / 100.0)
    }

    fn compute_window_rect(&self) -> (i32, i32, i32, i32) {
        let (dip_w, dip_h) = overlay_dip_size(self.mode, self.scale_pct);
        let dpi = self.dpi_scale();
        let px_w = (dip_w * dpi).round() as i32;
        let px_h = (dip_h * dpi).round() as i32;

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

    fn resize_in_place(&mut self) {
        let (dip_w, dip_h) = overlay_dip_size(self.mode, self.scale_pct);
        let dpi = self.dpi_scale();
        let px_w = (dip_w * dpi).round() as i32;
        let px_h = (dip_h * dpi).round() as i32;
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &raw mut rc);
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                rc.left,
                rc.top,
                px_w,
                px_h,
                SWP_NOACTIVATE,
            );
        }
    }

    fn refresh_tick(&mut self) {
        let pid = foreground_pid();
        if self.etw_available {
            self.etw.set_target_pid(pid);
            self.etw.flush();
            self.fps = self.etw.sample_fps();
        } else {
            self.fps = 0.0;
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

fn drag_keys_down() -> bool {
    unsafe {
        (GetAsyncKeyState(i32::from(VK_CONTROL.0)) & (0x8000u16 as i16)) != 0
            && (GetAsyncKeyState(i32::from(VK_SHIFT.0)) & (0x8000u16 as i16)) != 0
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

fn paint_overlay(hwnd: HWND, state: &RefCell<OverlayState>) {
    let Ok(mut st) = state.try_borrow_mut() else {
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return;
    };

    let shared = Rc::clone(&st.shared);
    let mode = st.mode;
    let interactive = st.interactive;
    let fps = st.fps;
    let scale = (st.scale_pct.clamp(70, 180) as f32) / 100.0;
    let (base_w, base_h) = overlay_dip_size(mode, st.scale_pct);
    let snap = st.snapshot.clone();
    let cpu_hist: Vec<f32> = st.cpu_history.iter().copied().collect();
    let gpu_hist: Vec<f32> = st.gpu_history.iter().copied().collect();

    if let Ok((rt, brush)) = st.canvas.ensure_target(&shared, hwnd) {
        let bg = if interactive {
            rgba(18, 26, 40, 0.96)
        } else {
            rgba(11, 14, 21, 0.92)
        };
        let border = if interactive {
            rgba(56, 189, 248, 0.90)
        } else {
            rgba(60, 72, 92, 0.85)
        };
        let cpu_col = rgba(56, 189, 248, 1.0);
        let gpu_col = rgba(52, 211, 153, 1.0);
        let text_col = rgba(241, 245, 249, 1.0);
        let muted_col = rgba(148, 163, 184, 1.0);

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&raw const bg));
        }

        let box_rc = RectF::new(1.0, 1.0, base_w - 2.0, base_h - 2.0);
        draw_round_rect(rt, brush, box_rc.d2d(), 6.0 * scale, 1.2, border);

        // Column 1: FPS
        let fps_str = if fps >= 1.0 {
            format!("{:.0}", fps.round())
        } else {
            "--".into()
        };
        let fps_col = if fps >= 30.0 { gpu_col } else { text_col };
        draw_text(
            rt,
            brush,
            &shared.text.section,
            RectF::new(10.0 * scale, 9.0 * scale, 44.0 * scale, 20.0 * scale).d2d(),
            &fps_str,
            fps_col,
        );
        draw_text(
            rt,
            brush,
            &shared.text.small,
            RectF::new(10.0 * scale, 30.0 * scale, 44.0 * scale, 16.0 * scale).d2d(),
            "FPS",
            muted_col,
        );

        let (cpu_line, gpu_line, extra_line) = if let Some(ref s) = snap {
            let cp = s
                .cpu_usage_pct
                .map(|u| format!("{u:>3}%"))
                .unwrap_or_else(|| " --%".into());
            let ct = s
                .cpu_temp_c
                .map(|c| format!("{:.0}°", c))
                .unwrap_or_else(|| "--°".into());
            let cf = crate::features::sensors::format_fan_speed(
                s.cpu_fan_raw,
                FX506HF_FAN_MAX_CPU,
                true,
            )
            .unwrap_or_else(|| "0".into());

            let gp = if s.gpu.asleep {
                "GPU  Asleep".into()
            } else {
                let u = s
                    .gpu
                    .gpu_util_pct
                    .map(|p| format!("{p:>3}%"))
                    .unwrap_or_else(|| " --%".into());
                let t = s
                    .gpu
                    .temp_c
                    .map(|c| format!("{c}°"))
                    .unwrap_or_else(|| "--°".into());
                let pw = s
                    .gpu
                    .power_w
                    .map(|w| format!(" {w:.0}W"))
                    .unwrap_or_default();
                let gf = crate::features::sensors::format_fan_speed(
                    s.gpu_fan_raw,
                    FX506HF_FAN_MAX_GPU,
                    true,
                )
                .unwrap_or_default();
                if mode == OverlayMode::Light {
                    format!("GPU {u} {t}")
                } else {
                    format!("GPU {u} {t}{pw} {gf}")
                }
            };

            let cl = if mode == OverlayMode::Light {
                format!("CPU {cp} {ct}")
            } else {
                format!("CPU {cp} {ct} {cf}")
            };

            let ram_str = match (s.ram_pct, s.ram_used_mb) {
                (Some(pct), Some(mb)) => format!("RAM {pct}% ({:.1}G)", mb as f32 / 1024.0),
                (Some(pct), None) => format!("RAM {pct}%"),
                _ => String::new(),
            };
            let bat_str = match s.battery.discharge_watts_x100 {
                Some(w) if w > 0 => format!("+{:.1}W", w as f32 / 100.0),
                Some(w) if w < 0 => format!("-{:.1}W", (-w) as f32 / 100.0),
                _ => s
                    .battery
                    .percent
                    .map(|p| format!("Bat {p}%"))
                    .unwrap_or_default(),
            };
            (cl, gp, (ram_str, bat_str))
        } else {
            (
                "CPU --".into(),
                "GPU --".into(),
                (String::new(), String::new()),
            )
        };

        // Column 2: CPU + GPU rows
        let stats_x = 58.0 * scale;
        let stats_w = if mode == OverlayMode::Light {
            190.0 * scale
        } else {
            198.0 * scale
        };
        draw_text(
            rt,
            brush,
            &shared.text.small,
            RectF::new(stats_x, 9.0 * scale, stats_w, 18.0 * scale).d2d(),
            &cpu_line,
            cpu_col,
        );
        draw_text(
            rt,
            brush,
            &shared.text.small,
            RectF::new(stats_x, 29.0 * scale, stats_w, 18.0 * scale).d2d(),
            &gpu_line,
            gpu_col,
        );

        // Column 3 (Default / Full): 48-sample live sparkline chart
        if mode != OverlayMode::Light {
            let chart_rc = RectF::new(262.0 * scale, 10.0 * scale, 114.0 * scale, 36.0 * scale);
            fill_round_rect(
                rt,
                brush,
                chart_rc.d2d(),
                4.0,
                with_alpha(rgba(255, 255, 255, 1.0), 0.04),
            );
            draw_sparkline(rt, brush, chart_rc, &cpu_hist, cpu_col);
            draw_sparkline(rt, brush, chart_rc, &gpu_hist, gpu_col);
        }

        // Column 4 (Full): RAM + Battery W
        if mode == OverlayMode::Full {
            draw_text(
                rt,
                brush,
                &shared.text.small,
                RectF::new(384.0 * scale, 9.0 * scale, 88.0 * scale, 18.0 * scale).d2d(),
                &extra_line.0,
                text_col,
            );
            draw_text(
                rt,
                brush,
                &shared.text.small,
                RectF::new(384.0 * scale, 29.0 * scale, 88.0 * scale, 18.0 * scale).d2d(),
                &extra_line.1,
                muted_col,
            );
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
                let visible = {
                    let mut st = state.borrow_mut();
                    if st.visible {
                        st.refresh_tick();
                    }
                    st.visible
                };
                if visible {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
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
                        SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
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
            let was_dragging = {
                let mut st = state.borrow_mut();
                let was = st.dragging;
                st.dragging = false;
                if was {
                    let clicked = (cursor.x - st.drag_cursor_start.x).abs() <= 4
                        && (cursor.y - st.drag_cursor_start.y).abs() <= 4;
                    if clicked {
                        st.mode = st.mode.next();
                        if let Ok(mut cfg) = AppConfig::global().lock() {
                            cfg.set_i64("overlay_mode", st.mode as i64);
                            let _ = cfg.flush();
                        }
                        st.resize_in_place();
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
                    let _ = st.effective_scale();
                }
                was
            };
            if was_dragging {
                unsafe {
                    let _ = ReleaseCapture();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            {
                let mut st = state.borrow_mut();
                let step = if delta > 0 { 10 } else { -10 };
                st.scale_pct = (st.scale_pct + step).clamp(70, 180);
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    cfg.set_i64("overlay_scale", st.scale_pct);
                    let _ = cfg.flush();
                }
                st.resize_in_place();
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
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
    fn overlay_size_scales_with_mode_and_percent() {
        assert_eq!(overlay_dip_size(OverlayMode::Light, 100), (260.0, 56.0));
        assert_eq!(overlay_dip_size(OverlayMode::Default, 100), (390.0, 56.0));
        assert_eq!(overlay_dip_size(OverlayMode::Full, 100), (480.0, 56.0));
        assert_eq!(overlay_dip_size(OverlayMode::Default, 150), (585.0, 84.0));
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
