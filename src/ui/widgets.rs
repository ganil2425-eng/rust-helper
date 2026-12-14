#![allow(dead_code)]

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{ID2D1HwndRenderTarget, ID2D1SolidColorBrush};

use crate::ui::d2d::{
    AnimationEngine, D2dShared, draw_round_rect, draw_text, fill_circle, fill_round_rect,
};
use crate::ui::theme::{Theme, lerp_color, with_alpha};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl RectF {
    pub const fn new(left: f32, top: f32, width: f32, height: f32) -> Self {
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    pub fn width(self) -> f32 {
        self.right - self.left
    }

    pub fn height(self) -> f32 {
        self.bottom - self.top
    }

    pub fn d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionId {
    CloseWindow,
    PerfSilent,
    PerfBalanced,
    PerfTurbo,
    OpenPower,
    GpuEco,
    GpuStandard,
    GpuOptimized,
    StopGpuApps,
    ScreenAuto,
    Screen60,
    Screen144,
    KbModeCycle,
    KbSpeedCycle,
    KbColorPick,
    KbBright0,
    KbBright1,
    KbBright2,
    KbBright3,
    OpenExtra,
    BatteryFullOnce,
    ToggleStartup,
    OpenOverlay,
    QuitApp,
}

impl ActionId {
    pub fn anim_key(self) -> &'static str {
        match self {
            Self::CloseWindow => "close",
            Self::PerfSilent => "perf_silent",
            Self::PerfBalanced => "perf_bal",
            Self::PerfTurbo => "perf_turbo",
            Self::OpenPower => "open_power",
            Self::GpuEco => "gpu_eco",
            Self::GpuStandard => "gpu_std",
            Self::GpuOptimized => "gpu_opt",
            Self::StopGpuApps => "stop_gpu",
            Self::ScreenAuto => "scr_auto",
            Self::Screen60 => "scr_60",
            Self::Screen144 => "scr_144",
            Self::KbModeCycle => "kb_mode",
            Self::KbSpeedCycle => "kb_speed",
            Self::KbColorPick => "kb_color",
            Self::KbBright0 => "kb_b0",
            Self::KbBright1 => "kb_b1",
            Self::KbBright2 => "kb_b2",
            Self::KbBright3 => "kb_b3",
            Self::OpenExtra => "open_extra",
            Self::BatteryFullOnce => "bat_full",
            Self::ToggleStartup => "startup",
            Self::OpenOverlay => "overlay",
            Self::QuitApp => "quit",
        }
    }
}

pub struct ButtonItem {
    pub id: ActionId,
    pub rect: RectF,
    pub label: String,
    pub subtitle: Option<String>,
    pub active: bool,
    pub accent: D2D1_COLOR_F,
    pub swatch: Option<D2D1_COLOR_F>,
}

pub struct SliderItem {
    pub rect: RectF,
    pub min: i64,
    pub max: i64,
    pub value: i64,
    pub steps: &'static [i64],
    pub accent: D2D1_COLOR_F,
}

impl SliderItem {
    pub fn value_from_x(&self, x: f32) -> i64 {
        let pad = 8.0;
        let usable = (self.rect.width() - pad * 2.0).max(1.0);
        let ratio = ((x - (self.rect.left + pad)) / usable).clamp(0.0, 1.0);
        let raw = self.min as f32 + ratio * (self.max - self.min) as f32;
        snap_to_steps(raw.round() as i64, self.steps)
    }

    pub fn thumb_x(&self, animated_value: f32) -> f32 {
        let pad = 8.0;
        let usable = (self.rect.width() - pad * 2.0).max(1.0);
        let span = (self.max - self.min).max(1) as f32;
        let ratio = ((animated_value - self.min as f32) / span).clamp(0.0, 1.0);
        self.rect.left + pad + ratio * usable
    }
}

pub fn snap_to_steps(value: i64, steps: &[i64]) -> i64 {
    if steps.is_empty() {
        return value;
    }
    *steps
        .iter()
        .min_by_key(|&&s| (s - value).abs())
        .unwrap_or(&value)
}

pub fn draw_button(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    shared: &D2dShared,
    theme: &Theme,
    anim: &AnimationEngine,
    btn: &ButtonItem,
    hovered: bool,
) {
    let hover_t = anim.value(btn.id.anim_key(), if hovered { 1.0 } else { 0.0 });
    let base_bg = if btn.active {
        lerp_color(theme.button_main, with_alpha(btn.accent, 0.22), 0.75)
    } else {
        theme.button_main
    };
    let bg = lerp_color(base_bg, with_alpha(btn.accent, 0.16), hover_t * 0.45);
    let border = if btn.active {
        btn.accent
    } else {
        lerp_color(theme.border_main, btn.accent, hover_t * 0.65)
    };
    let border_w = if btn.active { 1.8 } else { 1.0 };

    fill_round_rect(rt, brush, btn.rect.d2d(), 6.0, bg);
    draw_round_rect(rt, brush, btn.rect.d2d(), 6.0, border_w, border);

    if let Some(swatch) = btn.swatch {
        let sw_rect = RectF::new(btn.rect.right - 20.0, btn.rect.top + 8.0, 12.0, 12.0);
        fill_round_rect(rt, brush, sw_rect.d2d(), 3.0, swatch);
    }

    if let Some(ref sub) = btn.subtitle {
        let top_rect = RectF::new(
            btn.rect.left + 4.0,
            btn.rect.top + 4.0,
            btn.rect.width() - 8.0,
            btn.rect.height() * 0.5,
        );
        let sub_rect = RectF::new(
            btn.rect.left + 4.0,
            btn.rect.top + btn.rect.height() * 0.48,
            btn.rect.width() - 8.0,
            btn.rect.height() * 0.44,
        );
        draw_text(
            rt,
            brush,
            &shared.text.body_center,
            top_rect.d2d(),
            &btn.label,
            theme.fore_main,
        );
        draw_text(
            rt,
            brush,
            &shared.text.small,
            sub_rect.d2d(),
            sub,
            theme.fore_muted,
        );
    } else {
        let text_rect = if btn.swatch.is_some() {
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
            text_rect.d2d(),
            &btn.label,
            theme.fore_main,
        );
    }
}

pub fn draw_slider(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    theme: &Theme,
    slider: &SliderItem,
    animated_val: f32,
) {
    let pad = 8.0;
    let cy = (slider.rect.top + slider.rect.bottom) * 0.5;
    let track = RectF::new(
        slider.rect.left + pad,
        cy - 2.0,
        slider.rect.width() - pad * 2.0,
        4.0,
    );
    fill_round_rect(rt, brush, track.d2d(), 2.0, theme.border_main);

    let thumb_x = slider.thumb_x(animated_val);
    let active_w = (thumb_x - (slider.rect.left + pad)).max(0.0);
    let active_track = RectF::new(slider.rect.left + pad, cy - 2.0, active_w, 4.0);
    fill_round_rect(rt, brush, active_track.d2d(), 2.0, slider.accent);

    for &step in slider.steps {
        let sx = slider.thumb_x(step as f32);
        fill_circle(rt, brush, sx, cy, 2.2, theme.fore_muted);
    }

    fill_circle(rt, brush, thumb_x, cy, 7.0, slider.accent);
    fill_circle(rt, brush, thumb_x, cy, 3.0, theme.fore_main);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_slider_snaps_to_fx506hf_steps_and_hit_tests_match_layout() {
        let steps = [60, 65, 70, 75, 80, 100];
        assert_eq!(snap_to_steps(78, &steps), 80);
        assert_eq!(snap_to_steps(91, &steps), 100);
        assert_eq!(snap_to_steps(52, &steps), 60);

        let rect = RectF::new(20.0, 40.0, 200.0, 32.0);
        assert!(rect.contains(100.0, 55.0));
        assert!(!rect.contains(10.0, 55.0));
        assert!(!rect.contains(100.0, 75.0));
    }
}
