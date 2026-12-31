//! 排版几何测量、点击命中反算、行内代码胶囊与选区绘制。

use std::{collections::BTreeMap, ops::Range, rc::Rc};

use gpui::*;
use pumice_core::Selection;

use super::{
    projection::{Projection, RichChunk, RichSubline, RowLayout},
    state::ShapeEntry,
};
use crate::ui::theme::{Theme, fade, metrics};

/// 光标绘制所需的水平坐标、垂直行顶（含行内缩放/位移片段的 `y_offset`）与生效字号。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CaretGeometry {
    pub x: Pixels,
    pub row_top: Pixels,
    pub font_size: Pixels,
}

pub(crate) struct Geometry {
    pub bounds: Bounds<Pixels>,
    pub shape: Rc<ShapeEntry>,
    pub line_height: Pixels,
    pub selection: Hsla,
}

impl Geometry {
    #[inline]
    fn layout(&self) -> &RowLayout {
        &self.shape.layout
    }

    #[inline]
    pub(crate) fn projection(&self) -> &Projection {
        &self.shape.projection
    }

    #[inline]
    fn bg_spans(&self) -> &[(Range<usize>, Hsla)] {
        &self.shape.bg_spans
    }
    fn rich_x_in_subline(sub: &RichSubline, display_pos: usize) -> Pixels {
        for chunk in &sub.chunks {
            if display_pos <= chunk.display_range.start {
                return chunk.x_start;
            }
            if display_pos <= chunk.display_range.end {
                let local = display_pos - chunk.display_range.start;
                return chunk.shaped.as_ref().map_or_else(
                    || {
                        if local * 2 >= chunk.display_range.len() {
                            chunk.x_end
                        } else {
                            chunk.x_start
                        }
                    },
                    |text| chunk.x_start + text.unwrapped_layout.x_for_index(local),
                );
            }
        }
        sub.chunks.last().map_or(px(0.), |c| c.x_end)
    }

    fn rich_span_x_range(
        sub: &RichSubline,
        seg_start: usize,
        seg_end: usize,
    ) -> (Pixels, Pixels) {
        let x0 = sub
            .chunks
            .iter()
            .find(|c| c.display_range.start <= seg_start && seg_start < c.display_range.end)
            .map_or_else(
                || Self::rich_x_in_subline(sub, seg_start),
                |chunk| {
                    let local = seg_start - chunk.display_range.start;
                    chunk.shaped.as_ref().map_or(chunk.x_start, |text| {
                        chunk.x_start + text.unwrapped_layout.x_for_index(local)
                    })
                },
            );
        let x1 = sub
            .chunks
            .iter()
            .find(|c| c.display_range.start < seg_end && seg_end <= c.display_range.end)
            .map_or_else(
                || Self::rich_x_in_subline(sub, seg_end),
                |chunk| {
                    let local = seg_end - chunk.display_range.start;
                    chunk.shaped.as_ref().map_or(chunk.x_end, |text| {
                        chunk.x_start + text.unwrapped_layout.x_for_index(local)
                    })
                },
            );
        (x0, x1)
    }

    fn rich_caret_x(sub: &RichSubline, display_pos: usize, projection: &Projection) -> Pixels {
        let starts_pill = projection
            .code_spans()
            .iter()
            .chain(projection.key_spans.iter())
            .chain(projection.footnote_spans.iter())
            .chain(projection.bg_pill_spans().iter().map(|(r, _)| r))
            .any(|r| r.start == display_pos);
        if starts_pill
            && let Some(chunk) = sub
                .chunks
                .iter()
                .find(|c| c.display_range.start == display_pos)
        {
            return chunk.x_start;
        }
        Self::rich_x_in_subline(sub, display_pos)
    }

    pub(super) fn for_each_subline_span_rect(
        sub: &RichSubline,
        origin: Point<Pixels>,
        line_height: Pixels,
        span: &Range<usize>,
        mut f: impl FnMut(Bounds<Pixels>),
    ) {
        if span.end <= sub.display_range.start || span.start >= sub.display_range.end {
            return;
        }
        let mut seg_start = span.start.max(sub.display_range.start);
        let mut seg_end = span.end.min(sub.display_range.end);
        let mut has_formula = false;
        for chunk in &sub.chunks {
            if chunk.formula.is_some()
                && chunk.display_range.start < seg_end
                && seg_start < chunk.display_range.end
            {
                seg_start = seg_start.min(chunk.display_range.start);
                seg_end = seg_end.max(chunk.display_range.end);
                has_formula = true;
            }
        }
        if seg_start >= seg_end {
            return;
        }
        let (local_x0, local_x1) = Self::rich_span_x_range(sub, seg_start, seg_end);
        let x0 = origin.x + local_x0;
        let x1 = origin.x + local_x1;
        let (rect_top, rect_h) = if has_formula {
            (origin.y, sub.height(line_height))
        } else {
            (origin.y + sub.extra_top, line_height)
        };
        f(Bounds::new(
            point(x0, rect_top),
            size((x1 - x0).max(px(0.)), rect_h),
        ));
    }

    fn for_each_display_span(&self, span: &Range<usize>, mut f: impl FnMut(Bounds<Pixels>)) {
        match self.layout() {
            RowLayout::Wrapped(lines) => {
                if lines.is_empty() {
                    return;
                }
                let mut line_display_start = 0;
                let mut y = self.bounds.top();
                for line in lines {
                    let unwrapped = &line.unwrapped_layout;
                    let line_len = line.len();
                    let line_display_end = line_display_start + line_len;
                    let wraps = line.wrap_boundaries();
                    let subline_count = wraps.len() + 1;

                    if span.end > line_display_start && span.start < line_display_end {
                        let local_start = span.start.saturating_sub(line_display_start);
                        let local_end = (span.end - line_display_start).min(line_len);
                        for sub_ix in 0..subline_count {
                            let (sub_start_ix, sub_start_x) = if sub_ix == 0 {
                                (0, px(0.))
                            } else {
                                let b = wraps[sub_ix - 1];
                                let g = &unwrapped.runs[b.run_ix].glyphs[b.glyph_ix];
                                (g.index, g.position.x)
                            };
                            let (sub_end_ix, sub_end_x) = if sub_ix < wraps.len() {
                                let b = wraps[sub_ix];
                                let g = &unwrapped.runs[b.run_ix].glyphs[b.glyph_ix];
                                (g.index, g.position.x)
                            } else {
                                (unwrapped.len, unwrapped.width)
                            };
                            let seg_start = local_start.max(sub_start_ix);
                            let seg_end = local_end.min(sub_end_ix);
                            if seg_start >= seg_end {
                                continue;
                            }
                            let sub_y = y + self.line_height * sub_ix as f32;
                            let x0 = self.bounds.left()
                                + (unwrapped.x_for_index(seg_start) - sub_start_x);
                            let x1 = self.bounds.left()
                                + if seg_end == sub_end_ix {
                                    sub_end_x - sub_start_x
                                } else {
                                    unwrapped.x_for_index(seg_end) - sub_start_x
                                };
                            f(Bounds::new(
                                point(x0, sub_y),
                                size((x1 - x0).max(px(0.)), self.line_height),
                            ));
                        }
                    }

                    y += line.size(self.line_height).height;
                    line_display_start = line_display_end;
                }
            }
            RowLayout::Rich(sublines) => {
                let mut y = self.bounds.top();
                for sub in sublines {
                    Self::for_each_subline_span_rect(
                        sub,
                        point(self.bounds.left(), y),
                        self.line_height,
                        span,
                        &mut f,
                    );
                    y += sub.height(self.line_height);
                }
            }
        }
    }

    /// 计算源偏移区间在当前行中对应的屏幕矩形列表（供悬浮卡片锚定使用）。
    pub fn source_span_bounds(&self, source_span: &Range<usize>) -> Option<Bounds<Pixels>> {
        let display = self.projection().display_range(source_span);
        if display.is_empty() {
            return None;
        }
        let mut union: Option<Bounds<Pixels>> = None;
        self.for_each_display_span(&display, |rect| {
            union = Some(match union {
                Some(acc) => acc.union(&rect),
                None => rect,
            });
        });
        union
    }

    /// 计算单个子行上标脚注胶囊的精确包围盒（对齐 Typora `sup.md-footnote` 紧凑上标胶囊）。
    fn for_each_subline_footnote_rect(
        sub: &RichSubline,
        origin: Point<Pixels>,
        line_height: Pixels,
        span: &Range<usize>,
        mut f: impl FnMut(Bounds<Pixels>),
    ) {
        if span.end <= sub.display_range.start || span.start >= sub.display_range.end {
            return;
        }
        let seg_start = span.start.max(sub.display_range.start);
        let seg_end = span.end.min(sub.display_range.end);
        if seg_start >= seg_end {
            return;
        }
        let (local_x0, local_x1) = Self::rich_span_x_range(sub, seg_start, seg_end);
        let mut min_top: Option<Pixels> = None;
        let mut max_bottom: Option<Pixels> = None;
        for chunk in &sub.chunks {
            if chunk.display_range.end <= seg_start || chunk.display_range.start >= seg_end {
                continue;
            }
            if let Some(shaped) = &chunk.shaped {
                let layout = &shaped.unwrapped_layout;
                let glyph_top = origin.y
                    + sub.extra_top
                    + chunk.y_offset
                    + (line_height - layout.ascent - layout.descent) * 0.5;
                let glyph_bottom = glyph_top + layout.ascent + layout.descent;
                min_top = Some(min_top.map_or(glyph_top, |t| t.min(glyph_top)));
                max_bottom = Some(max_bottom.map_or(glyph_bottom, |b| b.max(glyph_bottom)));
            }
        }
        let (top, h) = match (min_top, max_bottom) {
            (Some(t), Some(b)) => (t, (b - t).max(px(4.))),
            _ => (origin.y + sub.extra_top, line_height),
        };
        f(Bounds::new(
            point(origin.x + local_x0, top),
            size((local_x1 - local_x0).max(px(2.)), h),
        ));
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_subline_pills(
        sub: &RichSubline,
        projection: &Projection,
        origin: Point<Pixels>,
        line_height: Pixels,
        code_selection: Option<(&Range<usize>, Hsla)>,
        theme: &Theme,
        window: &mut Window,
    ) {
        if sub.code_pills.is_empty()
            && projection.key_spans.is_empty()
            && projection.footnote_spans.is_empty()
            && projection.abbr_spans.is_empty()
            && projection.bg_pill_spans().is_empty()
        {
            return;
        }
        let text_scale = (f32::from(projection.font_size) / metrics::BODY_SIZE).max(0.5);
        let bg_pad_x = px(metrics::INLINE_BG_PAD_X * text_scale);
        let bg_v_pad = (line_height * 0.1).clamp(px(2. * text_scale), px(3.5 * text_scale));
        let bg_radius = Corners::all(px(2.5));
        for (span, color) in projection.bg_pill_spans() {
            Self::for_each_subline_span_rect(sub, origin, line_height, span, |rect| {
                window.paint_quad(
                    fill(
                        Bounds::new(
                            point(rect.left() - bg_pad_x, rect.top() + bg_v_pad),
                            size(
                                (rect.size.width + bg_pad_x * 2.).max(px(4.)),
                                (line_height - bg_v_pad * 2.).max(px(4.)),
                            ),
                        ),
                        *color,
                    )
                    .corner_radii(bg_radius),
                );
            });
        }

        if !sub.code_pills.is_empty() {
            Self::paint_subline_code_pills(sub, origin, code_selection, theme, window);
        }

        let radius = Corners::all(px(3.));
        let kbd_pad_x = px(metrics::KBD_PAD_X * text_scale);
        let kbd_v_pad = (line_height * 0.11).clamp(px(2.0 * text_scale), px(3.5 * text_scale));
        let kbd_bottom = px(2.0 * text_scale).clamp(px(1.5), px(3.0));
        for span in &projection.key_spans {
            Self::for_each_subline_span_rect(sub, origin, line_height, span, |rect| {
                let pill = Bounds::new(
                    point(rect.left() - kbd_pad_x, rect.top() + kbd_v_pad),
                    size(
                        (rect.size.width + kbd_pad_x * 2.).max(px(8.)),
                        (line_height - kbd_v_pad * 2.).max(px(4.)),
                    ),
                );
                window.paint_quad(quad(
                    pill,
                    radius,
                    theme.markdown.kbd_bg,
                    Edges {
                        bottom: kbd_bottom,
                        ..Edges::all(px(1.))
                    },
                    theme.markdown.kbd_border,
                    BorderStyle::default(),
                ));
            });
        }

        let fn_pad_x = px(metrics::FOOTNOTE_REF_PAD_X * text_scale);
        let fn_pad_y = px(2.0 * text_scale).clamp(px(1.5), px(3.0));
        let fn_radius = Corners::all(px(4.));
        for span in &projection.footnote_spans {
            Self::for_each_subline_footnote_rect(sub, origin, line_height, span, |rect| {
                let pill = Bounds::new(
                    point(rect.left() - fn_pad_x, rect.top() - fn_pad_y),
                    size(
                        (rect.size.width + fn_pad_x * 2.).max(px(6.)),
                        (rect.size.height + fn_pad_y * 2.).max(px(6.)),
                    ),
                );
                window.paint_quad(fill(pill, theme.markdown.footnote_bg).corner_radii(fn_radius));
            });
        }

        // `<abbr>` 语义标签绘制点状下划线，对齐浏览器与 Typora 默认样式。
        let dot_color: Hsla = fade(theme.text.secondary, 0.72).into();
        for span in &projection.abbr_spans {
            Self::for_each_subline_span_rect(sub, origin, line_height, span, |rect| {
                let y = rect.bottom() - (line_height * 0.14).clamp(px(2.0), px(4.0));
                let mut x = rect.left();
                let right = rect.right();
                while x < right {
                    let seg_w = (right - x).min(px(2.0));
                    window.paint_quad(fill(
                        Bounds::new(point(x, y), size(seg_w, px(1.0))),
                        dot_color,
                    ));
                    x += px(4.0);
                }
            });
        }
    }

    /// 按正文选区几何绘制单个富文本子行的选区背景，剔除已由 `paint_subline_code_pills` 裁剪染色的代码胶囊区间。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_subline_selection(
        sub: &RichSubline,
        projection: &Projection,
        origin: Point<Pixels>,
        line_height: Pixels,
        selection: &Range<usize>,
        sel_color: Hsla,
        window: &mut Window,
    ) {
        let start = selection.start.max(sub.display_range.start);
        let end = selection.end.min(sub.display_range.end);
        if start >= end {
            return;
        }
        let mut cursor = start;
        for code in projection.code_spans() {
            if code.end <= cursor {
                continue;
            }
            if code.start >= end {
                break;
            }
            if cursor < code.start {
                Self::for_each_subline_span_rect(
                    sub,
                    origin,
                    line_height,
                    &(cursor..code.start),
                    |rect| {
                        window.paint_quad(fill(rect, sel_color));
                    },
                );
            }
            cursor = cursor.max(code.end);
        }
        if cursor < end {
            Self::for_each_subline_span_rect(sub, origin, line_height, &(cursor..end), |rect| {
                window.paint_quad(fill(rect, sel_color));
            });
        }
    }

    pub fn paint_code_pills(&self, theme: &Theme, window: &mut Window) {
        let projection = self.projection();
        let RowLayout::Rich(sublines) = self.layout() else {
            return;
        };
        if projection.code_spans().is_empty()
            && projection.key_spans.is_empty()
            && projection.footnote_spans.is_empty()
            && projection.abbr_spans.is_empty()
            && projection.bg_pill_spans().is_empty()
        {
            return;
        }
        let mut top = self.bounds.top();
        for sub in sublines {
            Self::paint_subline_pills(
                sub,
                projection,
                point(self.bounds.left(), top),
                self.line_height,
                None,
                theme,
                window,
            );
            top += sub.height(self.line_height);
        }
    }

    pub(super) fn paint_subline_code_pills(
        sub: &RichSubline,
        origin: Point<Pixels>,
        selection: Option<(&Range<usize>, Hsla)>,
        theme: &Theme,
        window: &mut Window,
    ) {
        let radius = Corners::all(px(3.));
        let border = fade(theme.markdown.inline_code_border, 0.5);
        for (range, rect) in &sub.code_pills {
            let pill = Bounds::new(
                origin + rect.origin + point(px(0.), sub.extra_top),
                rect.size,
            );
            let mut background: Hsla = theme.markdown.inline_code_bg.into();
            if let Some((selection, color)) = selection
                && range.start < selection.end
                && selection.start < range.end
            {
                let start = range.start.max(selection.start);
                let end = range.end.min(selection.end);
                if start == range.start && end == range.end {
                    background = color;
                } else {
                    let (text_left, text_right) = Self::rich_span_x_range(sub, start, end);
                    let left = if start == range.start {
                        pill.left()
                    } else {
                        origin.x + text_left
                    };
                    let right = if end == range.end {
                        pill.right()
                    } else {
                        origin.x + text_right
                    };
                    if left < right {
                        // 局部选区复用整个胶囊的轮廓，内部颜色交界保持平直。
                        window.paint_quad(fill(pill, background).corner_radii(radius));
                        let mask = ContentMask {
                            bounds: Bounds::new(
                                point(left, pill.top()),
                                size(right - left, pill.size.height),
                            ),
                        };
                        window.with_content_mask(Some(mask), |window| {
                            window.paint_quad(fill(pill, color).corner_radii(radius));
                        });
                        background = transparent_black();
                    }
                }
            }
            window.paint_quad(quad(
                pill,
                radius,
                background,
                Edges::all(px(1.)),
                border,
                BorderStyle::default(),
            ));
        }
    }

    pub fn paint_bg_spans(&self, window: &mut Window) {
        if self.bg_spans().is_empty() {
            return;
        }
        let v_pad = (self.line_height * 0.1).clamp(px(2.), px(3.));
        let radius = Corners::all(px(2.));
        for (span, color) in self.bg_spans() {
            self.for_each_display_span(span, |rect| {
                window.paint_quad(
                    fill(
                        Bounds::new(
                            point(rect.left(), rect.top() + v_pad),
                            size(
                                rect.size.width.max(px(1.)),
                                (self.line_height - v_pad * 2.).max(px(4.)),
                            ),
                        ),
                        *color,
                    )
                    .corner_radii(radius),
                );
            });
        }
    }

    fn wrapped_line_at(
        lines: &[WrappedLine],
        bounds_top: Pixels,
        line_height: Pixels,
        display: usize,
    ) -> Option<(usize, usize, Pixels)> {
        let mut start = 0;
        let mut y = bounds_top;
        let last = lines.len().checked_sub(1)?;
        for (index, line) in lines.iter().enumerate() {
            let len = line.len();
            if display < start + len || index == last {
                return Some((index, display.clamp(start, start + len) - start, y));
            }
            y += line.size(line_height).height;
            start += len;
        }
        None
    }

    fn rich_subline_for_caret(
        &self,
        sublines: &[RichSubline],
        source: usize,
        display: usize,
    ) -> Option<usize> {
        // 合并段落里换行前后的显示偏移相同，按源偏移把硬换行前的光标留在空格之后。
        let at_space_break = self
            .projection()
            .space_hard_break_ends
            .binary_search(&source)
            .is_ok();
        sublines
            .iter()
            .position(|sub| {
                display < sub.display_range.end
                    || at_space_break && display == sub.display_range.end
            })
            .or_else(|| sublines.len().checked_sub(1))
    }

    #[inline]
    fn is_text_caret_chunk(chunk: &RichChunk) -> bool {
        chunk.formula.is_none() && chunk.ruby.is_none() && chunk.inline_picture.is_none()
    }

    #[inline]
    fn is_shifted_or_scaled_chunk(chunk: &RichChunk, base_font_size: Pixels) -> bool {
        f32::from(chunk.y_offset).abs() > 0.01
            || (f32::from(chunk.font_size) - f32::from(base_font_size)).abs() > 0.01
    }

    /// 定位光标应遵循的富文本片段（覆盖 `<sup>`/`<sub>`/`<small>`/`<big>`/`<kbd>`/`[^脚注]` 等缩放或位移片段），
    /// 并按源码归属保证标签内侧边界对齐小字、标签外侧与定界符内部保持标准正文光标。
    fn rich_caret_chunk<'a>(
        sub: &'a RichSubline,
        source: usize,
        display_pos: usize,
        projection: &Projection,
    ) -> Option<&'a RichChunk> {
        let mut left: Option<&RichChunk> = None;
        let mut right: Option<&RichChunk> = None;
        for chunk in &sub.chunks {
            if chunk.display_range.start < display_pos && display_pos < chunk.display_range.end {
                return Self::is_text_caret_chunk(chunk).then_some(chunk);
            }
            if chunk.display_range.end == display_pos {
                left = Some(chunk);
            }
            if chunk.display_range.start == display_pos && right.is_none() {
                right = Some(chunk);
            }
        }
        let accepts = |chunk: &&RichChunk| {
            Self::is_text_caret_chunk(chunk)
                && projection
                    .source_span_for_display(&chunk.display_range)
                    .is_some_and(|src| src.start <= source && source <= src.end)
        };
        let left = left.filter(accepts);
        let right = right.filter(accepts);
        match (left, right) {
            (Some(l), Some(r)) => {
                let l_styled = Self::is_shifted_or_scaled_chunk(l, projection.font_size);
                let r_styled = Self::is_shifted_or_scaled_chunk(r, projection.font_size);
                if r_styled && !l_styled {
                    Some(r)
                } else {
                    Some(l)
                }
            }
            (Some(l), None) => Some(l),
            (None, Some(r)) => Some(r),
            (None, None) => None,
        }
    }

    /// 计算用于绘制光标的精确几何（含缩放/上下标片段的垂直偏移与字号）。
    pub fn caret_geometry(&self, source: usize) -> Option<CaretGeometry> {
        let projection = self.projection();
        if projection.display.is_empty() {
            return Some(CaretGeometry {
                x: self.bounds.left(),
                row_top: self.bounds.top(),
                font_size: projection.font_size,
            });
        }
        let display = projection.display_index(source);
        match self.layout() {
            RowLayout::Wrapped(lines) => {
                let (index, within, top) =
                    Self::wrapped_line_at(lines, self.bounds.top(), self.line_height, display)?;
                let caret = lines
                    .get(index)?
                    .position_for_index(within, self.line_height)?;
                Some(CaretGeometry {
                    x: caret.x + self.bounds.left(),
                    row_top: top + caret.y,
                    font_size: projection.font_size,
                })
            }
            RowLayout::Rich(sublines) => {
                let index = self.rich_subline_for_caret(sublines, source, display)?;
                let sub = &sublines[index];
                let x = Self::rich_caret_x(sub, display, projection);
                let y = sublines[..index].iter().fold(self.bounds.top(), |y, line| {
                    y + line.height(self.line_height)
                });
                let (y_offset, font_size) = Self::rich_caret_chunk(sub, source, display, projection)
                    .map_or((px(0.), projection.font_size), |chunk| {
                        (chunk.y_offset, chunk.font_size)
                    });
                Some(CaretGeometry {
                    x: self.bounds.left() + x,
                    row_top: y + sub.extra_top + y_offset,
                    font_size,
                })
            }
        }
    }

    pub fn position(&self, source: usize) -> Option<Point<Pixels>> {
        let projection = self.projection();
        if projection.display.is_empty() {
            return Some(self.bounds.origin);
        }
        let display = projection.display_index(source);
        match self.layout() {
            RowLayout::Wrapped(lines) => {
                let (index, within, top) =
                    Self::wrapped_line_at(lines, self.bounds.top(), self.line_height, display)?;
                let caret = lines
                    .get(index)?
                    .position_for_index(within, self.line_height)?;
                Some(point(caret.x + self.bounds.left(), top + caret.y))
            }
            RowLayout::Rich(sublines) => {
                let index = self.rich_subline_for_caret(sublines, source, display)?;
                let sub = &sublines[index];
                let x = Self::rich_caret_x(sub, display, projection);
                let y = sublines[..index].iter().fold(self.bounds.top(), |y, line| {
                    y + line.height(self.line_height)
                });
                Some(point(self.bounds.left() + x, y + sub.extra_top))
            }
        }
    }

    /// 给定源偏移在当前行排版中的局部 x（相对文本层左边缘），供行内公式浮层左对齐。
    pub fn local_x_for_source(&self, source: usize) -> Option<Pixels> {
        let position = self.position(source)?;
        Some(position.x - self.bounds.left())
    }

    pub fn byte_at(&self, position: Point<Pixels>) -> usize {
        let projection = self.projection();
        let local = position - self.bounds.origin;
        let max_y = (self.bounds.size.height - px(1.)).max(px(0.));
        let local = point(local.x, local.y.clamp(px(0.), max_y));
        match self.layout() {
            RowLayout::Wrapped(lines) => {
                let mut start = 0;
                let mut y = px(0.);
                let last = match lines.len().checked_sub(1) {
                    Some(last) => last,
                    None => return projection.source_end,
                };
                for (index, line) in lines.iter().enumerate() {
                    let height = line.size(self.line_height).height;
                    if local.y < y + height || index == last {
                        let within = line
                            .closest_index_for_position(
                                point(local.x, local.y - y),
                                self.line_height,
                            )
                            .unwrap_or_else(|index| index);
                        return projection.source_index(start + within);
                    }
                    y += height;
                    start += line.len();
                }
                projection.source_end
            }
            RowLayout::Rich(sublines) => {
                if sublines.is_empty() {
                    return projection.source_end;
                }
                let sub = self.rich_subline_at(sublines, local.y).unwrap();
                let Some(last_chunk) = sub.chunks.last() else {
                    return projection.source_end;
                };
                let target_chunk = sub
                    .chunks
                    .iter()
                    .find(|c| local.x <= c.x_end)
                    .unwrap_or(last_chunk);
                let within = target_chunk.shaped.as_ref().map_or_else(
                    || if local.x >= (target_chunk.x_start + target_chunk.x_end) / 2. { target_chunk.display_range.len() } else { 0 },
                    |text| text.unwrapped_layout.closest_index_for_x((local.x - target_chunk.x_start).max(px(0.))),
                );
                let display = target_chunk.display_range.start + within;
                // 点击行尾右侧时停在换行符之前，下一行仍用其自己的源码起点。
                if display == sub.display_range.end
                    && !projection.space_hard_break_ends.is_empty()
                    && let Some((_, source)) = projection
                        .hard_breaks
                        .iter()
                        .zip(&projection.hard_break_sources)
                        .find(|(end, source)| {
                            **end == display
                                && projection
                                    .space_hard_break_ends
                                    .binary_search(&source.start)
                                    .is_ok()
                        })
                {
                    return source.start;
                }
                projection.source_index(display)
            }
        }
    }

    /// 在当前行的软折行视觉子行内按 `preferred_x` 上下步进；若已处于首/末视觉子行则返回 `None`。
    pub fn step_visual_subline(
        &self,
        source: usize,
        preferred_x: Pixels,
        forward: bool,
    ) -> Option<usize> {
        let projection = self.projection();
        if projection.display.is_empty() {
            return None;
        }
        match self.layout() {
            RowLayout::Rich(sublines) => {
                if sublines.len() <= 1 {
                    return None;
                }
                let display = projection.display_index(source);
                let cur_ix = self.rich_subline_for_caret(sublines, source, display)?;
                let target_ix = if forward {
                    (cur_ix + 1 < sublines.len()).then_some(cur_ix + 1)?
                } else {
                    cur_ix.checked_sub(1)?
                };
                let mut top = self.bounds.top();
                for sub in &sublines[..target_ix] {
                    top += sub.height(self.line_height);
                }
                let target_y = top + sublines[target_ix].height(self.line_height) * 0.5;
                Some(self.byte_at(point(preferred_x, target_y)))
            }
            RowLayout::Wrapped(_) => {
                let pos = self.position(source)?;
                let probe_y = pos.y + self.line_height * if forward { 1.5 } else { -0.5 };
                if probe_y < self.bounds.top() || probe_y >= self.bounds.bottom() {
                    return None;
                }
                Some(self.byte_at(point(preferred_x, probe_y)))
            }
        }
    }

    /// 跨源行进入当前行时，结合 `preferred_x` 精准命中首视觉子行（`from_top = true`）或末视觉子行（`from_top = false`）。
    pub fn byte_at_edge_subline(&self, preferred_x: Pixels, from_top: bool) -> usize {
        let projection = self.projection();
        if projection.display.is_empty() {
            return projection.source_start;
        }
        let target_y = match self.layout() {
            RowLayout::Rich(sublines) => {
                if from_top {
                    let h = sublines
                        .first()
                        .map_or(self.line_height, |s| s.height(self.line_height));
                    self.bounds.top() + h * 0.5
                } else {
                    let h = sublines
                        .last()
                        .map_or(self.line_height, |s| s.height(self.line_height));
                    (self.bounds.bottom() - h * 0.5).max(self.bounds.top())
                }
            }
            RowLayout::Wrapped(_) => {
                if from_top {
                    self.bounds.top() + self.line_height * 0.5
                } else {
                    (self.bounds.bottom() - self.line_height * 0.5).max(self.bounds.top())
                }
            }
        };
        self.byte_at(point(preferred_x, target_y))
    }

    fn rich_subline_at<'a>(&self, sublines: &'a [RichSubline], local_y: Pixels) -> Option<&'a RichSubline> {
        let mut y = px(0.);
        sublines.iter().find(|sub| {
            y += sub.height(self.line_height);
            local_y < y
        }).or_else(|| sublines.last())
    }

    pub fn formula_at(&self, point: Point<Pixels>) -> Option<usize> {
        if !self.bounds.contains(&point) { return None; }
        let RowLayout::Rich(sublines) = self.layout() else { return None; };
        let local = point - self.bounds.origin;
        let sub = self.rich_subline_at(sublines, local.y)?;
        sub.chunks.iter().find(|chunk| chunk.formula.is_some() && chunk.x_start <= local.x && local.x <= chunk.x_end)
            .map(|chunk| self.projection().source_index(chunk.display_range.start))
    }

    /// 命中公式内 `\eqref` / `\ref` 交叉引用热区，返回对应的目标标签名。
    pub fn eq_link_at(&self, point: Point<Pixels>) -> Option<String> {
        if !self.bounds.contains(&point) {
            return None;
        }
        let RowLayout::Rich(sublines) = self.layout() else {
            return None;
        };
        let mut sub_y = self.bounds.top();
        for sub in sublines {
            let sub_h = sub.height(self.line_height);
            if point.y >= sub_y && point.y < sub_y + sub_h {
                for chunk in &sub.chunks {
                    let Some(image) = &chunk.formula else {
                        continue;
                    };
                    if image.eq_links.is_empty() {
                        continue;
                    }
                    let origin = gpui::point(
                        self.bounds.left() + chunk.x_start,
                        sub_y + sub.extra_top + chunk.y_offset,
                    );
                    let w = chunk.x_end - chunk.x_start;
                    let h = (image.ascent + image.descent) * chunk.formula_scale;
                    if w <= px(0.) || h <= px(0.) {
                        continue;
                    }
                    let rect = Bounds::new(origin, size(w, h));
                    if !rect.contains(&point) {
                        continue;
                    }
                    let nx = f32::from(point.x - rect.left()) / f32::from(w);
                    let ny = f32::from(point.y - rect.top()) / f32::from(h);
                    if let Some(link) = image.eq_links.iter().find(|link| {
                        nx >= link.x
                            && nx <= link.x + link.w
                            && ny >= link.y
                            && ny <= link.y + link.h
                    }) {
                        return Some(link.label.clone());
                    }
                }
            }
            sub_y += sub_h;
        }
        None
    }

    /// 命中折叠态 Emoji 显示字形的包围盒，返回对应 `:shortcode:` 源区间。
    pub fn emoji_at(&self, point: Point<Pixels>) -> Option<Range<usize>> {
        if !self.bounds.contains(&point) {
            return None;
        }
        self.projection()
            .collapsed_emojis
            .iter()
            .find(|(_, display)| self.display_span_contains(display, point))
            .map(|(source, _)| source.clone())
    }

    /// 点击折叠字形时用它自己的源区间，避免右半边跳过紧随其后的隐藏定界符。
    pub(super) fn replacement_at(&self, point: Point<Pixels>) -> Option<Range<usize>> {
        if !self.bounds.contains(&point) {
            return None;
        }
        self.projection()
            .collapsed_replacements()
            .find(|(_, display)| self.display_span_contains(display, point))
            .map(|(source, _)| source.clone())
    }

    fn display_span_contains(&self, display: &Range<usize>, point: Point<Pixels>) -> bool {
        let mut hit = false;
        self.for_each_display_span(display, |rect| hit |= rect.contains(&point));
        hit
    }

    pub fn paint_selection(&self, selection: Selection, window: &mut Window) {
        self.for_each_selection_rect(selection, |rect| {
            window.paint_quad(fill(rect, self.selection));
        });
    }

    /// 源码模式下为选区内的普通空格绘制居中灰色小圆点（跳过 `\t` 展开空格与行尾 `↓` 硬换行空格）。
    pub fn paint_selected_source_spaces(
        &self,
        selection: Selection,
        skip_source_offset: Option<usize>,
        theme: &Theme,
        window: &mut Window,
    ) {
        let range = selection.range();
        let projection = self.projection();
        if range.is_empty()
            || range.end <= projection.source_start
            || range.start >= projection.source_end
        {
            return;
        }
        let diameter_px = (f32::from(projection.font_size) * 0.16)
            .clamp(2.0, 3.5)
            .round();
        let diameter = px(diameter_px);
        let radius = px(diameter_px * 0.5);
        let corners = Corners::all(radius);
        let color = fade(theme.text.primary, 0.35);
        projection.for_each_selected_source_space(&range, skip_source_offset, |display_ix| {
            self.for_each_display_span(&(display_ix..display_ix + 1), |rect| {
                if rect.size.width <= px(0.) {
                    return;
                }
                let x = (rect.left() + (rect.size.width - diameter) * 0.5).round();
                let y = (rect.top() + (rect.size.height - diameter) * 0.5).round();
                window.paint_quad(
                    fill(Bounds::new(point(x, y), size(diameter, diameter)), color)
                        .corner_radii(corners),
                );
            });
        });
    }

    fn for_each_selection_rect(&self, selection: Selection, mut paint: impl FnMut(Bounds<Pixels>)) {
        let projection = self.projection();
        let range = selection.range();
        if range.is_empty()
            || range.end <= projection.source_start
            || range.start > projection.source_end
        {
            return;
        }
        let display = projection.display_range(&range);
        // 按已排版子行求交，避免用浮点行高累加来判断选区是否到达末行。
        if !display.is_empty() {
            self.for_each_display_span(&display, &mut paint);
        }
        // 选中实际空行的换行符时，保留一个可见的选区标记。
        if projection.source_start == projection.source_end
            && range.contains(&projection.source_end)
        {
            paint(Bounds::new(
                self.bounds.origin,
                size(px(1.), self.line_height),
            ));
        }
        if let RowLayout::Rich(sublines) = self.layout() {
            let mut breaks = projection
                .hard_breaks
                .iter()
                .zip(&projection.hard_break_sources)
                .peekable();
            let mut y = self.bounds.top();
            for sub in sublines {
                if let Some((display, br)) = breaks.peek().copied()
                    && *display == sub.display_range.end
                {
                    breaks.next();
                    if range.start < br.end && br.start < range.end {
                        paint(Bounds::new(
                            point(self.bounds.left() + sub.width(), y + sub.extra_top),
                            size(px(1.), self.line_height),
                        ));
                    }
                }
                y += sub.height(self.line_height);
            }
        }
    }
}

pub(super) fn horizontal_distance(bounds: Bounds<Pixels>, x: Pixels) -> Pixels {
    (bounds.left() - x).max(x - bounds.right()).max(px(0.))
}

pub(crate) fn hit(
    layouts: &BTreeMap<usize, Geometry>,
    point: Point<Pixels>,
    nearest: bool,
) -> Option<usize> {
    if let Some(row) = layouts.values().find(|g| g.bounds.contains(&point)) {
        return Some(row.byte_at(point));
    }
    if let Some(row) = layouts
        .values()
        .filter(|row| row.bounds.top() <= point.y && point.y < row.bounds.bottom())
        // 图片或图标占据的同一行空隙应命中最近的文本边缘，拖过预览时不会跳回行首。
        .min_by_key(|row| horizontal_distance(row.bounds, point.x))
    {
        return Some(row.byte_at(point));
    }
    if !nearest {
        return None;
    }
    let first = layouts.values().next()?;
    let last = layouts.values().next_back()?;
    if point.y >= last.bounds.bottom() {
        return Some(last.projection().source_end);
    }
    if point.y < first.bounds.top() {
        return Some(first.projection().source_start);
    }
    let row = layouts.values().min_by_key(|row| {
        let dy = if point.y < row.bounds.top() {
            row.bounds.top() - point.y
        } else {
            point.y - row.bounds.bottom()
        };
        (dy, horizontal_distance(row.bounds, point.x))
    })?;
    Some(row.byte_at(point))
}

/// 在已排版正文行中查找纵向距离 `point.y` 最近的候选 `(垂直距离, 文档字节偏移)`，
/// 供跨正文/GFM 表格/HTML 块的统一最近命中比距。
pub(crate) fn nearest_prose_hit(
    layouts: &BTreeMap<usize, Geometry>,
    point: Point<Pixels>,
) -> Option<(Pixels, usize)> {
    let first = layouts.values().next()?;
    let last = layouts.values().next_back()?;
    if point.y >= last.bounds.bottom() {
        return Some((point.y - last.bounds.bottom(), last.projection().source_end));
    }
    if point.y < first.bounds.top() {
        return Some((first.bounds.top() - point.y, first.projection().source_start));
    }
    let (dy, row) = layouts
        .values()
        .map(|row| {
            let dy = if point.y < row.bounds.top() {
                row.bounds.top() - point.y
            } else if point.y > row.bounds.bottom() {
                point.y - row.bounds.bottom()
            } else {
                px(0.)
            };
            (dy, row)
        })
        .min_by_key(|(dy, row)| (*dy, horizontal_distance(row.bounds, point.x)))?;
    Some((dy, row.byte_at(point)))
}

/// 根据单元格对齐方式计算单个富文本子行的左缩进（像素）。
pub(crate) fn aligned_subline_indent(
    cell_width: Pixels,
    sub_width: Pixels,
    alignment: pumice_core::Alignment,
) -> Pixels {
    let remaining = (cell_width - sub_width).max(px(0.));
    match alignment {
        pumice_core::Alignment::Center => remaining.half(),
        pumice_core::Alignment::Right => remaining,
        _ => px(0.),
    }
}

/// 计算源码字节偏移在富文本子行列表中的 `(sub_idx, display_offset)`（精确处理 `<br>` 硬换行与空子行）。
pub(crate) fn rich_subline_for_source(
    sublines: &[RichSubline],
    projection: &Projection,
    source_offset: usize,
) -> (usize, usize) {
    let source = source_offset.clamp(projection.source_start, projection.source_end);
    let display_pos = projection.display_index(source);
    if sublines.is_empty() {
        return (0, 0);
    }
    let last_idx = sublines.len() - 1;
    let mut br_cursor = 0usize;
    for (idx, sub) in sublines.iter().enumerate() {
        let is_hard_break_end = projection
            .hard_breaks
            .get(br_cursor)
            .is_some_and(|&br| br == sub.display_range.end);
        if is_hard_break_end {
            let br_src = projection.hard_break_sources.get(br_cursor).cloned();
            br_cursor += 1;
            if let Some(br_src) = br_src {
                if source < br_src.end {
                    return (
                        idx,
                        display_pos.clamp(sub.display_range.start, sub.display_range.end),
                    );
                }
                continue;
            }
        }
        if idx == last_idx || display_pos < sub.display_range.end {
            return (
                idx,
                display_pos.clamp(sub.display_range.start, sub.display_range.end),
            );
        }
    }
    (last_idx, sublines[last_idx].display_range.end)
}

/// 计算富文本单元格中指定源码字节偏移的光标位置与所在子行高度。
pub(crate) fn rich_cell_caret_bounds(
    sublines: &[RichSubline],
    projection: &Projection,
    bounds: Bounds<Pixels>,
    alignment: pumice_core::Alignment,
    source_offset: usize,
    scale_factor: f32,
) -> Bounds<Pixels> {
    let line_height = projection.line_height;
    let font_size = projection.font_size;
    if sublines.is_empty() {
        let x = bounds.left() + aligned_subline_indent(bounds.size.width, px(0.), alignment);
        return crate::ui::caret::caret_bounds(x, bounds.top(), font_size, line_height, scale_factor);
    }
    let (sub_idx, display_pos) = rich_subline_for_source(sublines, projection, source_offset);
    let mut y = bounds.top();
    for sub in &sublines[..sub_idx] {
        y += sub.height(line_height);
    }
    let sub = &sublines[sub_idx];
    let indent = aligned_subline_indent(bounds.size.width, sub.width(), alignment);
    let local_x = Geometry::rich_caret_x(sub, display_pos, projection);
    let (y_offset, caret_font_size) =
        Geometry::rich_caret_chunk(sub, source_offset, display_pos, projection)
            .map_or((px(0.), font_size), |chunk| (chunk.y_offset, chunk.font_size));
    crate::ui::caret::caret_bounds(
        bounds.left() + indent + local_x,
        y + sub.extra_top + y_offset,
        caret_font_size,
        line_height,
        scale_factor,
    )
}

/// 根据屏幕坐标命中富文本单元格内的源码字节偏移（对齐 `<br>` 行尾/行首语义）。
pub(crate) fn rich_cell_hit_offset(
    sublines: &[RichSubline],
    projection: &Projection,
    bounds: Bounds<Pixels>,
    alignment: pumice_core::Alignment,
    pos: Point<Pixels>,
) -> usize {
    if sublines.is_empty() {
        return projection.source_start;
    }
    let line_height = projection.line_height;
    let local_y = (pos.y - bounds.top()).max(px(0.));
    let mut y = px(0.);
    let mut sub_idx = sublines.len() - 1;
    for (idx, sub) in sublines.iter().enumerate() {
        y += sub.height(line_height);
        if local_y < y {
            sub_idx = idx;
            break;
        }
    }
    let sub = &sublines[sub_idx];
    // 识别该子行末尾是否由 `<br>` 硬换行截断，若点击行尾则返回 `<br>` 的源码起始偏移。
    let mut br_cursor = 0usize;
    let mut sub_end_br_src = None;
    let mut sub_start_br_src = None;
    for (idx, s) in sublines.iter().enumerate() {
        if let Some(&br) = projection.hard_breaks.get(br_cursor)
            && br == s.display_range.end
        {
            if idx == sub_idx {
                sub_end_br_src = projection.hard_break_sources.get(br_cursor).cloned();
            }
            if idx + 1 == sub_idx {
                sub_start_br_src = projection.hard_break_sources.get(br_cursor).cloned();
            }
            br_cursor += 1;
        }
    }
    let Some(last_chunk) = sub.chunks.last() else {
        return sub_end_br_src
            .map(|r| r.start)
            .or_else(|| sub_start_br_src.map(|r| r.end))
            .unwrap_or_else(|| projection.source_index(sub.display_range.start));
    };
    let indent = aligned_subline_indent(bounds.size.width, sub.width(), alignment);
    let local_x = pos.x - (bounds.left() + indent);
    let target_chunk = sub
        .chunks
        .iter()
        .find(|c| local_x <= c.x_end)
        .unwrap_or(last_chunk);
    let within = target_chunk.shaped.as_ref().map_or_else(
        || {
            if local_x >= (target_chunk.x_start + target_chunk.x_end) / 2. {
                target_chunk.display_range.len()
            } else {
                0
            }
        },
        |text| {
            text.unwrapped_layout
                .closest_index_for_x((local_x - target_chunk.x_start).max(px(0.)))
        },
    );
    let display_pos = target_chunk.display_range.start + within;
    if display_pos == sub.display_range.end
        && let Some(br_src) = sub_end_br_src
    {
        return br_src.start;
    }
    if display_pos == sub.display_range.start
        && let Some(br_src) = sub_start_br_src
    {
        return br_src.end;
    }
    projection.source_index(display_pos)
}

/// 在富文本单元格内上下移动一个视觉子行；若已在首/末视觉子行则返回 `None` 供跨行跳转。
pub(crate) fn rich_cell_vertical_step(
    sublines: &[RichSubline],
    projection: &Projection,
    bounds: Bounds<Pixels>,
    alignment: pumice_core::Alignment,
    source_offset: usize,
    preferred_x: Option<f32>,
    dir: isize,
) -> Option<usize> {
    if sublines.is_empty() {
        return None;
    }
    let (cur_idx, display_pos) = rich_subline_for_source(sublines, projection, source_offset);
    let next_idx = if dir < 0 {
        cur_idx.checked_sub(1)?
    } else {
        (cur_idx + 1 < sublines.len()).then_some(cur_idx + 1)?
    };
    let line_height = projection.line_height;
    let cur_sub = &sublines[cur_idx];
    let target_x = preferred_x.map(px).unwrap_or_else(|| {
        let indent = aligned_subline_indent(bounds.size.width, cur_sub.width(), alignment);
        bounds.left() + indent + Geometry::rich_caret_x(cur_sub, display_pos, projection)
    });
    let mut target_y = bounds.top();
    for sub in &sublines[..next_idx] {
        target_y += sub.height(line_height);
    }
    target_y += sublines[next_idx].height(line_height) * 0.5;
    Some(rich_cell_hit_offset(
        sublines,
        projection,
        bounds,
        alignment,
        point(target_x, target_y),
    ))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{Bounds, SharedString, point, px, size};
    use pumice_core::{Document, Markdown, MarkdownOptions, Selection};

    use super::Geometry;
    use crate::features::editor::{
        layout::RenderMode,
        projection::{Projection, ProjectionOptions, RichChunk, RichSubline, RowLayout},
        reveal::{VisualStep, step_visual_selection},
        state::{ShapeEntry, ShapeKey},
    };
    use crate::ui::theme::{self, EditorScale};

    #[test]
    fn selection_uses_actual_visual_rows_and_excludes_the_end_boundary() {
        let theme = theme::light();
        let projection = Projection::new(
            "abcdefghij",
            0,
            None,
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        let line_height = px(25.6);
        let sublines = (0..10)
            .map(|index| RichSubline {
                display_range: index..index + 1,
                extra_top: if index == 6 { px(3.1) } else { px(0.) },
                extra_bottom: if index == 7 { px(6.7) } else { px(0.) },
                code_pills: Vec::new(),
                trailing_pad: px(0.),
                chunks: vec![RichChunk {
                    display_range: index..index + 1,
                    x_start: px(0.),
                    x_end: px(8.),
                    y_offset: px(0.),
                    font_size: px(16.),
                    shaped: None,
                    formula: None,
                    formula_scale: 1.,
                    ruby: None,
                    inline_picture: None,
                    source_pic_icon: None,
                }],
            })
            .collect();
        let geom = Geometry {
            bounds: Bounds::new(point(px(0.), px(40.)), size(px(80.), px(270.))),
            shape: Rc::new(ShapeEntry {
                key: ShapeKey::default(),
                layout: RowLayout::Rich(sublines),
                projection,
                bg_spans: Vec::new(),
            }),
            line_height,
            selection: theme.states.sel.into(),
        };
        for selection in [
            Selection { anchor: 6, head: 9 },
            Selection { anchor: 9, head: 6 },
        ] {
            let mut rects = Vec::new();
            geom.for_each_selection_rect(selection, |rect| rects.push(rect));
            assert_eq!(rects.len(), 3);
            for (index, rect) in (6..9).zip(rects) {
                assert_eq!(rect.top(), geom.position(index).unwrap().y);
                assert_eq!(rect.size.height, line_height);
                assert_eq!(
                    geom.byte_at(point(rect.left(), rect.top() + line_height / 2.)),
                    index
                );
            }
        }
    }

    #[test]
    fn merged_hard_break_spaces_keep_distinct_caret_and_selection_positions() {
        let text = "**甲**   \r\n乙";
        let doc = Document::new(text);
        let md = Markdown::parse(text);
        let theme = theme::light();
        let projection = Projection::new_with_options(
            text,
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                merge_soft_breaks: true,
                ..Default::default()
            },
        );
        let space_start = "**甲**".len();
        let line_end = doc.line_end(0);
        let display_break = projection.display_index(line_end);
        let line_height = px(20.);
        let glyph_width = px(8.);
        let sublines = [0..display_break, display_break..projection.display.len()]
            .into_iter()
            .map(|range| RichSubline {
                display_range: range.clone(),
                extra_top: px(0.),
                extra_bottom: px(0.),
                code_pills: Vec::new(),
                trailing_pad: px(0.),
                chunks: projection.display[range.clone()]
                    .char_indices()
                    .enumerate()
                    .map(|(index, (offset, ch))| RichChunk {
                        display_range: range.start + offset..range.start + offset + ch.len_utf8(),
                        x_start: glyph_width * index as f32,
                        x_end: glyph_width * (index + 1) as f32,
                        y_offset: px(0.),
                        font_size: px(16.),
                        shaped: None,
                        formula: None,
                        formula_scale: 1.,
                        ruby: None,
                        inline_picture: None,
                    source_pic_icon: None,
                    })
                    .collect(),
            })
            .collect();
        let geometry = Geometry {
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(80.), line_height * 2.)),
            shape: Rc::new(ShapeEntry {
                key: ShapeKey::default(),
                layout: RowLayout::Rich(sublines),
                projection,
                bg_spans: Vec::new(),
            }),
            line_height,
            selection: theme.states.sel.into(),
        };
        for offset in space_start..=line_end {
            let x = glyph_width * (offset - space_start + 1) as f32;
            assert_eq!(geometry.position(offset), Some(point(x, px(0.))));
            assert_eq!(geometry.byte_at(point(x, px(10.))), offset);
            if offset == line_end {
                break;
            }
            assert_eq!(
                step_visual_selection(&doc, &md, space_start, offset, true, 0, line_end),
                Some(VisualStep::Offset(offset + 1)),
            );
            assert_eq!(
                step_visual_selection(&doc, &md, line_end, offset + 1, false, 0, line_end),
                Some(VisualStep::Offset(offset)),
            );
            let mut rects = Vec::new();
            geometry.for_each_selection_rect(
                Selection { anchor: offset + 1, head: offset },
                |rect| rects.push(rect),
            );
            assert_eq!(rects, [Bounds::new(point(x, px(0.)), size(glyph_width, line_height))]);
        }
        assert_eq!(geometry.byte_at(point(px(50.), px(10.))), line_end);
        assert_eq!(geometry.position(doc.line_start(1)), Some(point(px(0.), line_height)));
        assert_eq!(geometry.byte_at(point(px(0.), px(30.))), doc.line_start(1));
    }

    #[test]
    fn selection_paints_a_selected_empty_source_line() {
        let theme = theme::light();
        let projection = Projection::new(
            "",
            2,
            None,
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        let line_height = projection.line_height;
        let geom = Geometry {
            bounds: Bounds::new(point(px(0.), px(45.)), size(px(90.), line_height)),
            shape: Rc::new(ShapeEntry {
                key: ShapeKey::default(),
                layout: RowLayout::Wrapped(Vec::new()),
                projection,
                bg_spans: Vec::new(),
            }),
            line_height,
            selection: theme.states.sel.into(),
        };
        let mut rects = Vec::new();
        geom.for_each_selection_rect(Selection { anchor: 1, head: 2 }, |rect| rects.push(rect));
        assert!(rects.is_empty());
        geom.for_each_selection_rect(Selection { anchor: 1, head: 3 }, |rect| rects.push(rect));
        assert_eq!(
            rects,
            [Bounds::new(geom.bounds.origin, size(px(1.), line_height))]
        );
    }

    #[test]
    fn linked_reference_picture_keeps_text_and_url_selectable_across_preview() {
        let theme = theme::light();
        let line = "[![可点击的图片链接][img-badge]](https://typora.io)";
        let text = format!("{line}\n\n[img-badge]: badge.png");
        let md = Markdown::parse(&text);
        let picture = &md.pictures[0].range;
        let revealed = [md.links[0].range.clone(), picture.clone()];
        let spans = [0..picture.start, picture.clone(), picture.end..line.len()];
        let glyph_width = px(8.);
        let mut x = px(0.);
        let mut layouts = std::collections::BTreeMap::new();

        // 模拟开括号、图片源码和 URL 的三个文本分片，中间留出图标和预览的位置。
        for (span, gap) in spans.into_iter().zip([px(24.), px(120.), px(0.)]) {
            let projection = Projection::new(
                &text[span.clone()],
                span.start,
                Some(&md),
                &revealed,
                None,
                RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                EditorScale::default(),
                &[],
                None,
            );
            let line_height = projection.line_height;
            let chunks: Vec<_> = projection.display.char_indices().enumerate()
                .map(|(index, (offset, ch))| RichChunk {
                    display_range: offset..offset + ch.len_utf8(),
                    x_start: glyph_width * index as f32,
                    x_end: glyph_width * (index + 1) as f32,
                    y_offset: px(0.),
                    font_size: px(16.),
                    shaped: None,
                    formula: None,
                    formula_scale: 1.0,
                    ruby: None,
                    inline_picture: None,
                    source_pic_icon: None,
                })
                .collect();
            let width = glyph_width * chunks.len() as f32;
            let geometry = Geometry {
                bounds: Bounds::new(point(x, px(0.)), size(width, line_height)),
                shape: Rc::new(ShapeEntry {
                    key: ShapeKey::default(),
                    layout: RowLayout::Rich(vec![RichSubline {
                        display_range: 0..projection.display.len(),
                        extra_top: px(0.),
                        extra_bottom: px(0.),
                        code_pills: Vec::new(),
                        trailing_pad: px(0.),
                        chunks,
                    }]),
                    projection,
                    bg_spans: Vec::new(),
                }),
                line_height,
                selection: theme.states.sel.into(),
            };
            layouts.insert(span.start, geometry);
            x += width + gap;
        }

        for (fragment, source) in [
            (picture.start, "可点击的图片链接"),
            (picture.start, "img-badge"),
            (picture.end, "https://typora.io"),
        ] {
            let start = line.find(source).unwrap();
            let click = |at| {
                let x = layouts[&fragment].position(at).unwrap().x;
                super::hit(&layouts, point(x, px(6.)), false).unwrap()
            };
            assert_eq!(&line[click(start)..click(start + source.len())], source);
        }
        let preview_left = layouts[&picture.start].bounds.right();
        let preview_right = layouts[&picture.end].bounds.left();
        for x in [preview_left + px(12.), preview_right - px(12.)] {
            assert_eq!(super::hit(&layouts, point(x, px(6.)), true), Some(picture.end));
        }
        assert_eq!(super::hit(&layouts, point(x + px(16.), px(6.)), true), Some(line.len()));
    }

    #[test]
    fn clicking_entity_glyph_uses_its_source_boundaries() {
        let theme = theme::light();
        let text = "**&copy;**";
        let md = Markdown::parse(text);
        let make_geometry = |revealed: &[std::ops::Range<usize>]| {
            let projection = Projection::new(
                text,
                0,
                Some(&md),
                revealed,
                None,
                RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                EditorScale::default(),
                &[],
                None,
            );
            let line_height = projection.line_height;
            let mut x = px(0.);
            let chunks = projection
                .display
                .char_indices()
                .map(|(offset, ch)| {
                    let x_start = x;
                    x += px(16.);
                    RichChunk {
                        display_range: offset..offset + ch.len_utf8(),
                        x_start,
                        x_end: x,
                        y_offset: px(0.),
                        font_size: px(16.),
                        shaped: None,
                        formula: None,
                        formula_scale: 1.0,
                        ruby: None,
                        inline_picture: None,
                    source_pic_icon: None,
                    }
                })
                .collect();
            Geometry {
                bounds: Bounds::new(point(px(0.), px(0.)), size(x, line_height)),
                shape: Rc::new(ShapeEntry {
                    key: ShapeKey::default(),
                    layout: RowLayout::Rich(vec![RichSubline {
                        display_range: 0..projection.display.len(),
                        extra_top: px(0.),
                        extra_bottom: px(0.),
                        code_pills: Vec::new(),
                        trailing_pad: px(0.),
                        chunks,
                    }]),
                    projection,
                    bg_spans: Vec::new(),
                }),
                line_height,
                selection: theme.states.sel.into(),
            }
        };

        let collapsed = make_geometry(&[]);
        assert_eq!(collapsed.projection().display.as_ref(), "©");
        // 字形右半边的一般命中会跳过隐藏的 **，单击时应取实体自己的右边界。
        let right = point(px(12.), px(6.));
        let hit_byte = collapsed.byte_at(right);
        assert_eq!(hit_byte, text.len());
        let range = collapsed.replacement_at(right).unwrap();
        assert_eq!(range, 2..8);
        assert_eq!(hit_byte.clamp(range.start, range.end), 8);

        // 展开后点解码预览的任意一侧，光标均落到可编辑的 `&` 前。
        let expanded = make_geometry(std::slice::from_ref(&range));
        assert_eq!(expanded.projection().display.as_ref(), "©&copy;");
        assert_eq!(expanded.position(range.start).unwrap().x, px(16.));
        for click in [point(px(4.), px(6.)), right] {
            assert_eq!(expanded.byte_at(click), range.start);
            assert!(expanded.replacement_at(click).is_none());
        }
    }

    #[test]
    fn rich_span_bounds_respect_extra_top_and_pill_x_margins() {
        let theme = theme::light();
        let text = "`code` 后";
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let proj = Projection::new(
            text,
            0,
            Some(&md),
            &md.inline_owners_at(text.find('c').unwrap()),
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        // 模拟：chunk 0 (`) [0..1] 位于 0..6，chunk 1 (code) [1..5] 预留外边距后位于 12.5..44.5。
        let sub = RichSubline {
            display_range: 0..proj.display.len(),
            extra_top: px(8.),
            extra_bottom: px(2.),
            code_pills: Vec::new(),
            trailing_pad: px(0.),
            chunks: vec![
                RichChunk {
                    display_range: 0..1,
                    x_start: px(0.),
                    x_end: px(6.),
                    y_offset: px(0.),
                    font_size: px(16.),
                    shaped: None,
                    formula: None,
                    formula_scale: 1.0,
                    ruby: None,
                    inline_picture: None,
                    source_pic_icon: None,
                },
                RichChunk {
                    display_range: 1..5,
                    x_start: px(12.5),
                    x_end: px(44.5),
                    y_offset: px(0.),
                    font_size: px(16.),
                    shaped: None,
                    formula: None,
                    formula_scale: 1.0,
                    ruby: None,
                    inline_picture: None,
                    source_pic_icon: None,
                },
                RichChunk {
                    display_range: 5..proj.display.len(),
                    x_start: px(51.),
                    x_end: px(70.),
                    y_offset: px(0.),
                    font_size: px(16.),
                    shaped: None,
                    formula: None,
                    formula_scale: 1.0,
                    ruby: None,
                    inline_picture: None,
                    source_pic_icon: None,
                },
            ],
        };
        let line_height = proj.line_height;
        let shape = Rc::new(ShapeEntry {
            key: ShapeKey::default(),
            layout: RowLayout::Rich(vec![sub]),
            projection: proj,
            bg_spans: Vec::new(),
        });
        let geom = Geometry {
            bounds: Bounds::new(point(px(10.), px(20.)), size(px(200.), line_height + px(10.))),
            shape,
            line_height,
            selection: theme.states.sel.into(),
        };

        let mut rects = Vec::new();
        geom.for_each_display_span(&(1..5), |rect| rects.push(rect));
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].left(), px(22.5));
        assert_eq!(rects[0].right(), px(54.5));
        assert_eq!(rects[0].top(), px(28.));
        assert_eq!(rects[0].size.height, line_height);

        // 光标落在展开态 `code` 开头（display=1）时应落入胶囊内部起点 x=12.5，而非反引号末尾 x=6。
        let caret = geom.position(1).unwrap();
        assert_eq!(caret.x, px(22.5));
        assert_eq!(caret.y, px(28.));
        let _ = SharedString::from("");
    }

    #[test]
    fn rich_subline_for_source_maps_collapsed_br_edges_precisely() {
        let doc = "| h |\n| - |\n| A<br>B<br><br>C |";
        let md = Markdown::parse(doc);
        let start = doc.find("A<br>").unwrap();
        let end = start + "A<br>B<br><br>C".len();
        let theme = crate::ui::theme::light();
        let proj = Projection::new(
            &doc[start..end],
            start,
            Some(&md),
            &[],
            None,
            crate::features::editor::layout::RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            crate::ui::theme::EditorScale::default(),
            &[],
            None,
        );
        let make_sub = |range: std::ops::Range<usize>| RichSubline {
            display_range: range,
            extra_top: px(0.),
            extra_bottom: px(0.),
            code_pills: Vec::new(),
            trailing_pad: px(0.),
            chunks: Vec::new(),
        };
        let sublines = vec![
            make_sub(0..1),
            make_sub(1..2),
            make_sub(2..2),
            make_sub(2..3),
        ];
        // A 末尾（<br> 前）落在第 0 行；B 开头落在第 1 行；连续 <br><br> 之间落在空第 2 行；C 开头落在第 3 行。
        assert_eq!(super::rich_subline_for_source(&sublines, &proj, start + 1), (0, 1));
        assert_eq!(super::rich_subline_for_source(&sublines, &proj, start + 5), (1, 1));
        assert_eq!(super::rich_subline_for_source(&sublines, &proj, start + 10), (2, 2));
        assert_eq!(super::rich_subline_for_source(&sublines, &proj, start + 14), (3, 2));
    }

    #[test]
    fn nearest_prose_hit_reports_exact_vertical_distance() {
        let theme = crate::ui::theme::light();
        let make_geom = |start: usize, text: &str, top: f32| {
            let proj = Projection::new(
                text,
                start,
                None,
                &[],
                None,
                crate::features::editor::layout::RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                EditorScale::default(),
                &[],
                None,
            );
            let lh = proj.line_height;
            let shape = Rc::new(ShapeEntry {
                key: ShapeKey::default(),
                layout: RowLayout::Rich(Vec::new()),
                projection: proj,
                bg_spans: Vec::new(),
            });
            Geometry {
                bounds: Bounds::new(point(px(0.), px(top)), size(px(300.), lh)),
                shape,
                line_height: lh,
                selection: theme.states.sel.into(),
            }
        };
        let mut layouts = std::collections::BTreeMap::new();
        layouts.insert(0, make_geom(0, "Above", 10.));
        layouts.insert(100, make_geom(100, "Below", 200.));

        // 在两段正文之间（模拟中间隔着表格）：y=60 离上方正文更近，返回精确垂直距离
        let (dy_up, _) = super::nearest_prose_hit(&layouts, point(px(50.), px(60.))).unwrap();
        assert!(dy_up > px(0.) && dy_up < px(60.));
        // y=195 离下方正文仅 5px
        let (dy_down, _) = super::nearest_prose_hit(&layouts, point(px(50.), px(195.))).unwrap();
        assert_eq!(dy_down, px(5.));
    }

    #[test]
    fn selected_source_spaces_include_only_real_spaces_and_skip_tabs_and_arrow() {
        let theme = crate::ui::theme::light();
        // 包含普通空格、4 列 Tab（col 0）、1 列 Tab（col 3："abc\t"）、中文与行尾两空格硬换行。
        let raw = "\tabc\t甲 乙  ";
        let start = 100;
        let proj = Projection::new(
            raw,
            start,
            None,
            &[],
            None,
            RenderMode::Source,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        // 第一个 `\t` 展开为 4 空格，"abc" 占 3 列，第二个 `\t` 展开为 1 空格（最易误判为普通空格）。
        assert!(proj.display.starts_with("    abc 甲 乙  "));

        let collect = |sel: std::ops::Range<usize>, skip: Option<usize>| {
            let mut out = Vec::new();
            proj.for_each_selected_source_space(&sel, skip, |d| out.push(d));
            out
        };

        let arrow_offset = start + raw.len() - 1;
        let all_dots = collect(start..start + raw.len(), Some(arrow_offset));
        // 显示索引："    "(0..4) + "abc"(4..7) + " "(7..8, tab!) + "甲"(8..11) + " "(11) + "乙"(12..15) + " "(15) + " "(16, skipped arrow)
        assert_eq!(all_dots, vec![11, 15]);

        // 部分选区仅覆盖 "甲 乙" 时，仅命中中间那个空格。
        let jia = start + raw.find("甲").unwrap();
        let yi_end = start + raw.find("乙").unwrap() + "乙".len();
        assert_eq!(collect(jia..yi_end, Some(arrow_offset)), vec![11]);

        // 仅选中 Tab 区域时不应产生任何圆点。
        assert!(collect(start..jia, Some(arrow_offset)).is_empty());
    }

    #[test]
    fn caret_geometry_aligns_with_shifted_and_scaled_inline_semantic_chunks() {
        let theme = theme::light();
        let line = "x<sup>23</sup>y<sub>4</sub>z";
        let md = Markdown::parse_with(line, pumice_core::MarkdownOptions::all());

        let build_geometry = |revealed: &[std::ops::Range<usize>]| -> Geometry {
            let proj = Projection::new(
                line,
                0,
                Some(&md),
                revealed,
                None,
                RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                EditorScale::default(),
                &[],
                None,
            );
            let mut chunks = Vec::new();
            let mut d_pos = 0usize;
            let mut x = px(0.);
            for (run, rs) in proj.runs.iter().zip(&proj.run_scales) {
                let d_end = d_pos + run.len;
                if run.len == 0 {
                    continue;
                }
                let w = px(run.len as f32 * 8.);
                let font_size = proj.font_size * rs.scale;
                let y_offset = proj.font_size * rs.y_shift;
                chunks.push(RichChunk {
                    display_range: d_pos..d_end,
                    x_start: x,
                    x_end: x + w,
                    y_offset,
                    font_size,
                    shaped: None,
                    formula: None,
                    formula_scale: 1.0,
                    ruby: None,
                    inline_picture: None,
                    source_pic_icon: None,
                });
                x += w;
                d_pos = d_end;
            }
            let line_height = proj.line_height;
            let subline = RichSubline {
                display_range: 0..proj.display.len(),
                chunks,
                extra_top: px(0.),
                extra_bottom: px(0.),
                code_pills: Vec::new(),
                trailing_pad: px(0.),
            };
            let shape = Rc::new(ShapeEntry {
                key: Default::default(),
                layout: RowLayout::Rich(vec![subline]),
                projection: proj,
                bg_spans: Vec::new(),
            });
            Geometry {
                bounds: Bounds::new(point(px(10.), px(20.)), size(px(400.), line_height)),
                shape,
                line_height,
                selection: gpui::hsla(0., 0., 0., 0.),
            }
        };

        let sup_open = line.find("<sup>").unwrap();
        let sup_body = line.find("23").unwrap();
        let sup_close = line.find("</sup>").unwrap();
        let sub_body = line.find('4').unwrap();

        // 1. 展开态进入 `<sup>23</sup>`：内侧左右边界与正文内部均对齐上标位移与缩放字号，标签外部与标签名内部保持正文光标。
        let expanded = build_geometry(&md.inline_owners_at(sup_body));
        let base_fs = expanded.projection().font_size;
        let expected_sup_fs = base_fs * crate::ui::theme::metrics::SUP_SUB_SCALE;
        let expected_sup_y = px(20.) + base_fs * -0.35;

        for pos in [sup_body, sup_body + 1, sup_close] {
            let caret = expanded.caret_geometry(pos).unwrap();
            assert_eq!(caret.font_size, expected_sup_fs, "offset={pos}");
            assert_eq!(caret.row_top, expected_sup_y, "offset={pos}");
        }
        for normal_pos in [0, sup_open, sup_open + 2, sup_close + "</sup>".len()] {
            let caret = expanded.caret_geometry(normal_pos).unwrap();
            assert_eq!(caret.font_size, base_fs, "offset={normal_pos}");
            assert_eq!(caret.row_top, px(20.), "offset={normal_pos}");
        }

        // 2. 展开态进入 `<sub>4</sub>`：光标向下位移并缩放到 75%。
        let sub_expanded = build_geometry(&md.inline_owners_at(sub_body));
        let sub_caret = sub_expanded.caret_geometry(sub_body).unwrap();
        assert_eq!(sub_caret.font_size, base_fs * crate::ui::theme::metrics::SUP_SUB_SCALE);
        assert_eq!(sub_caret.row_top, px(20.) + base_fs * 0.22);

        // 3. 折叠态位于 `x|<sup>23</sup>` 与 `<sup>23</sup>|y` 外边界时，光标保持标准正文尺寸与位置。
        let collapsed = build_geometry(&[]);
        for outer in [sup_open, sup_close + "</sup>".len()] {
            let caret = collapsed.caret_geometry(outer).unwrap();
            assert_eq!(caret.font_size, base_fs, "outer={outer}");
            assert_eq!(caret.row_top, px(20.), "outer={outer}");
        }

        // 4. GFM 表格单元格光标（`rich_cell_caret_bounds`）同样遵循上标位移与缩放高度。
        let RowLayout::Rich(sublines) = expanded.layout() else {
            unreachable!();
        };
        let cell_normal = super::rich_cell_caret_bounds(
            sublines,
            expanded.projection(),
            expanded.bounds,
            pumice_core::Alignment::Left,
            0,
            1.0,
        );
        let cell_sup = super::rich_cell_caret_bounds(
            sublines,
            expanded.projection(),
            expanded.bounds,
            pumice_core::Alignment::Left,
            sup_body,
            1.0,
        );
        assert!(cell_sup.size.height < cell_normal.size.height);
        assert!(cell_sup.top() < cell_normal.top());
    }
}
