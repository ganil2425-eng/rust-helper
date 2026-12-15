use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, ID2D1Bitmap,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, ReleaseCapture, SetCapture, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, HTCAPTION, IDC_ARROW, IDC_HAND, LoadCursorW,
    MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SW_SHOW, SWP_NOZORDER, SendMessageW,
    SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NCLBUTTONDOWN, WM_NULL, WM_PAINT, WM_SETCURSOR, WM_SIZE, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::ui::d2d::{
    D2dShared, HwndCanvas, draw_round_rect, draw_text, fill_circle, fill_round_rect,
};
use crate::ui::theme::{current_theme, rgba};
use crate::ui::widgets::RectF;

const PICKER_W: f32 = 356.0;
const PICKER_H: f32 = 356.0;
const WM_CAPTURECHANGED_MSG: u32 = 0x0215;

const SV_RECT: RectF = RectF::new(14.0, 44.0, 196.0, 176.0);
const HUE_RECT: RectF = RectF::new(220.0, 44.0, 24.0, 176.0);
const CANCEL_RECT: RectF = RectF::new(172.0, 308.0, 80.0, 34.0);
const OK_RECT: RectF = RectF::new(262.0, 308.0, 80.0, 34.0);
const CLOSE_RECT: RectF = RectF::new(PICKER_W - 36.0, 6.0, 26.0, 26.0);
const HEADER_RECT: RectF = RectF::new(0.0, 0.0, PICKER_W, 38.0);

const SWATCH_COLORS: [u32; 16] = [
    0x00FF_0000,
    0x00FF_5500,
    0x00FF_AA00,
    0x00FF_FF00,
    0x0055_FF00,
    0x0010_D291,
    0x0000_E5FF,
    0x0016_96F2,
    0x0000_44FF,
    0x008A_2BE2,
    0x00D9_46EF,
    0x00FF_2A6D,
    0x00FF_FFFF,
    0x00C0_C8D8,
    0x0078_849B,
    0x0022_2836,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    None,
    Sv,
    Hue,
}

struct PickerState {
    hwnd: HWND,
    shared: Rc<D2dShared>,
    canvas: HwndCanvas,
    hue: f32,
    sat: f32,
    val: f32,
    sv_bitmap: Option<ID2D1Bitmap>,
    sv_bitmap_hue: f32,
    hue_bitmap: Option<ID2D1Bitmap>,
    drag: DragMode,
    hover_hand: bool,
    last_preview_ms: u64,
    on_preview: Box<dyn FnMut(u32)>,
    confirmed: Option<u32>,
    done: bool,
}

impl PickerState {
    fn current_rgb(&self) -> u32 {
        let (r, g, b) = hsv_to_rgb(self.hue, self.sat, self.val);
        (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
    }

    fn dpi_scale(&self) -> f32 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }

    fn maybe_preview(&mut self, force: bool) {
        let now = unsafe { GetTickCount64() };
        if force || now.saturating_sub(self.last_preview_ms) >= 45 {
            self.last_preview_ms = now;
            let rgb = self.current_rgb();
            (self.on_preview)(rgb);
        }
    }
}

pub fn pick_color(
    parent_hwnd: HWND,
    shared: Rc<D2dShared>,
    initial_rgb: u32,
    on_preview: impl FnMut(u32) + 'static,
) -> Option<u32> {
    let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
        return None;
    };
    let class_name = w!("RustHelperColorPickerClass");
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(picker_wndproc),
        hInstance: hinst.into(),
        hCursor: arrow,
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&raw const wc) };

    let r = ((initial_rgb >> 16) & 0xFF) as u8;
    let g = ((initial_rgb >> 8) & 0xFF) as u8;
    let b = (initial_rgb & 0xFF) as u8;
    let (h, s, v) = rgb_to_hsv(r, g, b);

    let state = Rc::new(RefCell::new(PickerState {
        hwnd: HWND::default(),
        shared,
        canvas: HwndCanvas::new(),
        hue: h,
        sat: s,
        val: v,
        sv_bitmap: None,
        sv_bitmap_hue: -1.0,
        hue_bitmap: None,
        drag: DragMode::None,
        hover_hand: false,
        last_preview_ms: 0,
        on_preview: Box::new(on_preview),
        confirmed: None,
        done: false,
    }));

    let raw_ptr = Rc::into_raw(Rc::clone(&state));
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("Keyboard Color"),
            WS_POPUP,
            0,
            0,
            PICKER_W as i32,
            PICKER_H as i32,
            Some(parent_hwnd),
            None,
            Some(hinst.into()),
            Some(raw_ptr.cast()),
        )
    } {
        Ok(hwnd) => hwnd,
        Err(_) => {
            unsafe {
                drop(Rc::from_raw(raw_ptr));
            }
            return None;
        }
    };

    state.borrow_mut().hwnd = hwnd;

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

    let scale = state.borrow().dpi_scale();
    let px_w = (PICKER_W * scale).round() as i32;
    let px_h = (PICKER_H * scale).round() as i32;
    let mut prc = RECT::default();
    let _ = unsafe { GetWindowRect(parent_hwnd, &raw mut prc) };
    let x = (prc.left + ((prc.right - prc.left) - px_w) / 2).max(16);
    let y = (prc.top + ((prc.bottom - prc.top) - px_h) / 2).max(16);

    unsafe {
        let _ = EnableWindow(parent_hwnd, false);
        let _ = SetWindowPos(hwnd, None, x, y, px_w, px_h, SWP_NOZORDER);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    let mut msg = MSG::default();
    loop {
        let res = unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0;
        if res == 0 {
            unsafe {
                PostQuitMessage(msg.wParam.0 as i32);
            }
            break;
        }
        if res < 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
        if state.borrow().done {
            break;
        }
    }

    let confirmed = state.borrow().confirmed;
    {
        let mut st = state.borrow_mut();
        st.sv_bitmap = None;
        st.hue_bitmap = None;
        st.canvas.drop_target();
    }
    unsafe {
        let _ = EnableWindow(parent_hwnd, true);
        let _ = DestroyWindow(hwnd);
        let _ = SetForegroundWindow(parent_hwnd);
    }
    confirmed
}

fn swatch_rect(index: usize) -> RectF {
    let col = (index % 8) as f32;
    let row = (index / 8) as f32;
    let x = 14.0 + col * 42.0;
    let y = 232.0 + row * 32.0;
    RectF::new(x, y, 36.0, 24.0)
}

fn mouse_dip(state: &PickerState, lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let scale = state.dpi_scale();
    (x / scale, y / scale)
}

fn ensure_bitmaps(
    st: &mut PickerState,
    rt: &windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget,
) {
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };

    if st.hue_bitmap.is_none() {
        let w = 24u32;
        let h = 176u32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            let hue = (y as f32 / (h - 1) as f32) * 360.0;
            let (r, g, b) = hsv_to_rgb(hue, 1.0, 1.0);
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                buf[off] = b;
                buf[off + 1] = g;
                buf[off + 2] = r;
                buf[off + 3] = 255;
            }
        }
        st.hue_bitmap = unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                Some(buf.as_ptr().cast()),
                w * 4,
                &raw const props,
            )
        }
        .ok();
    }

    if st.sv_bitmap.is_none() || (st.sv_bitmap_hue - st.hue).abs() > 0.2 {
        let w = 196u32;
        let h = 176u32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            let v = 1.0 - (y as f32 / (h - 1) as f32);
            for x in 0..w {
                let s = x as f32 / (w - 1) as f32;
                let (r, g, b) = hsv_to_rgb(st.hue, s, v);
                let off = ((y * w + x) * 4) as usize;
                buf[off] = b;
                buf[off + 1] = g;
                buf[off + 2] = r;
                buf[off + 3] = 255;
            }
        }
        st.sv_bitmap = unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                Some(buf.as_ptr().cast()),
                w * 4,
                &raw const props,
            )
        }
        .ok();
        st.sv_bitmap_hue = st.hue;
    }
}

fn paint_picker(hwnd: HWND, state: &RefCell<PickerState>) {
    let Ok(mut st) = state.try_borrow_mut() else {
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return;
    };
    let theme = current_theme();
    let shared = Rc::clone(&st.shared);
    let hue = st.hue;
    let sat = st.sat;
    let val = st.val;
    let packed = st.current_rgb();
    let r = ((packed >> 16) & 0xFF) as u8;
    let g = ((packed >> 8) & 0xFF) as u8;
    let b = (packed & 0xFF) as u8;
    let preview_col = rgba(r, g, b, 1.0);

    if let Ok((rt, brush)) = st.canvas.ensure_target(&shared, hwnd) {
        let rt_clone = rt.clone();
        let brush_clone = brush.clone();
        ensure_bitmaps(&mut st, &rt_clone);

        unsafe {
            rt_clone.BeginDraw();
            rt_clone.Clear(Some(&raw const theme.form_back));
        }

        draw_text(
            &rt_clone,
            &brush_clone,
            &shared.text.title,
            RectF::new(14.0, 6.0, 220.0, 28.0).d2d(),
            "Keyboard Color",
            theme.fore_main,
        );

        // Close button
        fill_round_rect(
            &rt_clone,
            &brush_clone,
            CLOSE_RECT.d2d(),
            6.0,
            theme.button_main,
        );
        draw_round_rect(
            &rt_clone,
            &brush_clone,
            CLOSE_RECT.d2d(),
            6.0,
            1.0,
            theme.border_main,
        );
        draw_text(
            &rt_clone,
            &brush_clone,
            &shared.text.body_center,
            CLOSE_RECT.d2d(),
            "×",
            theme.fore_main,
        );

        if let Some(ref sv_bmp) = st.sv_bitmap {
            let dst = SV_RECT.d2d();
            unsafe {
                rt_clone.DrawBitmap(
                    sv_bmp,
                    Some(&raw const dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }
        draw_round_rect(
            &rt_clone,
            &brush_clone,
            SV_RECT.d2d(),
            2.0,
            1.0,
            theme.border_main,
        );

        // SV crosshair
        let cx = SV_RECT.left + sat.clamp(0.0, 1.0) * SV_RECT.width();
        let cy = SV_RECT.top + (1.0 - val.clamp(0.0, 1.0)) * SV_RECT.height();
        fill_circle(
            &rt_clone,
            &brush_clone,
            cx,
            cy,
            6.0,
            rgba(255, 255, 255, 0.95),
        );
        fill_circle(&rt_clone, &brush_clone, cx, cy, 4.0, preview_col);

        if let Some(ref hue_bmp) = st.hue_bitmap {
            let dst = HUE_RECT.d2d();
            unsafe {
                rt_clone.DrawBitmap(
                    hue_bmp,
                    Some(&raw const dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }
        draw_round_rect(
            &rt_clone,
            &brush_clone,
            HUE_RECT.d2d(),
            2.0,
            1.0,
            theme.border_main,
        );

        let hy = HUE_RECT.top + (hue / 360.0).clamp(0.0, 1.0) * HUE_RECT.height();
        let hbar = RectF::new(HUE_RECT.left - 2.0, hy - 2.5, HUE_RECT.width() + 4.0, 5.0).d2d();
        fill_round_rect(
            &rt_clone,
            &brush_clone,
            hbar,
            2.0,
            rgba(255, 255, 255, 0.95),
        );

        // Preview + Hex/RGB readout
        let pv = RectF::new(254.0, 44.0, 88.0, 62.0);
        fill_round_rect(&rt_clone, &brush_clone, pv.d2d(), 8.0, preview_col);
        draw_round_rect(
            &rt_clone,
            &brush_clone,
            pv.d2d(),
            8.0,
            1.0,
            theme.border_main,
        );

        draw_text(
            &rt_clone,
            &brush_clone,
            &shared.text.section,
            RectF::new(254.0, 114.0, 88.0, 20.0).d2d(),
            &format!("#{r:02X}{g:02X}{b:02X}"),
            theme.fore_main,
        );
        draw_text(
            &rt_clone,
            &brush_clone,
            &shared.text.small,
            RectF::new(254.0, 138.0, 88.0, 68.0).d2d(),
            &format!("R: {r}\nG: {g}\nB: {b}"),
            theme.fore_muted,
        );

        // Quick Swatches
        for (i, &c) in SWATCH_COLORS.iter().enumerate() {
            let rect = swatch_rect(i).d2d();
            let col = rgba(
                ((c >> 16) & 0xFF) as u8,
                ((c >> 8) & 0xFF) as u8,
                (c & 0xFF) as u8,
                1.0,
            );
            fill_round_rect(&rt_clone, &brush_clone, rect, 5.0, col);
            let border = if c == packed {
                theme.fore_main
            } else {
                theme.border_second
            };
            draw_round_rect(
                &rt_clone,
                &brush_clone,
                rect,
                5.0,
                if c == packed { 1.8 } else { 1.0 },
                border,
            );
        }

        // Cancel & OK buttons
        fill_round_rect(
            &rt_clone,
            &brush_clone,
            CANCEL_RECT.d2d(),
            7.0,
            theme.button_main,
        );
        draw_round_rect(
            &rt_clone,
            &brush_clone,
            CANCEL_RECT.d2d(),
            7.0,
            1.0,
            theme.border_main,
        );
        draw_text(
            &rt_clone,
            &brush_clone,
            &shared.text.body_center,
            CANCEL_RECT.d2d(),
            "Cancel",
            theme.fore_main,
        );

        fill_round_rect(
            &rt_clone,
            &brush_clone,
            OK_RECT.d2d(),
            7.0,
            rgba(22, 150, 242, 0.25),
        );
        draw_round_rect(
            &rt_clone,
            &brush_clone,
            OK_RECT.d2d(),
            7.0,
            1.5,
            theme.accent_standard,
        );
        draw_text(
            &rt_clone,
            &brush_clone,
            &shared.text.body_center,
            OK_RECT.d2d(),
            "OK",
            theme.fore_main,
        );

        if unsafe { rt_clone.EndDraw(None, None) }.is_err() {
            st.sv_bitmap = None;
            st.hue_bitmap = None;
            st.canvas.drop_target();
        }
    }
    let _ = unsafe { ValidateRect(Some(hwnd), None) };
}

unsafe extern "system" fn picker_wndproc(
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

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PickerState>;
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
                    .map(|st| st.hover_hand || st.drag != DragMode::None)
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
                st.sv_bitmap = None;
                st.hue_bitmap = None;
                st.canvas.resize(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_picker(hwnd, state);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                let mut st = state.borrow_mut();
                st.confirmed = None;
                st.done = true;
                let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
            } else if vk == VK_RETURN.0 {
                let mut st = state.borrow_mut();
                st.confirmed = Some(st.current_rgb());
                st.done = true;
                let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let mut st = state.borrow_mut();
            st.confirmed = None;
            st.done = true;
            let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut st = state.borrow_mut();
            let (dx, dy) = mouse_dip(&st, lparam);
            if CLOSE_RECT.contains(dx, dy) || CANCEL_RECT.contains(dx, dy) {
                st.confirmed = None;
                st.done = true;
                let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
                return LRESULT(0);
            }
            if OK_RECT.contains(dx, dy) {
                st.confirmed = Some(st.current_rgb());
                st.done = true;
                let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
                return LRESULT(0);
            }
            if SV_RECT.contains(dx, dy) {
                st.drag = DragMode::Sv;
                st.sat = ((dx - SV_RECT.left) / SV_RECT.width()).clamp(0.0, 1.0);
                st.val = (1.0 - (dy - SV_RECT.top) / SV_RECT.height()).clamp(0.0, 1.0);
                st.maybe_preview(true);
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if HUE_RECT.contains(dx, dy) {
                st.drag = DragMode::Hue;
                st.hue = (((dy - HUE_RECT.top) / HUE_RECT.height()).clamp(0.0, 1.0)) * 359.9;
                st.maybe_preview(true);
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            for (i, &c) in SWATCH_COLORS.iter().enumerate() {
                if swatch_rect(i).contains(dx, dy) {
                    let (h, s, v) = rgb_to_hsv(
                        ((c >> 16) & 0xFF) as u8,
                        ((c >> 8) & 0xFF) as u8,
                        (c & 0xFF) as u8,
                    );
                    st.hue = h;
                    st.sat = s;
                    st.val = v;
                    st.maybe_preview(true);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                }
            }
            if HEADER_RECT.contains(dx, dy) {
                drop(st);
                unsafe {
                    let _ = ReleaseCapture();
                    let _ = SendMessageW(
                        hwnd,
                        WM_NCLBUTTONDOWN,
                        Some(WPARAM(HTCAPTION as usize)),
                        Some(LPARAM(0)),
                    );
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut st = state.borrow_mut();
            if st.drag != DragMode::None {
                let (dx, dy) = mouse_dip(&st, lparam);
                match st.drag {
                    DragMode::Sv => {
                        st.sat = ((dx - SV_RECT.left) / SV_RECT.width()).clamp(0.0, 1.0);
                        st.val = (1.0 - (dy - SV_RECT.top) / SV_RECT.height()).clamp(0.0, 1.0);
                    }
                    DragMode::Hue => {
                        st.hue =
                            (((dy - HUE_RECT.top) / HUE_RECT.height()).clamp(0.0, 1.0)) * 359.9;
                    }
                    DragMode::None => {}
                }
                st.maybe_preview(false);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            } else {
                let (dx, dy) = mouse_dip(&st, lparam);
                let hand = SV_RECT.contains(dx, dy)
                    || HUE_RECT.contains(dx, dy)
                    || OK_RECT.contains(dx, dy)
                    || CANCEL_RECT.contains(dx, dy)
                    || CLOSE_RECT.contains(dx, dy)
                    || (0..SWATCH_COLORS.len()).any(|i| swatch_rect(i).contains(dx, dy));
                st.hover_hand = hand;
                let _ = unsafe {
                    SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok())
                };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut st = state.borrow_mut();
            if st.drag != DragMode::None {
                st.drag = DragMode::None;
                st.maybe_preview(true);
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED_MSG => {
            if let Ok(mut st) = state.try_borrow_mut() {
                st.drag = DragMode::None;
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

pub fn hsv_to_rgb(h_deg: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h_deg.rem_euclid(360.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;

    let h = if delta < 1e-5 {
        0.0
    } else if (max - rf).abs() < 1e-5 {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() < 1e-5 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    let s = if max < 1e-5 { 0.0 } else { delta / max };
    (h, s, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_rgb_roundtrip_preserves_primaries() {
        assert_eq!(hsv_to_rgb(0.0, 1.0, 1.0), (255, 0, 0));
        assert_eq!(hsv_to_rgb(120.0, 1.0, 1.0), (0, 255, 0));
        assert_eq!(hsv_to_rgb(240.0, 1.0, 1.0), (0, 0, 255));
        let (h, s, v) = rgb_to_hsv(0, 255, 0);
        assert!((h - 120.0).abs() < 0.5);
        assert!((s - 1.0).abs() < 0.01);
        assert!((v - 1.0).abs() < 0.01);
    }
}
