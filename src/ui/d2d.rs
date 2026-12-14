#![allow(dead_code)] // Full helper set consumed in Phases 5-7

use std::collections::HashMap;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory,
    ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{Result as WinResult, w};

#[derive(Debug, Clone, Copy)]
struct AnimTrack {
    from: f32,
    to: f32,
    start_ms: u64,
    duration_ms: u64,
    current: f32,
}

#[derive(Default)]
pub struct AnimationEngine {
    tracks: HashMap<&'static str, AnimTrack>,
}

impl AnimationEngine {
    pub fn new() -> Self {
        Self {
            tracks: HashMap::new(),
        }
    }

    pub fn start(&mut self, key: &'static str, from: f32, to: f32, duration_ms: u64, now_ms: u64) {
        let actual_from = self.tracks.get(key).map(|t| t.current).unwrap_or(from);
        if (actual_from - to).abs() < 0.001 || duration_ms == 0 {
            self.tracks.insert(
                key,
                AnimTrack {
                    from: to,
                    to,
                    start_ms: now_ms,
                    duration_ms: 0,
                    current: to,
                },
            );
            return;
        }
        self.tracks.insert(
            key,
            AnimTrack {
                from: actual_from,
                to,
                start_ms: now_ms,
                duration_ms,
                current: actual_from,
            },
        );
    }

    /// Advances active animations and returns `true` if any track is still running.
    pub fn step(&mut self, now_ms: u64) -> bool {
        let mut active = false;
        for track in self.tracks.values_mut() {
            if track.duration_ms == 0 {
                track.current = track.to;
                continue;
            }
            let elapsed = now_ms.saturating_sub(track.start_ms);
            if elapsed >= track.duration_ms {
                track.current = track.to;
            } else {
                let raw_t = elapsed as f32 / track.duration_ms as f32;
                let eased = 1.0 - (1.0 - raw_t).powi(3);
                track.current = track.from + (track.to - track.from) * eased;
                active = true;
            }
        }
        active
    }

    pub fn value(&self, key: &'static str, fallback: f32) -> f32 {
        self.tracks.get(key).map(|t| t.current).unwrap_or(fallback)
    }
}

pub struct TextStyles {
    pub title: IDWriteTextFormat,
    pub section: IDWriteTextFormat,
    pub body: IDWriteTextFormat,
    pub body_center: IDWriteTextFormat,
    pub small: IDWriteTextFormat,
    pub small_right: IDWriteTextFormat,
}

impl TextStyles {
    pub fn build(dwrite: &IDWriteFactory, scale: f32) -> WinResult<Self> {
        let s = scale.clamp(0.5, 2.5);
        let title = create_text_format(
            dwrite,
            (14.5 * s).max(8.0),
            DWRITE_FONT_WEIGHT_BOLD,
            true,
            false,
        )?;
        let section = create_text_format(
            dwrite,
            (12.5 * s).max(7.0),
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            false,
            false,
        )?;
        let body = create_text_format(
            dwrite,
            (12.0 * s).max(7.0),
            DWRITE_FONT_WEIGHT_NORMAL,
            false,
            false,
        )?;
        let body_center = create_text_format(
            dwrite,
            (12.0 * s).max(7.0),
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            true,
            true,
        )?;
        let small = create_text_format(
            dwrite,
            (11.0 * s).max(6.0),
            DWRITE_FONT_WEIGHT_NORMAL,
            false,
            false,
        )?;
        let small_right = create_text_format(
            dwrite,
            (11.0 * s).max(6.0),
            DWRITE_FONT_WEIGHT_NORMAL,
            false,
            false,
        )?;
        unsafe {
            small_right.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            small_right.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        }
        Ok(Self {
            title,
            section,
            body,
            body_center,
            small,
            small_right,
        })
    }
}

pub struct D2dShared {
    pub d2d: ID2D1Factory,
    pub dwrite: IDWriteFactory,
    pub text: TextStyles,
}

impl D2dShared {
    pub fn new() -> WinResult<Self> {
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let text = TextStyles::build(&dwrite, 1.0)?;

        Ok(Self { d2d, dwrite, text })
    }

    pub fn build_scaled_styles(&self, scale: f32) -> WinResult<TextStyles> {
        TextStyles::build(&self.dwrite, scale)
    }
}

fn create_text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    center_y: bool,
    center_x: bool,
) -> WinResult<IDWriteTextFormat> {
    let fmt = unsafe {
        dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("en-us"),
        )?
    };
    unsafe {
        fmt.SetTextAlignment(if center_x {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        })?;
        fmt.SetParagraphAlignment(if center_y {
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER
        } else {
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR
        })?;
    }
    Ok(fmt)
}

pub struct HwndCanvas {
    target: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
}

impl HwndCanvas {
    pub fn new() -> Self {
        Self {
            target: None,
            brush: None,
        }
    }

    pub fn drop_target(&mut self) {
        self.brush = None;
        self.target = None;
    }

    pub fn resize(&mut self, hwnd: HWND) {
        let Some(ref target) = self.target else {
            return;
        };
        let mut rc = RECT::default();
        if unsafe { GetClientRect(hwnd, &raw mut rc) }.is_ok() {
            let size = D2D_SIZE_U {
                width: (rc.right - rc.left).max(1) as u32,
                height: (rc.bottom - rc.top).max(1) as u32,
            };
            let _ = unsafe { target.Resize(&raw const size) };
        }
    }

    pub fn ensure_target(
        &mut self,
        shared: &D2dShared,
        hwnd: HWND,
    ) -> WinResult<(&ID2D1HwndRenderTarget, &ID2D1SolidColorBrush)> {
        if self.target.is_none() {
            let mut rc = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &raw mut rc) };
            let pixel_size = D2D_SIZE_U {
                width: (rc.right - rc.left).max(1) as u32,
                height: (rc.bottom - rc.top).max(1) as u32,
            };
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 0.0,
                dpiY: 0.0,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: pixel_size,
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let target = unsafe {
                shared
                    .d2d
                    .CreateHwndRenderTarget(&raw const rt_props, &raw const hwnd_props)?
            };
            let white = D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            };
            let brush = unsafe { target.CreateSolidColorBrush(&raw const white, None)? };
            self.target = Some(target);
            self.brush = Some(brush);
        }
        Ok((
            self.target.as_ref().expect("target"),
            self.brush.as_ref().expect("brush"),
        ))
    }
}

pub fn fill_round_rect(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    rect: D2D_RECT_F,
    radius: f32,
    color: D2D1_COLOR_F,
) {
    let rr = D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    unsafe {
        brush.SetColor(&raw const color);
        rt.FillRoundedRectangle(&raw const rr, brush);
    }
}

pub fn draw_round_rect(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    rect: D2D_RECT_F,
    radius: f32,
    width: f32,
    color: D2D1_COLOR_F,
) {
    let rr = D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    unsafe {
        brush.SetColor(&raw const color);
        rt.DrawRoundedRectangle(&raw const rr, brush, width, None);
    }
}

pub fn fill_circle(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    radius: f32,
    color: D2D1_COLOR_F,
) {
    let rect = D2D_RECT_F {
        left: cx - radius,
        top: cy - radius,
        right: cx + radius,
        bottom: cy + radius,
    };
    fill_round_rect(rt, brush, rect, radius, color);
}

pub fn draw_text(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    text: &str,
    color: D2D1_COLOR_F,
) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        brush.SetColor(&raw const color);
        rt.DrawText(
            &utf16,
            fmt,
            &raw const rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_engine_completes_and_reports_idle() {
        let mut anim = AnimationEngine::new();
        anim.start("hover", 0.0, 1.0, 180, 1000);
        assert!(anim.step(1090));
        let mid = anim.value("hover", 0.0);
        assert!(mid > 0.5 && mid < 1.0);
        assert!(!anim.step(1200));
        assert_eq!(anim.value("hover", 0.0), 1.0);
    }
}
