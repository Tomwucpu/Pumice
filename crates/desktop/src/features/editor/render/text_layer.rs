//! 富文本子行底层文本/Ruby/公式绘制与表格单元格富文本渲染。

use std::{ops::Range, rc::Rc};

use gpui::{prelude::*, *};

use super::super::{
    geometry::Geometry,
    projection::{
        InlinePictureMeta, Projection, RichSubline, RowLayout, shape_unwrapped_line,
    },
    state::ShapeEntry,
};
use crate::ui::theme::{Theme, fade};

pub(in super::super) struct RichCellPicturePlacement {
    pub origin: Point<Pixels>,
    pub width: Pixels,
    pub height: Pixels,
    pub meta: InlinePictureMeta,
    pub icon_only: bool,
}

pub(in super::super) struct RichCellRender {
    pub element: AnyElement,
    pub height: Pixels,
    pub pictures: Vec<RichCellPicturePlacement>,
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn render_rich_cell(
    table_start: usize,
    cell_id: crate::features::table::Cell,
    projection: &Projection,
    sublines: Rc<Vec<RichSubline>>,
    selection: Option<Range<usize>>,
    sel_color: Hsla,
    caret: Option<(usize, bool)>,
    caret_slot: Option<crate::ui::caret::CaretSlot>,
    width: Pixels,
    alignment: pumice_core::Alignment,
    cell_layouts: Option<std::rc::Rc<std::cell::RefCell<std::collections::HashMap<(usize, crate::features::table::Cell), super::super::CachedCellLayout>>>>,
    render_epoch: u64,
    theme: Theme,
    window: &Window,
) -> RichCellRender {
    let line_height = projection.line_height;
    let height = if sublines.is_empty() {
        line_height
    } else {
        sublines
            .iter()
            .fold(px(0.), |total, sub| total + sub.height(line_height))
    };
    let mut pictures = Vec::new();
    let mut pic_y = px(0.);
    for sub in sublines.iter() {
        let indent = super::super::geometry::aligned_subline_indent(width, sub.width(), alignment);
        for chunk in &sub.chunks {
            if let Some((meta, pic_w, pic_h)) = &chunk.inline_picture {
                pictures.push(RichCellPicturePlacement {
                    origin: point(indent + chunk.x_start, pic_y + sub.extra_top + chunk.y_offset),
                    width: *pic_w,
                    height: *pic_h,
                    meta: meta.clone(),
                    icon_only: false,
                });
            }
            if let Some((meta, icon_slot_w)) = &chunk.source_pic_icon {
                pictures.push(RichCellPicturePlacement {
                    origin: point(indent + chunk.x_start - *icon_slot_w, pic_y + sub.extra_top),
                    width: *icon_slot_w,
                    height: line_height,
                    meta: meta.clone(),
                    icon_only: true,
                });
            }
        }
        pic_y += sub.height(line_height);
    }
    let scale_factor = window.scale_factor();
    let selected_code_bg =
        Hsla::from(theme.markdown.inline_code_bg).blend(sel_color.opacity(0.65));
    let caret_color: Hsla = theme.accent.primary.into();
    let projection = projection.clone();
    let sublines_for_prepaint = Rc::clone(&sublines);
    let proj_for_prepaint = projection.clone();
    let element = canvas(
        move |bounds, _, _| {
            if let Some(cache) = &cell_layouts {
                cache.borrow_mut().insert(
                    (table_start, cell_id),
                    super::super::CachedCellLayout {
                        bounds,
                        sublines: Rc::clone(&sublines_for_prepaint),
                        projection: proj_for_prepaint.clone(),
                        alignment,
                        scale_factor,
                        render_epoch,
                    },
                );
            }
        },
        move |bounds, _, window, cx| {
            let mut y = bounds.top();
            for sub in sublines.iter() {
                // 对齐对象包含各类胶囊左右内边距，文字与胶囊一起移动。
                let indent = super::super::geometry::aligned_subline_indent(
                    bounds.size.width,
                    sub.width(),
                    alignment,
                );
                let origin = point(bounds.left() + indent, y);
                let code_sel = selection.as_ref().map(|range| (range, selected_code_bg));
                Geometry::paint_subline_pills(
                    sub,
                    &projection,
                    origin,
                    line_height,
                    code_sel,
                    &theme,
                    window,
                );
                for (hit_range, hit_bg) in projection.hit_bg_spans() {
                    let start = hit_range.start.max(sub.display_range.start);
                    let end = hit_range.end.min(sub.display_range.end);
                    if start < end {
                        Geometry::for_each_subline_span_rect(
                            sub,
                            origin,
                            line_height,
                            &(start..end),
                            |rect| window.paint_quad(fill(rect, hit_bg)),
                        );
                    }
                }
                if let Some(sel) = &selection {
                    Geometry::paint_subline_selection(
                        sub,
                        &projection,
                        origin,
                        line_height,
                        sel,
                        sel_color,
                        window,
                    );
                }
                paint_rich_subline_text(sub, origin, line_height, false, window, cx);
                y += sub.height(line_height);
            }
            if let Some((offset, true)) = caret {
                let rect = super::super::geometry::rich_cell_caret_bounds(
                    &sublines,
                    &projection,
                    bounds,
                    alignment,
                    offset,
                    scale_factor,
                );
                if let Some(slot) = &caret_slot {
                    *slot.borrow_mut() = Some(crate::ui::caret::CaretDrawSpec {
                        bounds: rect,
                        clip: Some(window.content_mask().bounds),
                        color: caret_color,
                    });
                } else {
                    window.paint_quad(fill(rect, caret_color));
                }
            }
        },
    )
    .w_full()
    .h(height)
    .into_any_element();
    RichCellRender {
        element,
        height,
        pictures,
    }
}

pub(in super::super) fn paint_rich_subline_text(
    sub: &RichSubline,
    origin: Point<Pixels>,
    line_height: Pixels,
    paint_background: bool,
    window: &mut Window,
    cx: &mut App,
) {
    for chunk in &sub.chunks {
        let origin = origin + point(chunk.x_start, sub.extra_top + chunk.y_offset);
        if let Some(ruby_segs) = &chunk.ruby {
            let mut x = origin.x;
            for seg in ruby_segs {
                let base_origin = point(x + seg.base_x, origin.y + seg.base_y);
                let rt_origin = point(x + seg.rt_x, origin.y + seg.rt_y);
                if seg.rt.len() > 0 {
                    let _ = seg
                        .rt
                        .paint(rt_origin, seg.rt_h, TextAlign::Left, None, window, cx);
                }
                if seg.base.len() > 0 {
                    let _ = seg
                        .base
                        .paint(base_origin, line_height, TextAlign::Left, None, window, cx);
                }
                x += seg.slot_w;
            }
        } else if let Some(image) = &chunk.formula {
            let size = size(
                chunk.x_end - chunk.x_start,
                (image.ascent + image.descent) * chunk.formula_scale,
            );
            let _ = window.paint_image(
                Bounds::new(origin, size),
                Corners::default(),
                image.image.clone(),
                0,
                false,
            );
        } else if let Some(text) = &chunk.shaped {
            if paint_background {
                let _ =
                    text.paint_background(origin, line_height, TextAlign::Left, None, window, cx);
            }
            let _ = text.paint(origin, line_height, TextAlign::Left, None, window, cx);
        }
    }
}

fn shape_space_marker(
    text: &'static str,
    font_size: Pixels,
    color: Hsla,
    theme: &Theme,
    window: &Window,
) -> WrappedLine {
    shape_unwrapped_line(
        window.text_system(),
        text.into(),
        font_size,
        &[TextRun {
            len: text.len(),
            font: font(theme.mono()),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }],
    )
}

/// 对齐 Typora 源码视图，把箭头画在真实空格的排版坐标上，不注册独立命中区域。
pub(super) fn paint_source_space_marker(
    origin: Point<Pixels>,
    font_size: Pixels,
    line_height: Pixels,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) {
    let arrow = shape_space_marker("↓", font_size, fade(theme.text.primary, 0.3), theme, window);
    let _ = arrow.paint(origin, line_height, TextAlign::Left, None, window, cx);
}

pub(super) fn render_text_layer(
    shape: &Rc<ShapeEntry>,
    line_height: Pixels,
    theme: Theme,
) -> AnyElement {
    let shape = Rc::clone(shape);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let projection = &shape.projection;
            let arrow_ends = &projection.space_hard_break_ends;
            // 独立绘制行尾提示，保持文字排版、选区与光标的字节映射。
            let arrow = (!arrow_ends.is_empty()).then(|| {
                shape_space_marker(
                    "↓",
                    projection.font_size,
                    fade(theme.text.muted, 0.72),
                    &theme,
                    window,
                )
            });
            let paint_arrow = |origin: Point<Pixels>, window: &mut Window, cx: &mut App| {
                if let Some(arrow) = &arrow {
                    // 行宽用满时借用右边距，靠近视口裁切边界时仍保留完整字形。
                    let right = window.content_mask().bounds.right();
                    let x = origin.x.min(right - arrow.width());
                    let _ = arrow.paint(
                        point(x, origin.y),
                        line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            };
            match &shape.layout {
                RowLayout::Rich(sublines) => {
                    let mut breaks = projection.hard_breaks.iter()
                        .zip(&projection.hard_break_sources)
                        .peekable();
                    let mut sub_y = bounds.top();
                    for (index, sub) in sublines.iter().enumerate() {
                        paint_rich_subline_text(
                            sub,
                            point(bounds.left(), sub_y),
                            line_height,
                            false,
                            window,
                            cx,
                        );
                        let line_end = breaks
                            .next_if(|(display, _)| **display == sub.display_range.end)
                            .map(|(_, source)| source.start)
                            .or_else(|| (index + 1 == sublines.len()).then_some(projection.source_end));
                        if line_end.is_some_and(|end| arrow_ends.binary_search(&end).is_ok()) {
                            paint_arrow(
                                point(bounds.left() + sub.width(), sub_y + sub.extra_top),
                                window,
                                cx,
                            );
                        }
                        sub_y += sub.height(line_height);
                    }
                }
                RowLayout::Wrapped(lines) => {
                    let mut y = bounds.top();
                    for (index, line) in lines.iter().enumerate() {
                        let origin = point(bounds.left(), y);
                        let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
                        if index + 1 == lines.len()
                            && arrow_ends.binary_search(&projection.source_end).is_ok()
                            && let Some(end) = line.position_for_index(line.len(), line_height)
                        {
                            paint_arrow(origin + end, window, cx);
                        }
                        y += line.size(line_height).height;
                    }
                }
            }
        },
    )
    .size_full()
    .into_any_element()
}
