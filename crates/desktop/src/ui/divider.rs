//! 水平与垂直 1px 分割线组件。

use gpui::{
    App, Bounds, IntoElement, ParentElement, Pixels, RenderOnce, Styled, Window, canvas, div, fill,
    point, px, size,
};

use crate::ui::theme::ActiveTheme;

#[derive(IntoElement)]
pub struct Divider {
    vertical: bool,
    height: Option<f32>,
    margin_x: f32,
    margin_y: f32,
    floating: bool,
    snap_ceil: bool,
}

impl Divider {
    pub fn horizontal() -> Self {
        Self {
            vertical: false,
            height: None,
            margin_x: 0.,
            margin_y: 0.,
            floating: false,
            snap_ceil: false,
        }
    }

    pub fn vertical(height: f32) -> Self {
        Self {
            vertical: true,
            height: Some(height),
            margin_x: 0.,
            margin_y: 0.,
            floating: false,
            snap_ceil: false,
        }
    }

    pub fn mx(mut self, margin: f32) -> Self {
        self.margin_x = margin;
        self
    }

    pub fn my(mut self, margin: f32) -> Self {
        self.margin_y = margin;
        self
    }

    /// 用于悬浮工具栏内部的主题自适应分隔线（读取 `theme.overlay.floating_bar_divider`）。
    pub fn floating(mut self) -> Self {
        self.floating = true;
        self
    }

    /// 将水平分割线高度向上取整为整数物理像素（`ceil(1.0 * scale)`）并对齐设备像素网格，
    /// 避免非整数 DPI 下出现 1px 与 2px 粗细不一及滚动闪烁。
    pub fn snap_ceil(mut self) -> Self {
        self.snap_ceil = true;
        self
    }
}

fn normalize_scale(scale_factor: f32) -> f32 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

/// 返回对应 `ceil(1.0 * scale)` 个整数物理像素的逻辑高度。
fn snapped_rule_height(scale_factor: f32) -> f32 {
    let scale = normalize_scale(scale_factor);
    scale.ceil().max(1.0) / scale
}

/// 将水平分割线顶边与高度同时对齐到整数物理像素，消除亚像素导致的粗细不一。
fn snap_horizontal_rule_bounds(bounds: Bounds<Pixels>, scale_factor: f32) -> Bounds<Pixels> {
    let scale = normalize_scale(scale_factor);
    let y = (f32::from(bounds.origin.y) * scale).round() / scale;
    let h = snapped_rule_height(scale);
    Bounds::new(point(bounds.origin.x, px(y)), size(bounds.size.width, px(h)))
}

impl RenderOnce for Divider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let color = if self.floating {
            theme.overlay.floating_bar_divider
        } else {
            theme.borders.subtle
        };

        if self.vertical {
            let mut el = div()
                .flex_shrink_0()
                .bg(color)
                .w(px(1.))
                .h(px(self.height.unwrap_or(16.)));
            if self.margin_x != 0. {
                el = el.mx(px(self.margin_x));
            }
            if self.margin_y != 0. {
                el = el.my(px(self.margin_y));
            }
            return el;
        }

        let make_line = |window: &Window| {
            if self.snap_ceil {
                let h = snapped_rule_height(window.scale_factor());
                div()
                    .relative()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(h))
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let snapped =
                                    snap_horizontal_rule_bounds(bounds, window.scale_factor());
                                window.paint_quad(fill(snapped, color));
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
            } else {
                div().flex_shrink_0().bg(color).h(px(1.)).w_full()
            }
        };

        // 水平分割线带左右内缩时使用 padding 容器包裹，避免 w_full() + mx() 叠加导致右侧溢出。
        if self.margin_x != 0. {
            let mut wrap = div().w_full().flex_shrink_0().px(px(self.margin_x));
            if self.margin_y != 0. {
                wrap = wrap.py(px(self.margin_y));
            }
            return wrap.child(make_line(window));
        }

        let mut el = make_line(window);
        if self.margin_y != 0. {
            el = el.my(px(self.margin_y));
        }
        el
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_device_aligned(value: Pixels, scale: f32, label: &str) {
        let dev = f32::from(value) * scale;
        assert!(
            (dev - dev.round()).abs() < 1e-4,
            "{label} ({dev}) 未对齐设备像素 (scale={scale})"
        );
    }

    #[test]
    fn snapped_rule_height_uses_ceil_device_pixels() {
        let cases = [
            (1.0_f32, 1.0_f32),
            (1.25, 2.0),
            (1.5, 2.0),
            (1.75, 2.0),
            (2.0, 2.0),
        ];
        for (scale, expected_dev_px) in cases {
            let dev_px = snapped_rule_height(scale) * scale;
            assert!(
                (dev_px - expected_dev_px).abs() < 1e-4,
                "scale={scale}: expected {expected_dev_px}px, got {dev_px}px"
            );
        }
        for invalid in [0.0_f32, -1.5, f32::NAN, f32::INFINITY] {
            let h = snapped_rule_height(invalid);
            assert!(
                (h - 1.0).abs() < 1e-4,
                "invalid scale={invalid}: expected 1.0, got {h}"
            );
        }
    }

    #[test]
    fn snap_horizontal_rule_bounds_aligns_top_and_bottom_across_dpi_scales() {
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            let expected_dev_h = scale.ceil().max(1.0);
            for offset in [0.0_f32, 10.13, 42.37, 100.5, 233.89] {
                let raw = Bounds::new(point(px(16.), px(offset)), size(px(500.), px(1.)));
                let snapped = snap_horizontal_rule_bounds(raw, scale);
                assert_eq!(snapped.origin.x, raw.origin.x);
                assert_eq!(snapped.size.width, raw.size.width);
                assert_device_aligned(snapped.origin.y, scale, "top");
                assert_device_aligned(snapped.bottom(), scale, "bottom");
                let dev_h = f32::from(snapped.size.height) * scale;
                assert!(
                    (dev_h - expected_dev_h).abs() < 1e-4,
                    "scale={scale}, offset={offset}: expected {expected_dev_h}px, got {dev_h}px"
                );
            }
        }
    }
}
