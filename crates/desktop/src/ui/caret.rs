//! 统一主编辑器与单行输入框（含表格单元格）的光标几何测量与闪烁辅助。

use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui::{
    Bounds, ContentMask, Context, Hsla, IntoElement, Pixels, Render, Styled, Task, Window, canvas,
    fill, point, px, size,
};

pub const CARET_BLINK_MS: u64 = 530;
pub const CARET_WIDTH_PX: f32 = 2.0;
pub const CARET_HEIGHT_RATIO: f32 = 1.2;

/// 编辑器或表格在 `paint` 阶段写入的光标绘制快照，供独立 `CaretOverlay` 脱离整树单独闪烁。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaretDrawSpec {
    pub bounds: Bounds<Pixels>,
    pub clip: Option<Bounds<Pixels>>,
    pub color: Hsla,
}

pub type CaretSlot = Rc<RefCell<Option<CaretDrawSpec>>>;

/// 独立光标闪烁叠加层：530 ms 节拍仅触发本轻量实体重绘，绝不唤醒 `EditorView` 或 `Workspace` 订阅。
pub struct CaretOverlay {
    slot: CaretSlot,
    visible: bool,
    last_bounds: Option<Bounds<Pixels>>,
    blink_task: Option<Task<()>>,
}

impl CaretOverlay {
    pub fn new(slot: CaretSlot) -> Self {
        Self {
            slot,
            visible: false,
            last_bounds: None,
            blink_task: None,
        }
    }

    pub fn start_blink(&mut self, cx: &mut Context<Self>) {
        self.blink_task.take();
        self.visible = true;
        self.blink_task = Some(spawn_caret_blink(cx, |this, _| {
            this.visible = !this.visible;
        }));
        cx.notify();
    }

    pub fn stop_blink(&mut self, cx: &mut Context<Self>) {
        self.blink_task.take();
        self.visible = false;
        self.last_bounds = None;
        *self.slot.borrow_mut() = None;
        cx.notify();
    }

    pub fn reset_visible(&mut self, cx: &mut Context<Self>) {
        if self.blink_task.is_some() {
            self.start_blink(cx);
        } else {
            self.visible = true;
            cx.notify();
        }
    }
}

impl Render for CaretOverlay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let slot = self.slot.clone();
        let visible = self.visible;
        let last_bounds = self.last_bounds;
        let weak = cx.weak_entity();
        canvas(
            |_, _, _| (),
            move |_, _, window, cx| {
                let spec = *slot.borrow();
                let Some(spec) = spec else {
                    return;
                };
                // 若本帧光标位置相对上次发生了移动（用户输入/导航），立刻实心显示并重同步节拍。
                let moved = last_bounds != Some(spec.bounds);
                if moved {
                    let bounds = spec.bounds;
                    let weak_next = weak.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = weak_next.update(cx, |this, cx| {
                            this.last_bounds = Some(bounds);
                            if this.blink_task.is_some() && !this.visible {
                                this.start_blink(cx);
                            }
                        });
                    });
                }
                if visible || moved {
                    if let Some(clip_bounds) = spec.clip {
                        window.with_content_mask(
                            Some(ContentMask { bounds: clip_bounds }),
                            |window| {
                                window.paint_quad(fill(spec.bounds, spec.color));
                            },
                        );
                    } else {
                        window.paint_quad(fill(spec.bounds, spec.color));
                    }
                }
            },
        )
        .absolute()
        .inset_0()
    }
}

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
