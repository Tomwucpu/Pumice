//! 统一源码卡片（代码块、HTML/公式源码卡片）单行排版、语法高亮提取与水平滚动光标探测。

use std::{
    cell::Cell,
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    ops::Range,
    rc::Rc,
};

use gpui::{prelude::*, *};
use pumice_core::{HighlightToken, hits_in_row};

use super::text_layer::render_text_layer;
use super::super::{
    EditorView,
    geometry::Geometry,
    projection::{Projection, ProjectionOptions},
    state::{CodeLineContext, ShapeKey, SourceCardHighlight},
};
use crate::ui::theme::Theme;
/// 统一源码卡片单行构建结果（由 `block_view::render_source_card` 装配为统一卡片）。
pub(in super::super) struct BuiltCodeLine {
    pub row_height: Pixels,
    pub line_height: Pixels,
    pub line_number: Option<usize>,
    pub text_el: AnyElement,
    pub natural_w: f32,
    pub active_caret_x: Option<f32>,
}

impl EditorView {
    /// 轻量构建统一源码卡片内的单行排版与交互元素（不绘制卡片外壳、边框或工具条）。
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn build_code_line_row(
        &self,
        row: usize,
        line: usize,
        ctx: CodeLineContext,
        text_width: Pixels,
        theme: Theme,
        measure_only: bool,
        window: &mut Window,
    ) -> BuiltCodeLine {
        let (doc, selection) = self.editor.view();
        let rows = self.editor.view_rows();
        let (_, mut span) = rows.range(doc, row);
        let start = span.start;
        if ctx.empty_placeholder {
            span = start..start;
        }
        let line_start = doc.line_start(line);
        let active = rows.row(doc, selection.head) == row;
        let caret_on = !self.readonly && self.editor.caret_on;
        let mode = self.editor.mode();
        let syntax = self.editor.view_syntax();
        let editor_focused = self.is_edit_focused(window);
        let wrap_width = (!ctx.no_wrap).then_some(text_width);
        let shape_width = wrap_width.unwrap_or(px(0.));
        let current = self.editor.current_hit();
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);

        let tab_size = self.markdown_settings.effective_code_indent_size();
        let row_hash = {
            let mut hasher = DefaultHasher::new();
            0xfdu8.hash(&mut hasher);
            for hit in hits_in_row(&self.editor.hits, span.clone()) {
                hit.start.hash(&mut hasher);
                hit.end.hash(&mut hasher);
                (current.as_ref() == Some(hit)).hash(&mut hasher);
            }
            ctx.empty_placeholder.hash(&mut hasher);
            ctx.no_wrap.hash(&mut hasher);
            ctx.highlight.hash(&mut hasher);
            tab_size.hash(&mut hasher);
            hasher.finish()
        };

        let row_composing = self
            .editor
            .composition
            .as_ref()
            .is_some_and(|ime| span.end > ime.original.start || span.start >= ime.original.start);
        let shape_key = ShapeKey {
            generation: self.editor.generation,
            parsed_revision: self.editor.parsed_revision,
            parsed_generation: self.editor.parsed_generation,
            width: f32::from(shape_width).to_bits(),
            text_scale_bits: self.scale.text_scale.to_bits(),
            end: span.end,
            row_hash,
            source: false,
            in_code: true,
            segmented: false,
            composing: row_composing,
            dark: theme.dark,
        };

        let cached = (!shape_key.composing)
            .then(|| {
                self.editor
                    .shapes
                    .borrow()
                    .get(&start)
                    .filter(|entry| entry.key == shape_key)
                    .cloned()
            })
            .flatten();

        let shape_entry = if let Some(entry) = cached {
            entry
        } else {
            let raw = if ctx.empty_placeholder {
                String::new()
            } else {
                doc.slice(span.clone())
            };
            let row_hits: Vec<Range<usize>> = hits_in_row(&self.editor.hits, span.clone())
                .cloned()
                .collect();
            let code_tokens = if !raw.is_empty() {
                match ctx.highlight {
                    SourceCardHighlight::CodeBlock(block_start) => {
                        let code_meta = syntax.and_then(|s| s.code_block_at(block_start));
                        self.extract_code_tokens(code_meta, None, line, line_start, start, raw.len())
                    }
                    SourceCardHighlight::HtmlBlock(html_start) => {
                        let html_meta = syntax.and_then(|s| s.html_block_at(html_start));
                        self.extract_code_tokens(None, html_meta, line, line_start, start, raw.len())
                    }
                    SourceCardHighlight::Plain => Vec::new(),
                }
            } else {
                Vec::new()
            };
            let proj_opts = ProjectionOptions {
                show_br_tags: false,
                collapse_whitespace: false,
                merge_soft_breaks: false,
                first_line_indent: px(0.),
                active_caret: None,
                picture_alt_fallback: false,
                table_picture_placeholders: false,
                tab_size,
            };
            let projection = Projection::new_with_options(
                raw.as_str(),
                start,
                syntax,
                &[],
                marked,
                mode,
                true,
                &code_tokens,
                None,
                None,
                None,
                &theme,
                self.scale,
                &row_hits,
                current.as_ref(),
                proj_opts,
            );
            self.shape_or_cached_row(start, shape_key, wrap_width, projection, window)
        };

        let line_height = shape_entry.projection.line_height;
        let font_size = shape_entry.projection.font_size;
        let row_height = shape_entry.layout.height(line_height);
        let natural_w = if ctx.no_wrap {
            f32::from(shape_entry.layout.max_line_width()) + 20.0
        } else {
            f32::from(text_width)
        };
        let reveal_req = self.editor.caret_reveal_for_current();
        let keyboard_follow = reveal_req.is_some();
        let input_follow = selection.range().is_empty()
            && (reveal_req.is_some_and(|req| req.head == selection.head)
                || self.typewriter.pending_center);
        let suppress_html_source_caret = matches!(
            ctx.highlight,
            SourceCardHighlight::HtmlBlock(block_start)
                if self.html.caret_in_preview == Some(block_start)
        );
        let active_caret_x = if ctx.no_wrap
            && !self.readonly
            && !suppress_html_source_caret
            && editor_focused
            && active
            && (keyboard_follow || input_follow)
            && !measure_only
        {
            let probe = Geometry {
                bounds: Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(natural_w.max(f32::from(text_width))), row_height),
                ),
                shape: shape_entry.clone(),
                line_height,
                selection: theme.states.sel.into(),
            };
            probe.position(selection.head).map(|pt| f32::from(pt.x))
        } else {
            None
        };

        let text_layer = render_text_layer(&shape_entry, line_height, theme);
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let focus_prepaint = focus.clone();
        let preserve_sel = self.preserve_active_selection;
        let preserve_caret = self.preserve_active_caret;
        let readonly = self.readonly;
        let caret_pos = Rc::new(Cell::new(None));
        let caret_pos_writer = caret_pos.clone();

        let bg_canvas = canvas(
            move |bounds, window, _| Geometry {
                bounds,
                shape: shape_entry,
                line_height,
                selection: super::super::resolve_selection_color(
                    focus_prepaint.is_focused(window),
                    preserve_sel,
                    &theme,
                ),
            },
            move |_bounds, geometry, window, _| {
                geometry.paint_bg_spans(window);
                geometry.paint_selection(selection, window);
                if !readonly
                    && !suppress_html_source_caret
                    && active
                    && caret_on
                    && selection.range().is_empty()
                    && (focus.is_focused(window) || (preserve_caret && window.is_window_active()))
                {
                    caret_pos_writer.set(geometry.position(selection.head));
                }
                layouts
                    .borrow_mut()
                    .insert(geometry.projection().source_start, geometry);
            },
        )
        .absolute()
        .inset_0();

        let caret_slot = (!measure_only).then(|| self.caret_slot.clone());
        let caret_canvas = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                if let Some(caret) = caret_pos.get() {
                    let rect = crate::ui::caret::caret_bounds(
                        caret.x,
                        caret.y,
                        font_size,
                        line_height,
                        window.scale_factor(),
                    );
                    if let Some(slot) = &caret_slot {
                        *slot.borrow_mut() = Some(crate::ui::caret::CaretDrawSpec {
                            bounds: rect,
                            clip: Some(window.content_mask().bounds),
                            color: theme.accent.primary.into(),
                        });
                    }
                }
            },
        )
        .absolute()
        .inset_0();

        let text_el = div()
            .id(("code-line", row))
            .relative()
            .w_full()
            .h(row_height)
            .text_size(font_size)
            .line_height(line_height)
            .child(bg_canvas)
            .child(text_layer)
            .child(caret_canvas)
            .into_any_element();

        BuiltCodeLine {
            row_height,
            line_height,
            line_number: ctx.line_number,
            text_el,
            natural_w,
            active_caret_x,
        }
    }


    pub(super) fn extract_code_tokens(
        &self,
        code_meta: Option<&pumice_core::CodeBlock>,
        html_meta: Option<&pumice_core::HtmlBlock>,
        line: usize,
        line_start: usize,
        start: usize,
        raw_len: usize,
    ) -> Vec<HighlightToken> {
        let (doc, _) = self.editor.view();
        if let Some(block) = code_meta {
            if block.fenced && (line_start < block.content.start || line_start >= block.content.end) {
                return Vec::new();
            }
            let lines = self.editor.code_highlight(block);
            let first = doc.line_at(block.content.start);
            let shift = line_start as isize - start as isize;
            return lines
                .get(line.saturating_sub(first))
                .map(|tokens| {
                    tokens
                        .iter()
                        .filter_map(|token| {
                            let from =
                                (token.range.start as isize + shift).clamp(0, raw_len as isize) as usize;
                            let to =
                                (token.range.end as isize + shift).clamp(0, raw_len as isize) as usize;
                            (to > from).then(|| HighlightToken {
                                range: from..to,
                                kind: token.kind,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        if let Some(html) = html_meta {
            let lines = self.editor.html_highlight(html.range.clone());
            let first = doc.line_at(html.range.start);
            let shift = line_start as isize - start as isize;
            return lines
                .get(line.saturating_sub(first))
                .map(|tokens| {
                    tokens
                        .iter()
                        .filter_map(|token| {
                            let from =
                                (token.range.start as isize + shift).clamp(0, raw_len as isize) as usize;
                            let to =
                                (token.range.end as isize + shift).clamp(0, raw_len as isize) as usize;
                            (to > from).then(|| HighlightToken {
                                range: from..to,
                                kind: token.kind,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        Vec::new()
    }
}
