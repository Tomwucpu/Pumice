//! 统一主编辑器与单行输入框（含表格单元格）的光标几何测量与闪烁辅助。

use std::time::Duration;

use gpui::{Bounds, Context, Pixels, Task, point, px, size};

pub const CARET_BLINK_MS: u64 = 530;
pub const CARET_WIDTH_PX: f32 = 2.0;
pub const CARET_HEIGHT_RATIO: f32 = 1.2;

/// 启动统一节拍的光标闪烁任务。
pub fn spawn_caret_blink<T: 'static>(
    cx: &mut Context<T>,
    mut on_tick: impl FnMut(&mut T, &mut Context<T>) + 'static,
) -> Task<()> {
    cx.spawn(async move |weak, cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(CARET_BLINK_MS))
                .await;
            let alive = weak.update(cx, |this, cx| {
                on_tick(this, cx);
                cx.notify();
            });
            if alive.is_err() {
                break;
            }
        }
    })
}

/// 计算设备像素对齐的光标矩形：统一粗细、按字号等比例自适应高度并垂直居中于行高。
pub fn caret_bounds(
    x: Pixels,
    row_top: Pixels,
    font_size: Pixels,
    line_height: Pixels,
    scale_factor: f32,
) -> Bounds<Pixels> {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let snap = |val: f32| (val * scale).round() / scale;
    let width = (CARET_WIDTH_PX * scale).round().max(1.0) / scale;
    let raw_h = (f32::from(font_size) * CARET_HEIGHT_RATIO)
        .min(f32::from(line_height))
        .max(1.0);
    let height = (raw_h * scale).round().max(1.0) / scale;
    let y = f32::from(row_top) + (f32::from(line_height) - height) * 0.5;
    Bounds::new(
        point(px(snap(f32::from(x))), px(snap(y))),
        size(px(width), px(height)),
    )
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
    fn caret_bounds_snaps_to_device_pixels_across_dpi_scales() {
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            for offset in [10.13_f32, 42.5, 100.77] {
                let bounds = caret_bounds(px(offset), px(20.3), px(16.), px(25.6), scale);
                assert_device_aligned(bounds.origin.x, scale, "x");
                assert_device_aligned(bounds.origin.y, scale, "y");
                assert_device_aligned(bounds.size.width, scale, "width");
                assert_device_aligned(bounds.size.height, scale, "height");
                assert!(bounds.size.width >= px(1.));
            }
        }
    }

    #[test]
    fn caret_height_scales_proportionally_with_font_and_centers_in_line_height() {
        let cases = [
            ("body", 16.0_f32, 25.6_f32),
            ("h1", 36.0, 43.2),
            ("h2", 28.0, 34.3),
            ("code", 14.4, 24.0),
            ("table_cell", 14.0, 22.4),
        ];
        for (name, font_size, line_height) in cases {
            let bounds = caret_bounds(px(12.), px(100.), px(font_size), px(line_height), 1.0);
            let h = f32::from(bounds.size.height);
            let expected = (font_size * CARET_HEIGHT_RATIO).min(line_height).round();
            assert!((h - expected).abs() < 1e-3, "{name}: {h} != {expected}");
            let top_gap = f32::from(bounds.origin.y) - 100.0;
            let bottom_gap = (100.0 + line_height) - f32::from(bounds.bottom());
            assert!(
                (top_gap - bottom_gap).abs() <= 1.0,
                "{name}: 未垂直居中 (top={top_gap}, bottom={bottom_gap})"
            );
        }
    }
}
