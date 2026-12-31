//! 业务无关的安全换行排版工具与 GPUI `SafeText` 元素（复用 `pumice_core::wrap`）。

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{
    App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, SharedString, Size, Style, TextAlign, TextRun, Window,
    WindowTextSystem, WrappedLine, point, px, size,
};
use pumice_core::wrap::{BreakItem, choose_break_index, grapheme_units, has_unsafe_break};

/// 按单行无折行方式塑形多样式文本（规避 GPUI `shape_line` 在相邻装饰相同时跳过 `resolve_font` 的问题）。
pub(crate) fn shape_unwrapped_line(
    text_system: &WindowTextSystem,
    text: SharedString,
    font_size: Pixels,
    runs: &[TextRun],
) -> WrappedLine {
    if text.is_empty() {
        return WrappedLine::default();
    }
    text_system
        .shape_text(text, font_size, runs, None, None)
        .ok()
        .and_then(|mut lines| lines.drain(..).next())
        .unwrap_or_default()
}

/// 按字节区间 `[from..to)` 切片 `TextRun` 列表。
pub(crate) fn slice_text_runs(runs: &[TextRun], from: usize, to: usize) -> Vec<TextRun> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    for run in runs {
        let end = pos + run.len;
        if end > from && pos < to {
            let s = pos.max(from);
            let e = end.min(to);
            if s < e {
                let mut sub = run.clone();
                sub.len = e - s;
                out.push(sub);
            }
        }
        pos = end;
        if pos >= to {
            break;
        }
    }
    out
}

fn shift_ranges(ranges: &[Range<usize>], start: usize, end: usize) -> Vec<Range<usize>> {
    ranges
        .iter()
        .filter_map(|r| {
            let s = r.start.max(start);
            let e = r.end.min(end);
            (s < e).then_some((s - start)..(e - start))
        })
        .collect()
}

/// 安全逐行塑形：返回 `(原文本字节区间, 独立无折行 WrappedLine)` 列表。
///
/// - 硬换行 `\n` 会被拆分为独立逻辑段（不计入渲染行字节区间）。
/// - 快路径：无折行边界或 GPUI 折行完全符合 `pumice_core::wrap` 禁则时复用原塑形结果，无额外开销。
/// - 安全路径：按字形簇、避头尾禁则、`break_all` 区间与挤下（Push-out）规则重排。
pub fn safe_wrap_lines(
    text_system: &WindowTextSystem,
    text: SharedString,
    font_size: Pixels,
    runs: &[TextRun],
    wrap_width: Option<Pixels>,
    break_all: &[Range<usize>],
    object_ranges: &[Range<usize>],
) -> Vec<(Range<usize>, WrappedLine)> {
    let full = text.as_ref();
    if full.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seg_start = 0usize;
    while seg_start <= full.len() {
        let seg_end = full[seg_start..]
            .find('\n')
            .map_or(full.len(), |rel| seg_start + rel);
        let seg_text = &full[seg_start..seg_end];
        if seg_text.is_empty() {
            out.push((seg_start..seg_start, WrappedLine::default()));
        } else {
            let seg_runs = slice_text_runs(runs, seg_start, seg_end);
            let seg_ba = shift_ranges(break_all, seg_start, seg_end);
            let seg_objs = shift_ranges(object_ranges, seg_start, seg_end);
            if let Some(width) = wrap_width {
                let fast = text_system
                    .shape_text(
                        SharedString::from(seg_text.to_owned()),
                        font_size,
                        &seg_runs,
                        Some(width),
                        None,
                    )
                    .ok()
                    .and_then(|mut lines| lines.drain(..).next());
                if let Some(line) = fast {
                    let wraps = line.wrap_boundaries();
                    if wraps.is_empty() {
                        out.push((seg_start..seg_end, line));
                    } else {
                        let layout = &line.unwrapped_layout;
                        let boundaries: Vec<usize> = wraps
                            .iter()
                            .map(|b| layout.runs[b.run_ix].glyphs[b.glyph_ix].index)
                            .collect();
                        if !has_unsafe_break(seg_text, &boundaries, &seg_ba, &seg_objs) {
                            let mut prev = 0usize;
                            for b in boundaries.into_iter().chain(std::iter::once(seg_text.len())) {
                                let sub_runs = slice_text_runs(&seg_runs, prev, b);
                                let sub_line = shape_unwrapped_line(
                                    text_system,
                                    SharedString::from(seg_text[prev..b].to_owned()),
                                    font_size,
                                    &sub_runs,
                                );
                                out.push(((seg_start + prev)..(seg_start + b), sub_line));
                                prev = b;
                            }
                        } else {
                            let units = grapheme_units(seg_text, &seg_ba, &seg_objs);
                            let mut prev_x = 0.0_f32;
                            let items: Vec<BreakItem> = units
                                .iter()
                                .map(|u| {
                                    let x_end = f32::from(layout.x_for_index(u.byte_range.end));
                                    let adv = (x_end - prev_x).max(0.0);
                                    prev_x = x_end;
                                    BreakItem::new(adv, u.legal_break_before, u.is_whitespace)
                                })
                                .collect();
                            let avail = f32::from(width).max(0.0);
                            let mut idx = 0usize;
                            while idx < items.len() {
                                let end_idx = choose_break_index(&items, idx, avail);
                                let b0 = units[idx].byte_range.start;
                                let b1 = units[end_idx - 1].byte_range.end;
                                let sub_runs = slice_text_runs(&seg_runs, b0, b1);
                                let sub_line = shape_unwrapped_line(
                                    text_system,
                                    SharedString::from(seg_text[b0..b1].to_owned()),
                                    font_size,
                                    &sub_runs,
                                );
                                out.push(((seg_start + b0)..(seg_start + b1), sub_line));
                                idx = end_idx;
                            }
                        }
                    }
                } else {
                    out.push((
                        seg_start..seg_end,
                        shape_unwrapped_line(
                            text_system,
                            SharedString::from(seg_text.to_owned()),
                            font_size,
                            &seg_runs,
                        ),
                    ));
                }
            } else {
                out.push((
                    seg_start..seg_end,
                    shape_unwrapped_line(
                        text_system,
                        SharedString::from(seg_text.to_owned()),
                        font_size,
                        &seg_runs,
                    ),
                ));
            }
        }
        if seg_end == full.len() {
            break;
        }
        seg_start = seg_end + 1;
    }
    out
}

/// 可直接替代 `gpui::StyledText` 的安全换行文本元素（支持禁则、`break_all` 与字形簇保护）。
pub struct SafeText {
    text: SharedString,
    runs: Vec<TextRun>,
    align: TextAlign,
    break_all: Vec<Range<usize>>,
}

impl SafeText {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            runs: Vec::new(),
            align: TextAlign::Left,
            break_all: Vec::new(),
        }
    }

    pub fn with_runs(mut self, runs: Vec<TextRun>) -> Self {
        self.runs = runs;
        self
    }

    pub fn with_align(mut self, align: TextAlign) -> Self {
        self.align = align;
        self
    }

    pub fn with_break_all(mut self, break_all: Vec<Range<usize>>) -> Self {
        self.break_all = break_all;
        self
    }
}

impl IntoElement for SafeText {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

pub struct SafeTextState {
    lines: Rc<RefCell<Vec<(Range<usize>, WrappedLine)>>>,
    line_height: Pixels,
}

impl Element for SafeText {
    type RequestLayoutState = SafeTextState;
    type PrepaintState = Vec<(Range<usize>, WrappedLine)>;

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
        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = text_style.line_height_in_pixels(window.rem_size());
        let text = self.text.clone();
        let runs = if self.runs.is_empty() && !text.is_empty() {
            vec![text_style.to_run(text.len())]
        } else {
            self.runs.clone()
        };
        let break_all = self.break_all.clone();
        let slot: Rc<RefCell<Vec<(Range<usize>, WrappedLine)>>> =
            Rc::new(RefCell::new(Vec::new()));
        let measure_slot = Rc::clone(&slot);
        let style = Style {
            size: Size {
                width: gpui::relative(1.).into(),
                height: gpui::Length::Auto,
            },
            ..Style::default()
        };
        let layout_id = window.request_measured_layout(
            style,
            move |known_dimensions, available_space, window, _| {
                let wrap_width = known_dimensions.width.or_else(|| match available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    AvailableSpace::MinContent => Some(px(1.)),
                    AvailableSpace::MaxContent => None,
                });
                let lines = safe_wrap_lines(
                    window.text_system(),
                    text.clone(),
                    font_size,
                    &runs,
                    wrap_width,
                    &break_all,
                    &[],
                );
                let mut max_w = px(0.);
                let mut total_h = px(0.);
                for (_, line) in &lines {
                    let sz = line.size(line_height);
                    max_w = max_w.max(sz.width);
                    total_h += sz.height;
                }
                let width = wrap_width.unwrap_or(max_w);
                *measure_slot.borrow_mut() = lines;
                size(width, total_h.max(line_height))
            },
        );
        (layout_id, SafeTextState { lines: slot, line_height })
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        std::mem::take(&mut *state.lines.borrow_mut())
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        lines: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut y = bounds.top();
        let line_height = state.line_height;
        for (_, line) in lines.iter() {
            let line_w = line.unwrapped_layout.width;
            let align_x = match self.align {
                TextAlign::Left => px(0.),
                TextAlign::Center => (bounds.size.width - line_w).max(px(0.)) * 0.5,
                TextAlign::Right => (bounds.size.width - line_w).max(px(0.)),
            };
            let _ = line.paint(
                point(bounds.left() + align_x, y),
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
            y += line.size(line_height).height;
        }
    }
}
