use std::cell::RefCell;
use std::rc::Rc;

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
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, WM_CLOSE, WM_DESTROY,
    WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCLBUTTONDOWN,
    WM_PAINT, WM_SETCURSOR, WM_SIZE, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::config::AppConfig;
use crate::ui::color_picker;
use crate::ui::d2d::{D2dShared, HwndCanvas, draw_round_rect, draw_text, fill_round_rect};
use crate::ui::overlay::{
    DEFAULT_ALPHA, DEFAULT_CPU_COLOR, DEFAULT_GPU_COLOR, HardwareOverlay, OverlayMode,
    is_block_shown, mode_key,
};
use crate::ui::power_window::WM_APP_SYNC_FROM_CHILD;
use crate::ui::theme::{current_theme, rgba, with_alpha};
use crate::ui::widgets::{RectF, SliderItem, draw_slider};

const CFG_W: f32 = 384.0;
const CFG_H: f32 = 538.0;
const WM_CAPTURECHANGED_MSG: u32 = 0x0215;

const SCALE_STEPS: [i64; 14] = [
    50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160, 170, 180,
];
const ALPHA_STEPS: [i64; 9] = [25, 35, 45, 55, 65, 75, 85, 95, 100];

const BLOCK_SPECS: [(&str, &str); 10] = [
    ("overlay_show_fps", "FPS Counter"),
    ("overlay_show_temp", "Temperatures"),
    ("overlay_show_fans", "Fan Speed (RPM)"),
    ("overlay_show_chart", "CPU/GPU Chart"),
    ("overlay_show_power", "GPU Power (W)"),
    ("overlay_show_usage", "CPU/GPU Load %"),
    ("overlay_show_ram", "RAM Usage"),
    ("overlay_show_battery", "Battery & Watts"),
    ("overlay_names", "CPU/GPU Names"),
    ("overlay_inline", "Compact Inline"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CfgAction {
    Close,
    ToggleEnable,
    ToggleGameOnly,
    SetMode(OverlayMode),
    ToggleBlock(usize),
    PickCpuColor,
    PickGpuColor,
    ResetDefaults,
}

struct CfgBtn {
    id: CfgAction,
    rect: RectF,
    label: String,
    active: bool,
    checkbox: bool,
    swatch: Option<D2D1_COLOR_F>,
    accent: D2D1_COLOR_F,
}

struct CfgState {
    hwnd: HWND,
    parent: HWND,
    shared: Rc<D2dShared>,
    canvas: HwndCanvas,
    overlay: Rc<HardwareOverlay>,
    visible: bool,
    modal_open: bool,
    hovered: Option<CfgAction>,
    dragging_scale: bool,
    dragging_alpha: bool,
    enabled: bool,
    game_only: bool,
    mode: OverlayMode,
    block_states: [bool; 10],
    scale_pct: i64,
    alpha_pct: i64,
    cpu_color: u32,
    gpu_color: u32,
    buttons: Vec<CfgBtn>,
    labels: Vec<(RectF, String, bool)>,
    cards: Vec<(RectF, String)>,
    scale_slider: SliderItem,
    alpha_slider: SliderItem,
}

pub struct OverlayConfigWindow {
    hwnd: HWND,
    state: Rc<RefCell<CfgState>>,
}

impl OverlayConfigWindow {
    pub fn create(
        parent: HWND,
        shared: Rc<D2dShared>,
        overlay: Rc<HardwareOverlay>,
    ) -> Option<Self> {
        let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
            return None;
        };
        let class_name = w!("RustHelperOverlayCfgClass");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(cfg_wndproc),
            hInstance: hinst.into(),
            hCursor: arrow,
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&raw const wc) };

        let state = Rc::new(RefCell::new(CfgState {
            hwnd: HWND::default(),
            parent,
            shared,
            canvas: HwndCanvas::new(),
            overlay,
            visible: false,
            modal_open: false,
            hovered: None,
            dragging_scale: false,
            dragging_alpha: false,
            enabled: false,
            game_only: false,
            mode: OverlayMode::Default,
            block_states: [false; 10],
            scale_pct: 100,
            alpha_pct: 85,
            cpu_color: DEFAULT_CPU_COLOR,
            gpu_color: DEFAULT_GPU_COLOR,
            buttons: Vec::new(),
            labels: Vec::new(),
            cards: Vec::new(),
            scale_slider: SliderItem {
                rect: RectF::new(0.0, 0.0, 100.0, 22.0),
                min: 50,
                max: 180,
                value: 100,
                steps: &SCALE_STEPS,
                accent: rgba(22, 150, 242, 1.0),
            },
            alpha_slider: SliderItem {
                rect: RectF::new(0.0, 0.0, 100.0, 22.0),
                min: 25,
                max: 100,
                value: 85,
                steps: &ALPHA_STEPS,
                accent: rgba(22, 150, 242, 1.0),
            },
        }));

        let raw = Rc::into_raw(Rc::clone(&state));
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class_name,
                w!("Rust Helper Overlay Settings"),
                WS_POPUP,
                0,
                0,
                CFG_W as i32,
                CFG_H as i32,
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
        let st = self.state.borrow();
        st.visible || st.modal_open
    }

    pub fn hide(&self) {
        {
            let mut st = self.state.borrow_mut();
            if !st.visible {
                return;
            }
            st.visible = false;
            st.hovered = None;
            st.dragging_scale = false;
            st.dragging_alpha = false;
            st.canvas.drop_target();
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn sync_and_redraw(&self) {
        let visible = {
            let mut st = self.state.borrow_mut();
            if !st.visible {
                return;
            }
            st.sync_from_config();
            st.rebuild_layout();
            true
        };
        if visible {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    pub fn toggle(&self, parent: HWND) {
        if self.state.borrow().visible {
            self.hide();
        } else {
            self.show_beside(parent);
        }
    }

    pub fn show_beside(&self, parent: HWND) {
        let scale = unsafe { GetDpiForWindow(parent) }.max(96) as f32 / 96.0;
        let px_w = (CFG_W * scale).round() as i32;
        let px_h = (CFG_H * scale).round() as i32;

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
            st.sync_from_config();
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

impl Drop for OverlayConfigWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

impl CfgState {
    fn dpi_scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0
    }

    fn sync_from_config(&mut self) {
        self.enabled = self.overlay.is_visible();
        if let Ok(cfg) = AppConfig::global().lock() {
            self.game_only = cfg.get_bool("overlay_game_only");
            self.mode = OverlayMode::from_i64(cfg.get_i64("overlay_mode", 0));
            self.scale_pct = cfg.get_i64("overlay_scale", 100).clamp(50, 180);
            let a = cfg
                .get_i64("overlay_alpha", i64::from(DEFAULT_ALPHA))
                .clamp(60, 255);
            self.alpha_pct = ((a as f32 / 255.0) * 100.0).round() as i64;
            self.cpu_color = cfg.get_i64("overlay_color_cpu", i64::from(DEFAULT_CPU_COLOR)) as u32;
            self.gpu_color = cfg.get_i64("overlay_color_gpu", i64::from(DEFAULT_GPU_COLOR)) as u32;
        }
        for (i, (key, _)) in BLOCK_SPECS.iter().enumerate() {
            self.block_states[i] = is_block_shown(key, self.mode);
        }
    }

    fn rebuild_layout(&mut self) {
        let theme = current_theme();
        self.buttons.clear();
        self.labels.clear();
        self.cards.clear();

        let pad = 12.0;
        let full_w = CFG_W - pad * 2.0;

        self.buttons.push(CfgBtn {
            id: CfgAction::Close,
            rect: RectF::new(CFG_W - 36.0, 6.0, 26.0, 26.0),
            label: "×".into(),
            active: false,
            checkbox: false,
            swatch: None,
            accent: theme.accent_turbo,
        });

        // Card 1: Overlay & Mode
        let c1_y = 40.0;
        let c1_h = 98.0;
        self.cards.push((
            RectF::new(pad, c1_y, full_w, c1_h),
            "Hardware Overlay".into(),
        ));
        let half_w = (full_w - 28.0) * 0.5;
        self.buttons.push(CfgBtn {
            id: CfgAction::ToggleEnable,
            rect: RectF::new(pad + 10.0, c1_y + 30.0, half_w, 22.0),
            label: "Enable Overlay".into(),
            active: self.enabled,
            checkbox: true,
            swatch: None,
            accent: theme.accent_standard,
        });
        self.buttons.push(CfgBtn {
            id: CfgAction::ToggleGameOnly,
            rect: RectF::new(pad + 18.0 + half_w, c1_y + 30.0, half_w, 22.0),
            label: "Only in Games".into(),
            active: self.game_only,
            checkbox: true,
            swatch: None,
            accent: theme.accent_eco,
        });

        let modes = [
            (OverlayMode::Light, "Light", theme.accent_eco),
            (OverlayMode::Default, "Default", theme.accent_standard),
            (OverlayMode::Full, "Full", theme.accent_turbo),
            (OverlayMode::Complete, "Complete", theme.accent_custom),
        ];
        let mw = (full_w - 20.0 - 18.0) / 4.0;
        for (i, (m, name, accent)) in modes.into_iter().enumerate() {
            self.buttons.push(CfgBtn {
                id: CfgAction::SetMode(m),
                rect: RectF::new(pad + 10.0 + (i as f32) * (mw + 6.0), c1_y + 60.0, mw, 28.0),
                label: name.into(),
                active: self.mode == m,
                checkbox: false,
                swatch: None,
                accent,
            });
        }

        // Card 2: Visible Blocks
        let c2_y = c1_y + c1_h + 10.0;
        let c2_h = 148.0;
        self.cards
            .push((RectF::new(pad, c2_y, full_w, c2_h), "Visible Blocks".into()));
        for (i, (_, title)) in BLOCK_SPECS.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let bx = pad + 10.0 + (col as f32) * (half_w + 8.0);
            let by = c2_y + 32.0 + (row as f32) * 22.0;
            self.buttons.push(CfgBtn {
                id: CfgAction::ToggleBlock(i),
                rect: RectF::new(bx, by, half_w, 20.0),
                label: (*title).into(),
                active: self.block_states[i],
                checkbox: true,
                swatch: None,
                accent: theme.accent_standard,
            });
        }

        // Card 3: Appearance & Size
        let c3_y = c2_y + c2_h + 10.0;
        let c3_h = 142.0;
        self.cards.push((
            RectF::new(pad, c3_y, full_w, c3_h),
            "Appearance & Size".into(),
        ));

        self.labels.push((
            RectF::new(pad + 10.0, c3_y + 32.0, 120.0, 16.0),
            format!("Size: {}%", self.scale_pct),
            false,
        ));
        self.scale_slider = SliderItem {
            rect: RectF::new(pad + 115.0, c3_y + 30.0, full_w - 125.0, 24.0),
            min: 50,
            max: 180,
            value: self.scale_pct,
            steps: &SCALE_STEPS,
            accent: theme.accent_standard,
        };

        self.labels.push((
            RectF::new(pad + 10.0, c3_y + 64.0, 120.0, 16.0),
            format!("Opacity: {}%", self.alpha_pct),
            false,
        ));
        self.alpha_slider = SliderItem {
            rect: RectF::new(pad + 115.0, c3_y + 62.0, full_w - 125.0, 24.0),
            min: 25,
            max: 100,
            value: self.alpha_pct,
            steps: &ALPHA_STEPS,
            accent: theme.accent_standard,
        };

        let bw3 = (full_w - 20.0 - 16.0) / 3.0;
        let by3 = c3_y + 98.0;
        self.buttons.push(CfgBtn {
            id: CfgAction::PickCpuColor,
            rect: RectF::new(pad + 10.0, by3, bw3, 30.0),
            label: "CPU Color".into(),
            active: false,
            checkbox: false,
            swatch: Some(packed_to_d2d(self.cpu_color)),
            accent: packed_to_d2d(self.cpu_color),
        });
        self.buttons.push(CfgBtn {
            id: CfgAction::PickGpuColor,
            rect: RectF::new(pad + 18.0 + bw3, by3, bw3, 30.0),
            label: "GPU Color".into(),
            active: false,
            checkbox: false,
            swatch: Some(packed_to_d2d(self.gpu_color)),
            accent: packed_to_d2d(self.gpu_color),
        });
        self.buttons.push(CfgBtn {
            id: CfgAction::ResetDefaults,
            rect: RectF::new(pad + 26.0 + bw3 * 2.0, by3, bw3, 30.0),
            label: "Reset".into(),
            active: false,
            checkbox: false,
            swatch: None,
            accent: theme.accent_turbo,
        });

        // Card 4: Hotkeys
        let c4_y = c3_y + c3_h + 10.0;
        let c4_h = CFG_H - c4_y - 12.0;
        self.cards.push((
            RectF::new(pad, c4_y, full_w, c4_h),
            "Overlay Controls".into(),
        ));
        self.labels.push((
            RectF::new(pad + 10.0, c4_y + 27.0, full_w - 20.0, 15.0),
            "Ctrl+Shift+O: Toggle   •   Ctrl+Shift+Drag: Move Overlay".into(),
            true,
        ));
        self.labels.push((
            RectF::new(pad + 10.0, c4_y + 43.0, full_w - 20.0, 15.0),
            "Ctrl+Shift+Click: Mode   •   Ctrl+Shift+Wheel: Resize".into(),
            true,
        ));
    }

    fn apply_scale(&mut self, val: i64, flush: bool) {
        self.scale_pct = val.clamp(50, 180);
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("overlay_scale", self.scale_pct);
            if flush {
                let _ = cfg.flush();
            }
        }
        self.overlay.refresh_settings();
        self.rebuild_layout();
    }

    fn apply_alpha_pct(&mut self, pct: i64, flush: bool) {
        self.alpha_pct = pct.clamp(25, 100);
        let alpha = ((self.alpha_pct as f32 / 100.0) * 255.0).round() as i64;
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64("overlay_alpha", alpha.clamp(60, 255));
            if flush {
                let _ = cfg.flush();
            }
        }
        self.overlay.refresh_settings();
        self.rebuild_layout();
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

fn packed_to_d2d(packed: u32) -> D2D1_COLOR_F {
    rgba(
        ((packed >> 16) & 0xFF) as u8,
        ((packed >> 8) & 0xFF) as u8,
        (packed & 0xFF) as u8,
        1.0,
    )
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

fn pick_overlay_color(state: &RefCell<CfgState>, cpu: bool) {
    let (hwnd, shared, current_rgb, overlay) = {
        let mut st = state.borrow_mut();
        st.modal_open = true;
        let cur = if cpu { st.cpu_color } else { st.gpu_color };
        (st.hwnd, Rc::clone(&st.shared), cur, Rc::clone(&st.overlay))
    };

    let cfg_key = if cpu {
        "overlay_color_cpu"
    } else {
        "overlay_color_gpu"
    };
    let ov_preview = Rc::clone(&overlay);
    let picked = color_picker::pick_color(hwnd, shared, current_rgb, move |rgb| {
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64(cfg_key, i64::from(rgb));
        }
        ov_preview.refresh_settings();
    });

    {
        let mut st = state.borrow_mut();
        st.modal_open = false;
        let final_rgb = picked.unwrap_or(current_rgb);
        if cpu {
            st.cpu_color = final_rgb;
        } else {
            st.gpu_color = final_rgb;
        }
        if let Ok(mut cfg) = AppConfig::global().lock() {
            cfg.set_i64(cfg_key, i64::from(final_rgb));
            let _ = cfg.flush();
        }
        st.overlay.refresh_settings();
        st.rebuild_layout();
    }

    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn paint_cfg(hwnd: HWND, state: &RefCell<CfgState>) {
    let Ok(mut st) = state.try_borrow_mut() else {
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return;
    };
    let theme = current_theme();
    let shared = Rc::clone(&st.shared);
    let hovered = st.hovered;
    let scale_val = st.scale_slider.value as f32;
    let alpha_val = st.alpha_slider.value as f32;
    let CfgState {
        ref mut canvas,
        ref cards,
        ref labels,
        ref buttons,
        ref scale_slider,
        ref alpha_slider,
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
            "Overlay Settings — FX506HF",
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
            draw_text(
                rt,
                brush,
                &shared.text.small,
                rect.d2d(),
                text,
                if *muted {
                    theme.fore_muted
                } else {
                    theme.fore_main
                },
            );
        }

        for btn in buttons {
            let is_hov = hovered == Some(btn.id);
            if btn.checkbox {
                if is_hov {
                    fill_round_rect(rt, brush, btn.rect.d2d(), 5.0, with_alpha(btn.accent, 0.14));
                }
                let box_rc = RectF::new(btn.rect.left + 2.0, btn.rect.top + 2.5, 15.0, 15.0);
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
                        btn.rect.left + 22.0,
                        btn.rect.top + 2.0,
                        btn.rect.width() - 24.0,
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

            if let Some(swatch) = btn.swatch {
                let sw = RectF::new(btn.rect.right - 18.0, btn.rect.top + 9.0, 11.0, 11.0);
                fill_round_rect(rt, brush, sw.d2d(), 3.0, swatch);
            }

            let tr = if btn.swatch.is_some() {
                RectF::new(
                    btn.rect.left + 4.0,
                    btn.rect.top,
                    btn.rect.width() - 22.0,
                    btn.rect.height(),
                )
            } else {
                btn.rect
            };
            draw_text(
                rt,
                brush,
                &shared.text.body_center,
                tr.d2d(),
                &btn.label,
                theme.fore_main,
            );
        }

        draw_slider(rt, brush, &theme, scale_slider, scale_val);
        draw_slider(rt, brush, &theme, alpha_slider, alpha_val);

        if unsafe { rt.EndDraw(None, None) }.is_err() {
            canvas.drop_target();
        }
    }
    let _ = unsafe { ValidateRect(Some(hwnd), None) };
}

unsafe extern "system" fn cfg_wndproc(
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
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<CfgState>;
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
                    .map(|st| st.hovered.is_some() || st.dragging_scale || st.dragging_alpha)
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
            paint_cfg(hwnd, state);
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Ok(mut st) = state.try_borrow_mut() {
                st.visible = false;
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
                if st.dragging_scale {
                    let v = st.scale_slider.value_from_x(dx);
                    if v != st.scale_pct {
                        st.apply_scale(v, false);
                        changed = true;
                    }
                } else if st.dragging_alpha {
                    let v = st.alpha_slider.value_from_x(dx);
                    if v != st.alpha_pct {
                        st.apply_alpha_pct(v, false);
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

            let hit_slider = {
                let mut st = state.borrow_mut();
                if st.scale_slider.rect.contains(dx, dy) {
                    st.dragging_scale = true;
                    let v = st.scale_slider.value_from_x(dx);
                    st.apply_scale(v, true);
                    true
                } else if st.alpha_slider.rect.contains(dx, dy) {
                    st.dragging_alpha = true;
                    let v = st.alpha_slider.value_from_x(dx);
                    st.apply_alpha_pct(v, true);
                    true
                } else {
                    false
                }
            };
            if hit_slider {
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

            match hit_btn {
                Some(CfgAction::Close) => {
                    {
                        let mut st = state.borrow_mut();
                        st.visible = false;
                        st.canvas.drop_target();
                        st.notify_parent();
                    }
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
                Some(CfgAction::PickCpuColor) => pick_overlay_color(state, true),
                Some(CfgAction::PickGpuColor) => pick_overlay_color(state, false),
                Some(CfgAction::ToggleEnable) => {
                    let ov = Rc::clone(&state.borrow().overlay);
                    let active = ov.toggle();
                    if let Ok(mut cfg) = AppConfig::global().lock() {
                        cfg.set_i64("overlay_enabled", i64::from(active));
                        let _ = cfg.flush();
                    }
                    {
                        let mut st = state.borrow_mut();
                        st.enabled = active;
                        st.rebuild_layout();
                        st.notify_parent();
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                Some(action) => {
                    {
                        let mut st = state.borrow_mut();
                        match action {
                            CfgAction::ToggleGameOnly => {
                                st.game_only = !st.game_only;
                                if let Ok(mut cfg) = AppConfig::global().lock() {
                                    cfg.set_i64("overlay_game_only", i64::from(st.game_only));
                                    let _ = cfg.flush();
                                }
                            }
                            CfgAction::SetMode(m) => {
                                st.mode = m;
                                if let Ok(mut cfg) = AppConfig::global().lock() {
                                    cfg.set_i64("overlay_mode", m as i64);
                                    let _ = cfg.flush();
                                }
                                st.sync_from_config();
                            }
                            CfgAction::ToggleBlock(idx) => {
                                st.block_states[idx] = !st.block_states[idx];
                                let key = mode_key(BLOCK_SPECS[idx].0, st.mode);
                                if let Ok(mut cfg) = AppConfig::global().lock() {
                                    cfg.set_i64(&key, i64::from(st.block_states[idx]));
                                    let _ = cfg.flush();
                                }
                            }
                            CfgAction::ResetDefaults => {
                                if let Ok(mut cfg) = AppConfig::global().lock() {
                                    for m in [
                                        OverlayMode::Default,
                                        OverlayMode::Light,
                                        OverlayMode::Full,
                                        OverlayMode::Complete,
                                    ] {
                                        for (base, _) in BLOCK_SPECS {
                                            cfg.remove(&mode_key(base, m));
                                        }
                                    }
                                    cfg.remove("overlay_scale");
                                    cfg.remove("overlay_alpha");
                                    cfg.remove("overlay_color_cpu");
                                    cfg.remove("overlay_color_gpu");
                                    cfg.remove("overlay_game_only");
                                    let _ = cfg.flush();
                                }
                                st.sync_from_config();
                            }
                            _ => {}
                        }
                        st.overlay.refresh_settings();
                        st.rebuild_layout();
                        st.notify_parent();
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                None if dy <= 38.0 => unsafe {
                    let _ = SendMessageW(
                        hwnd,
                        WM_NCLBUTTONDOWN,
                        Some(WPARAM(HTCAPTION as usize)),
                        Some(LPARAM(0)),
                    );
                },
                None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let was = {
                let mut st = state.borrow_mut();
                let w = st.dragging_scale || st.dragging_alpha;
                st.dragging_scale = false;
                st.dragging_alpha = false;
                w
            };
            if was {
                if let Ok(mut cfg) = AppConfig::global().lock() {
                    let _ = cfg.flush();
                }
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED_MSG => {
            if let Ok(mut st) = state.try_borrow_mut() {
                let was = st.dragging_scale || st.dragging_alpha;
                st.dragging_scale = false;
                st.dragging_alpha = false;
                if was && let Ok(mut cfg) = AppConfig::global().lock() {
                    let _ = cfg.flush();
                }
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
