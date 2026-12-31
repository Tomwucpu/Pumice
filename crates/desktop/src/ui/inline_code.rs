//! 按文本的实际排版基线计算行内代码背景，供编辑区、表格和脚注预览共用。

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::*;

use super::theme::metrics;

pub(crate) fn padding_x(font_size: Pixels) -> Pixels {
    let scale = (f32::from(font_size) / metrics::BODY_SIZE).max(0.5);
    px(metrics::INLINE_CODE_PAD_X * scale)
}

pub(crate) fn padding_y(text_scale: f32) -> Pixels {
    px(2. * text_scale)
}

#[derive(Clone, Copy)]
pub(crate) struct VerticalBounds {
    pub top: Pixels,
    pub bottom: Pixels,
}

impl VerticalBounds {
    pub fn for_code(
        layout: &LineLayout,
        range: &Range<usize>,
        text_system: &TextSystem,
        origin_y: Pixels,
        line_height: Pixels,
        padding: Pixels,
    ) -> Self {
        let baseline =
            origin_y + (line_height - layout.ascent - layout.descent).half() + layout.ascent;
        // 使用排版选出的字体，而非样式声明的字体，中文等回退字形也参与计算。
        let mut font_metrics = None;
        for run in &layout.runs {
            if run.glyphs.iter().any(|glyph| range.contains(&glyph.index)) {
                let ascent = text_system.ascent(run.font_id, layout.font_size);
                let descent = text_system.descent(run.font_id, layout.font_size);
                let descent = descent.max(-descent);
                font_metrics = Some(match font_metrics {
                    Some((a, d)) => (ascent.max(a), descent.max(d)),
                    None => (ascent, descent),
                });
            }
        }
        let (ascent, descent) = font_metrics.unwrap_or((layout.ascent, layout.descent));
        Self {
            top: baseline - ascent - padding,
            bottom: baseline + descent + padding,
        }
    }

    pub fn overflow(self, line_height: Pixels, padding: Pixels) -> (Pixels, Pixels) {
        // 胶囊与行边缘留出间隔，也为行底的标题分隔线留出空间。
        let gap = padding.max(px(2.));
        (
            (gap - self.top).max(px(0.)),
            (self.bottom + gap - line_height).max(px(0.)),
        )
    }
}

#[derive(Clone)]
pub(crate) struct CodeTextStyle {
    pub font_size: Pixels,
    pub line_height: Pixels,
    pub padding: Pixels,
    pub align: TextAlign,
    pub background: Hsla,
    pub selected_background: Hsla,
}

pub(crate) struct CodeText {
    pub text: SharedString,
    pub runs: Vec<TextRun>,
    pub code_spans: Vec<Range<usize>>,
    pub selection: Option<Range<usize>>,
    pub style: CodeTextStyle,
    pub layout_sink: Option<Rc<RefCell<Option<CodeTextLayout>>>>,
}

pub(crate) struct CodeLine {
    text: WrappedLine,
    start: usize,
    height: Pixels,
    backgrounds: Vec<(Range<usize>, VerticalBounds)>,
}

pub(crate) struct CodeTextLayout {
    lines: Rc<Vec<CodeLine>>,
    bounds: Bounds<Pixels>,
}

impl CodeTextLayout {
    pub(crate) fn index_for_position(&self, position: Point<Pixels>) -> usize {
        let mut origin = self.bounds.origin;
        if position.y < origin.y {
            return 0;
        }
        for line in self.lines.iter() {
            let bottom = origin.y + line.text.size(line.height).height;
            if position.y < bottom {
                // 脚注预览左对齐，命中测试与绘制共用折行和调整后的行高。
                let local = line.text.index_for_position(position - origin, line.height);
                return line.start + local.unwrap_or_else(|index| index);
            }
            origin.y = bottom;
        }
        self.lines
            .last()
            .map_or(0, |line| line.start + line.text.len())
    }
}

impl IntoElement for CodeText {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for CodeText {
    type RequestLayoutState = Rc<RefCell<Rc<Vec<CodeLine>>>>;
    type PrepaintState = Rc<Vec<CodeLine>>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let text = self.text.clone();
        let runs = std::mem::take(&mut self.runs);
        let code_spans = std::mem::take(&mut self.code_spans);
        let style = self.style.clone();
        let measured = Rc::new(RefCell::new(Rc::new(Vec::new())));
        let slot = Rc::clone(&measured);
        let layout = window.request_measured_layout(
            Style::default(),
            move |known, available, window, cx| {
                let wrap_width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let shaped = crate::ui::safe_wrap_lines(
                    window.text_system(),
                    text.clone(),
                    style.font_size,
                    &runs,
                    wrap_width,
                    &[],
                    &[],
                );
                let mut measured_size: Size<Pixels> = Size::default();
                let mut lines = Vec::new();
                for (range, line) in shaped {
                    let start = range.start;
                    let end = range.end;
                    let mut extra = px(0.);
                    let mut backgrounds = Vec::new();
                    for span in &code_spans {
                        let clipped = span.start.max(start)..span.end.min(end);
                        if clipped.is_empty() {
                            continue;
                        }
                        let local = clipped.start - start..clipped.end - start;
                        let vertical = VerticalBounds::for_code(
                            &line.unwrapped_layout,
                            &local,
                            cx.text_system(),
                            px(0.),
                            style.line_height,
                            style.padding,
                        );
                        let (above, below) = vertical.overflow(style.line_height, style.padding);
                        extra = extra.max(above).max(below);
                        backgrounds.push((local, vertical));
                    }
                    for (_, vertical) in &mut backgrounds {
                        vertical.top += extra;
                        vertical.bottom += extra;
                    }
                    let height = style.line_height + extra * 2.;
                    let line_size = line.size(height);
                    measured_size.width = measured_size.width.max(line_size.width).ceil();
                    measured_size.height += line_size.height;
                    lines.push(CodeLine {
                        text: line,
                        start,
                        height,
                        backgrounds,
                    });
                }
                *slot.borrow_mut() = Rc::new(lines);
                measured_size
            },
        );
        (layout, measured)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        measured: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        let lines = Rc::clone(&measured.borrow());
        if let Some(sink) = &self.layout_sink {
            *sink.borrow_mut() = Some(CodeTextLayout {
                lines: Rc::clone(&lines),
                bounds,
            });
        }
        lines
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        lines: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut origin = bounds.origin;
        for line in lines.iter() {
            let align = self.style.align;
            let _ =
                line.text
                    .paint_background(origin, line.height, align, Some(bounds), window, cx);
            line.paint_code(
                origin,
                bounds.size.width,
                &self.style,
                self.selection.as_ref(),
                window,
            );
            let _ = line
                .text
                .paint(origin, line.height, align, Some(bounds), window, cx);
            origin.y += line.text.size(line.height).height;
        }
    }
}

impl CodeLine {
    fn paint_code(
        &self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &CodeTextStyle,
        selection: Option<&Range<usize>>,
        window: &mut Window,
    ) {
        if self.backgrounds.is_empty() {
            return;
        }
        let layout = &self.text.unwrapped_layout;
        let wraps = self.text.wrap_boundaries();
        let mut start = 0;
        let mut start_x = px(0.);
        let mut y = origin.y;
        for (end, end_x) in wraps
            .iter()
            .map(|boundary| {
                let glyph = &layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix];
                (glyph.index, glyph.position.x)
            })
            .chain([(layout.len, layout.width)])
        {
            let remaining_x = width - (end_x - start_x);
            let left = origin.x
                + match style.align {
                    TextAlign::Left => px(0.),
                    TextAlign::Center => remaining_x.half(),
                    TextAlign::Right => remaining_x,
                };
            let x_for_index = |index| {
                left + (if index == end {
                    end_x
                } else {
                    layout.x_for_index(index)
                }) - start_x
            };
            for (span, vertical) in &self.backgrounds {
                let section = start.max(span.start)..end.min(span.end);
                if section.is_empty() {
                    continue;
                }
                paint_sections(section, self.start, selection, |section, selected| {
                    let x0 = x_for_index(section.start);
                    let x1 = x_for_index(section.end);
                    if x0 < x1 {
                        let rect = Bounds::new(
                            point(x0, y + vertical.top),
                            size(x1 - x0, vertical.bottom - vertical.top),
                        );
                        let color = if selected {
                            style.selected_background
                        } else {
                            style.background
                        };
                        window.paint_quad(fill(rect, color));
                    }
                });
            }
            start = end;
            start_x = end_x;
            y += self.height;
        }
    }
}

fn paint_sections(
    section: Range<usize>,
    line_start: usize,
    selection: Option<&Range<usize>>,
    mut paint: impl FnMut(Range<usize>, bool),
) {
    if let Some(selection) = selection {
        let start = section
            .start
            .max(selection.start.saturating_sub(line_start));
        let end = section.end.min(selection.end.saturating_sub(line_start));
        if start < end {
            if section.start < start {
                paint(section.start..start, false);
            }
            paint(start..end, true);
            if end < section.end {
                paint(end..section.end, false);
            }
            return;
        }
    }
    paint(section, false);
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::{VerticalBounds, paint_sections};

    #[test]
    fn inline_code_leaves_room_above_and_below_tall_glyphs() {
        let vertical = VerticalBounds {
            top: px(1.),
            bottom: px(45.),
        };
        assert_eq!(vertical.overflow(px(43.), px(2.)), (px(1.), px(4.)));
        let fitting = VerticalBounds {
            top: px(2.),
            bottom: px(41.),
        };
        assert_eq!(fitting.overflow(px(43.), px(2.)), (px(0.), px(0.)));
    }

    #[test]
    fn inline_code_partial_selection_respects_each_wrapped_section() {
        let selection = 15..22;
        let mut painted = Vec::new();
        for section in [2..8, 8..14] {
            paint_sections(section, 10, Some(&selection), |range, selected| {
                painted.push((range, selected))
            });
        }
        assert_eq!(
            painted,
            [(2..5, false), (5..8, true), (8..12, true), (12..14, false)]
        );
    }
}
