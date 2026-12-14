use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_TOPMOST,
    KillTimer, LWA_ALPHA, PostMessageW, RegisterClassExW, SPI_GETWORKAREA, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, SystemParametersInfoW, WM_APP, WM_DESTROY, WM_ERASEBKGND,
    WM_NCCREATE, WM_PAINT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::ui::d2d::{D2dShared, HwndCanvas, draw_round_rect, draw_text, fill_round_rect};
use crate::ui::theme::{Theme, current_theme};

const IDT_TOAST_TICK: usize = 201;
const WM_APP_TOAST_EXPIRE: u32 = WM_APP + 22;
const TOAST_HOLD_MS: u64 = 1200;
const TOAST_FADE_MS: u64 = 300;
const TOAST_W: i32 = 240;
const TOAST_H: i32 = 46;

struct ToastState {
    shared: Rc<D2dShared>,
    canvas: HwndCanvas,
    text: String,
    accent_kind: u8,
    shown_at_ms: u64,
    fading: bool,
    visible: bool,
    seq: Arc<AtomicU64>,
}

pub struct ToastWindow {
    hwnd: HWND,
    state: Rc<RefCell<ToastState>>,
}

impl ToastWindow {
    pub fn create(shared: Rc<D2dShared>) -> Option<Self> {
        let hinst = unsafe { GetModuleHandleW(None) }.ok()?;
        let class_name = w!("RustHelperToastClass");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(toast_wndproc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&raw const wc) };

        let state = Rc::new(RefCell::new(ToastState {
            shared,
            canvas: HwndCanvas::new(),
            text: String::new(),
            accent_kind: 1,
            shown_at_ms: 0,
            fading: false,
            visible: false,
            seq: Arc::new(AtomicU64::new(0)),
        }));

        let raw_ptr = Rc::into_raw(Rc::clone(&state));
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TRANSPARENT,
                class_name,
                w!(""),
                WS_POPUP,
                0,
                0,
                TOAST_W,
                TOAST_H,
                None,
                None,
                Some(hinst.into()),
                Some(raw_ptr.cast()),
            )
        };
        let Ok(hwnd) = hwnd else {
            unsafe {
                drop(Rc::from_raw(raw_ptr));
            }
            return None;
        };

        let round_pref = 2u32; // DWMWCP_ROUND
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const round_pref).cast(),
                4,
            );
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA);
        }

        Some(Self { hwnd, state })
    }

    pub fn show(&self, text: &str, accent_kind: u8) {
        let now = unsafe { GetTickCount64() };
        let (seq_num, seq_ref) = {
            let mut st = self.state.borrow_mut();
            st.text = text.to_string();
            st.accent_kind = accent_kind;
            st.shown_at_ms = now;
            st.fading = false;
            st.visible = true;
            let next = st.seq.fetch_add(1, Ordering::AcqRel) + 1;
            (next, Arc::clone(&st.seq))
        };

        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let px_w = (TOAST_W as f32 * scale).round() as i32;
        let px_h = (TOAST_H as f32 * scale).round() as i32;

        let mut work = RECT::default();
        let _ = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&raw mut work).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        let x = work.left + ((work.right - work.left) - px_w) / 2;
        let y = work.bottom - px_h - (72.0 * scale).round() as i32;

        unsafe {
            let _ = KillTimer(Some(self.hwnd), IDT_TOAST_TICK);
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 235, LWA_ALPHA);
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
            if SetTimer(Some(self.hwnd), IDT_TOAST_TICK, 120, None) == 0 {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        invalidate_toast(self.hwnd, &self.state);

        let hwnd_raw = self.hwnd.0 as usize;
        let _ = std::thread::Builder::new()
            .name("toast-expire".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(
                    TOAST_HOLD_MS + TOAST_FADE_MS + 350,
                ));
                if seq_ref.load(Ordering::Acquire) == seq_num {
                    let target = HWND(hwnd_raw as *mut core::ffi::c_void);
                    unsafe {
                        let _ = PostMessageW(
                            Some(target),
                            WM_APP_TOAST_EXPIRE,
                            WPARAM(seq_num as usize),
                            LPARAM(0),
                        );
                    }
                }
            });
    }

    pub fn hide_now(&self) {
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.visible = false;
            st.fading = false;
            st.seq.fetch_add(1, Ordering::AcqRel);
            st.canvas.drop_target();
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), IDT_TOAST_TICK);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_HIDEWINDOW | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for ToastWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), IDT_TOAST_TICK);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn invalidate_toast(hwnd: HWND, state: &RefCell<ToastState>) {
    let Ok(mut st) = state.try_borrow_mut() else {
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return;
    };
    let theme = current_theme();
    let shared = Rc::clone(&st.shared);
    let text = st.text.clone();
    let accent = accent_for(&theme, st.accent_kind);

    if let Ok((rt, brush)) = st.canvas.ensure_target(&shared, hwnd) {
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&raw const theme.form_back));
        }
        let rect = D2D_RECT_F {
            left: 1.0,
            top: 1.0,
            right: (TOAST_W - 1) as f32,
            bottom: (TOAST_H - 1) as f32,
        };
        fill_round_rect(rt, brush, rect, 10.0, theme.card_back);
        draw_round_rect(rt, brush, rect, 10.0, 1.5, accent);
        draw_text(
            rt,
            brush,
            &shared.text.body_center,
            rect,
            &text,
            theme.fore_main,
        );
        if unsafe { rt.EndDraw(None, None) }.is_err() {
            st.canvas.drop_target();
        }
    }
    let _ = unsafe { ValidateRect(Some(hwnd), None) };
}

fn accent_for(theme: &Theme, kind: u8) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
    match kind {
        0 => theme.accent_eco,
        2 => theme.accent_turbo,
        3 => theme.accent_custom,
        _ => theme.accent_standard,
    }
}

unsafe extern "system" fn toast_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe {
            &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
        };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<ToastState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            if let Ok(mut st) = unsafe { &*ptr }.try_borrow_mut() {
                st.canvas.resize(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let state = unsafe { &*ptr };
            invalidate_toast(hwnd, state);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDT_TOAST_TICK => {
            let now = unsafe { GetTickCount64() };
            let state = unsafe { &*ptr };
            let Ok((shown_at, already_fading)) =
                state.try_borrow().map(|st| (st.shown_at_ms, st.fading))
            else {
                return LRESULT(0);
            };
            let elapsed = now.saturating_sub(shown_at);
            if elapsed >= TOAST_HOLD_MS + TOAST_FADE_MS {
                if let Ok(mut st) = state.try_borrow_mut() {
                    st.visible = false;
                    st.fading = false;
                    st.seq.fetch_add(1, Ordering::AcqRel);
                    st.canvas.drop_target();
                }
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_TOAST_TICK);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_HIDEWINDOW | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            } else if elapsed > TOAST_HOLD_MS {
                if !already_fading {
                    if let Ok(mut st) = state.try_borrow_mut() {
                        st.fading = true;
                    }
                    unsafe {
                        let _ = SetTimer(Some(hwnd), IDT_TOAST_TICK, 16, None);
                    }
                }
                let fade = 1.0 - (elapsed - TOAST_HOLD_MS) as f32 / TOAST_FADE_MS as f32;
                let alpha = (fade.clamp(0.0, 1.0) * 235.0) as u8;
                unsafe {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                }
            }
            LRESULT(0)
        }
        WM_APP_TOAST_EXPIRE => {
            let state = unsafe { &*ptr };
            let current_seq = state
                .try_borrow()
                .map(|st| st.seq.load(Ordering::Acquire))
                .unwrap_or(0);
            if current_seq == wparam.0 as u64 {
                if let Ok(mut st) = state.try_borrow_mut() {
                    st.visible = false;
                    st.fading = false;
                    st.seq.fetch_add(1, Ordering::AcqRel);
                    st.canvas.drop_target();
                }
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_TOAST_TICK);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_HIDEWINDOW | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                    let _ = ShowWindow(hwnd, SW_HIDE);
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
