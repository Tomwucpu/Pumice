//! 编辑器行级与分片渲染管线：普通行、分片段落、合并段落、内联公式图像附加与源码行号槽。

use std::{
    cell::Cell,
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    ops::Range,
    rc::Rc,
};

use gpui::{prelude::*, *};
use pumice_core::{Markdown, Style as MarkdownStyle, hits_in_row};

use super::{
    EditorRowSpan, InlineMathPreview,
    list_marks::{render_list_bullet, resolve_live_list_alignment},
    popovers::render_single_line_footnote_returns,
    text_layer::{paint_source_space_marker, render_text_layer},
};
use super::super::{
    EditorView, alert_meta,
    geometry::Geometry,
    layout, picture,
    projection::{
        Projection, ProjectionOptions, RowLayout, extract_bg_spans, needs_safe_rewrap,
        shape_rich_row, shape_unwrapped_line, should_draw_heading_underline,
    },
    reveal,
    state::{ShapeEntry, ShapeKey},
};
use crate::features::table;
use crate::ui::{
    icons,
    theme::{Theme, fade, metrics},
};

/// 行内分片实测排版度量，供 `inline_wrap` 在首帧零闪烁计算列表标记与实时行号对齐偏移。
#[derive(Clone, Copy, Debug)]
pub(super) struct SegmentMetrics {
    pub width: f32,
    pub height: f32,
    pub first_sub_h: f32,
    pub first_sub_extra_top: f32,
    pub first_sub_optical_center: f32,
    pub is_multiline: bool,
}

impl EditorView {
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn editor_row(
        &self,
        row: usize,
        width: Pixels,
        consumed_list_depth: usize,
        gutter_inset_x: f32,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        self.editor_row_inner(
            row,
            width,
            consumed_list_depth,
            gutter_inset_x,
            false,
            false,
            None,
            theme,
            entity,
            measure_only,
            window,
            cx,
        )
    }

    /// 供块级图片展开/收起动画容器渲染纯源码行（跳过行尾重复预览与重复行号，并在收起补间期间保持源码可见）。
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn editor_row_for_block_image_source(
        &self,
        row: usize,
        width: Pixels,
        consumed_list_depth: usize,
        gutter_inset_x: f32,
        pic_start: usize,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        self.editor_row_inner(
            row,
            width,
            consumed_list_depth,
            gutter_inset_x,
            true,
            true,
            Some(pic_start),
            theme,
            entity,
            measure_only,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn editor_row_inner(
        &self,
        row: usize,
        width: Pixels,
        consumed_list_depth: usize,
        gutter_inset_x: f32,
        suppress_block_preview: bool,
        suppress_live_line_number: bool,
        force_reveal_picture: Option<usize>,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let (doc, _) = self.editor.view();
        let rows = self.editor.view_rows();
        if row >= rows.count(doc) {
            return div().into_any_element();
        }
        let (line, r) = rows.range(doc, row);
        let grid_end = if row == rows.first(line) {
            doc.line_start(line + 1)
        } else {
            r.end
        };
        if !measure_only {
            self.math.renderer.set_scale_factor(window.scale_factor());
        }
        if let Some(table) = table::grid_for_row(
            self,
            row,
            r.start..grid_end,
            width,
            consumed_list_depth > 0,
            entity,
            measure_only,
            window,
            cx,
        ) {
            return table;
        }
        // 在行内图片分片包装前先拦截实时模式隐藏行（如表格续行），避免图片在表格下方重复渲染。
        if !self.editor.source && self.is_view_hidden_line(doc, line) {
            return div().h_0().into_any_element();
        }
        let physical_line = doc.line_start(line)..doc.line_end(line);
        if !self.editor.source
            && let Some(md) = self.editor.view_syntax()
            && let Some(plan) = self.picture_wrap_plan(
                line,
                physical_line.clone(),
                width,
                consumed_list_depth,
                force_reveal_picture,
                md,
                theme,
                window,
                cx,
            )
        {
            if !measure_only {
                self.editor
                    .active_picture_wraps
                    .borrow_mut()
                    .insert(physical_line.start, plan.clone());
            }
            // 视觉行可能跨越源码分片。每个分片只发射起点落在自己范围内的行。
            return div()
                .flex()
                .flex_col()
                .w_full()
                .children(plan.spans_in(r).map(|range| {
                    let span = EditorRowSpan {
                        row,
                        line,
                        range,
                        line_text: &plan.text,
                        picture_wrap: Some(&plan.key),
                        suppress_block_preview,
                        force_reveal_picture,
                        gutter_inset_x,
                        suppress_live_line_number,
                    };
                    self.render_editor_row_span(
                        &span,
                        width,
                        consumed_list_depth,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                    )
                }))
                .into_any_element();
        }
        let line_text = doc.slice(physical_line);
        let span = EditorRowSpan {
            row,
            line,
            range: r,
            line_text: &line_text,
            picture_wrap: None,
            suppress_block_preview,
            force_reveal_picture,
            gutter_inset_x,
            suppress_live_line_number,
        };
        self.render_editor_row_span(
            &span,
            width,
            consumed_list_depth,
            theme,
            entity,
            measure_only,
            window,
            cx,
        )
    }


    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_segment(
        &self,
        row_span: &EditorRowSpan<'_>,
        width: Pixels,
        consumed_list_depth: usize,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
        segment: Option<Range<usize>>,
    ) -> AnyElement {
        self.render_segment_measured(
            row_span,
            width,
            consumed_list_depth,
            theme,
            entity,
            measure_only,
            window,
            cx,
            segment,
        )
        .0
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_segment_measured(
        &self,
        row_span: &EditorRowSpan<'_>,
        width: Pixels,
        consumed_list_depth: usize,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
        segment: Option<Range<usize>>,
    ) -> (AnyElement, SegmentMetrics) {
        let (doc, selection) = self.editor.view();
        let rows = self.editor.view_rows();
        let EditorRowSpan {
            row,
            line,
            line_text,
            picture_wrap,
            suppress_block_preview,
            force_reveal_picture,
            gutter_inset_x,
            suppress_live_line_number,
            ..
        } = *row_span;
        let prewrapped = picture_wrap.is_some();
        let mut span = row_span.range.clone();
        let line_end = doc.line_end(line);
        let row_end = if prewrapped { line_end } else { span.end };
        let segmented = segment.is_some();
        if let Some(range) = segment {
            span = range;
        }
        let start = span.start;
        let active = if prewrapped {
            segment_owns_caret(&span, row_end, selection.head)
        } else {
            rows.row(doc, selection.head) == row
                && (!segmented || segment_owns_caret(&span, row_end, selection.head))
        };
        let caret_on = !self.readonly && self.editor.caret_on;
        let mode = self.editor.mode();
        // 源码模式当前行高亮覆盖整条物理行（即使超长行被分片），光标仍只由 active 所在分片绘制。
        let source_line_active = mode.is_source() && doc.line_at(selection.head) == line;
        let syntax = self.editor.view_syntax();
        let syntax_live = (!mode.is_source()).then_some(syntax).flatten();
        let line_start = doc.line_start(line);

        if syntax_live.is_some() && self.is_live_hidden_line(line) {
            return (
                div().h_0().into_any_element(),
                SegmentMetrics {
                    width: 0.0,
                    height: 0.0,
                    first_sub_h: 0.0,
                    first_sub_extra_top: 0.0,
                    first_sub_optical_center: 0.0,
                    is_multiline: false,
                },
            );
        }

        let editor_focused = self.is_edit_focused(window);
        let code_meta = syntax.and_then(|s| {
            s.code_block_at(line_start)
                .or_else(|| s.code_block_at(line_end.saturating_sub(1).max(line_start)))
        });
        let empty_placeholder = syntax_live.is_some_and(|md| {
            md.front_matter_body().is_some_and(|b| b.is_empty())
                && line > 0
                && md.front_matter_fence(line_start)
        });
        if empty_placeholder {
            span = start..start;
        }

        let mut revealed = picture_wrap.map_or_else(
            || {
                self.resolve_revealed_spans(
                    line,
                    start,
                    line_start,
                    &span,
                    empty_placeholder,
                    syntax_live,
                    editor_focused,
                )
            },
            |wrap| wrap.revealed.clone(),
        );
        if let Some(forced_pic) = force_reveal_picture
            && let Some(md) = syntax_live
            && let Some(pic) = md
                .pictures_in(line_start..line_end)
                .find(|p| p.range.start == forced_pic)
            && !revealed.contains(&pic.range)
        {
            revealed.push(pic.range.clone());
        }
        let mut revealed_block_pic = None;
        if let Some(md) = syntax_live {
            for pic in md.pictures_in(span.clone()) {
                let status = picture::peek_picture_status(self, &pic.target, cx);
                let source_only = status.is_source_only();
                if source_only && !revealed.contains(&pic.range) {
                    revealed.push(pic.range.clone());
                }
                let is_revealed = source_only
                    || force_reveal_picture == Some(pic.range.start)
                    || revealed.contains(&pic.range);
                if pic.block
                    && is_revealed
                    && span.contains(&pic.range.start)
                    && revealed_block_pic.is_none()
                {
                    revealed_block_pic = Some((pic, status));
                }
            }
        }
        let collapsed_block_picture = syntax_live.filter(|_| !segmented).and_then(|md| {
            let picture = md.pictures_in(line_start..line_end).find(|p| p.block)?;
            if force_reveal_picture == Some(picture.range.start)
                || picture::peek_picture_status(self, &picture.target, cx).is_source_only()
            {
                return None;
            }
            let ctx = self.reveal_context(md, editor_focused);
            (!reveal::is_picture_revealed(&ctx, self.active_reveal_freeze(), picture))
                .then_some(picture)
        });
        let block_picture_line = collapsed_block_picture.is_some();
        if let Some(picture) = collapsed_block_picture
            && !picture::preview_belongs_to_span(&picture.range, &span, false)
        {
            return (
                div().h_0().into_any_element(),
                SegmentMetrics {
                    width: 0.0,
                    height: 0.0,
                    first_sub_h: 0.0,
                    first_sub_extra_top: 0.0,
                    first_sub_optical_center: 0.0,
                    is_multiline: false,
                },
            );
        }
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);

        let mut heading = None;
        let mut rule = false;
        if let Some(syntax) = syntax_live {
            for style in syntax.styles_in(span.clone()) {
                match style.style {
                    MarkdownStyle::Heading(level) => heading = Some(level),
                    MarkdownStyle::Rule if !revealed.contains(&style.range) => rule = true,
                    _ => {}
                }
            }
        }

        let (item_depth, live_list_indent_hide) = syntax_live.map_or((0, None), |s| {
            resolve_live_list_alignment(
                doc,
                s,
                line,
                line_text,
                line_start,
                line_end,
                self.editor.soft_break_line == Some(line),
                marked,
            )
        });
        let line_task = syntax_live.and_then(|s| {
            let index = s.tasks.partition_point(|task| task.range.end <= line_start);
            s.tasks.get(index).filter(|task| task.range.start < line_end)
        });
        let task = line_task.filter(|t| t.range.start >= start && t.range.start < span.end);
        let task_info = task.map(|task| {
            let bullet_start = syntax
                .into_iter()
                .flat_map(|s| s.styles_in(start..task.range.start))
                .find_map(|s| matches!(s.style, MarkdownStyle::Bullet).then_some(s.range.start));
            let prefix_start = bullet_start.unwrap_or(task.range.start);
            let trailing_space = !empty_placeholder
                && task.range.end < span.end
                && doc
                    .slice(task.range.end..(task.range.end + 1).min(span.end))
                    .chars()
                    .next()
                    .is_some_and(|ch| ch == ' ' || ch == '\t');
            let content_start = task.range.end + usize::from(trailing_space);
            (
                bullet_start,
                prefix_start,
                content_start,
                task.range.clone(),
                task.checked,
            )
        });

        let checkbox = task_info.is_some();
        let task_hide = if checkbox {
            task_info
                .as_ref()
                .map(|(_, prefix_start, content_start, _, _)| *prefix_start..*content_start)
        } else {
            None
        };
        let task_strike_from = line_task.filter(|t| t.checked).map(|_| {
            task_info
                .as_ref()
                .map_or(start, |(_, _, content_start, _, _)| *content_start)
        });

        let item_mark = syntax_live
            .and_then(|s| s.item_mark_on_line(line_start, line_text))
            .filter(|mark| mark.marker.start >= start && mark.marker.start < span.end);
        let alert_line = (!segmented)
            .then(|| {
                syntax_live
                    .and_then(|s| s.alert_on_line(line_start, line_end))
                    .filter(|a| a.tag.start >= start && a.tag.end <= span.end)
            })
            .flatten();
        let effective_depth = item_depth.saturating_sub(consumed_list_depth);
        let draw_list_marker = effective_depth > 0;
        let show_bullet = draw_list_marker && !checkbox && item_mark.is_some();
        let (indent_px, _) =
            layout::list_slot_widths(f32::from(width), effective_depth, self.scale);
        let indent = px(indent_px);
        let gutter_w = if mode.is_source() {
            px(layout::source_gutter_width(doc.line_count()))
        } else {
            px(0.)
        };
        let text_width = (width - indent - gutter_w).max(px(1.));
        let mut shape_width = if alert_line.is_some() {
            (text_width - px(96. * self.scale.text_scale)).max(px(40.))
        } else if let Some((pic, _)) = &revealed_block_pic
            && let Some(md) = syntax_live
        {
            let (_, _, icon_size) = self.picture_icon_metrics(md, &pic.range);
            (text_width - px(icon_size + 2.)).max(px(40.))
        } else {
            text_width
        };

        let last_row_of_line = if prewrapped {
            row_span.range.end == line_end
        } else {
            row == rows.first(line + 1).saturating_sub(1)
        };
        let first_row_of_line = if prewrapped {
            row_span.range.start == line_start
        } else {
            row == rows.first(line)
        };
        // 源码模式严格对齐 Typora CodeMirror 源码视图：全篇等行距、无段落额外间距；
        // 实时模式的块间外边距由顶层 `BlockTree.gap_before` 统一承担。
        let gap_before = 0.0_f32;
        let pad_top = px(0.);
        let pad_bottom = px(0.);

        let current = self.editor.current_hit();
        let in_code = mode.is_source() && code_meta.is_some();
        let source_space_marker = (mode.is_source() && !in_code && last_row_of_line)
            .then(|| source_space_marker_offset(line_text, line_end, &span))
            .flatten();
        let list_indent_hide = (!in_code && !empty_placeholder)
            .then_some(live_list_indent_hide)
            .flatten()
            .filter(|hide| hide.start >= start && hide.end <= span.end);
        let first_line_indent = if !mode.is_source()
            && self.markdown_settings.indent_first_line
            && !in_code
            && !segmented
            && !prewrapped
            && heading.is_none()
            && item_depth == 0
            && item_mark.is_none()
            && !checkbox
            && alert_line.is_none()
            && !rule
            && !empty_placeholder
            && first_row_of_line
            && !line_text.trim().is_empty()
            && !line_text.trim().eq_ignore_ascii_case("[toc]")
            && syntax_live.is_some_and(|s| {
                s.quote_depth(line_start) == 0
                    && !s.is_block_picture_line(line_start, line_end)
                    && s.link_def_on_line(line_start, line_end).is_none()
                    && s.footnote_def_at(line_start).is_none()
                    && !s.in_footnote_def_block(line_start)
                    && s.blocks_at_line(line)
                        .next()
                        .is_some_and(|b| b.kind == pumice_core::BlockKind::Paragraph && b.first_line == line)
            }) {
            px(2.0 * self.scale.body_size())
        } else {
            px(0.)
        };
        let collapse_ws = !mode.is_source() && !in_code && self.markdown_settings.ignore_line_break;
        let show_br = !mode.is_source() && self.markdown_settings.show_br_tags;
        let active_caret = if let Some(wrap) = picture_wrap {
            wrap.whitespace_caret
        } else if collapse_ws {
            syntax_live.and_then(|md| {
                let reveal_ctx = self.reveal_context(md, editor_focused);
                reveal::active_caret_for_ws(&reveal_ctx, self.active_reveal_freeze(), &span)
            })
        } else {
            None
        };
        let tab_size = self.markdown_settings.effective_code_indent_size();
        let proj_opts = ProjectionOptions {
            show_br_tags: show_br,
            collapse_whitespace: collapse_ws,
            merge_soft_breaks: false,
            first_line_indent,
            active_caret,
            picture_alt_fallback: false,
            table_picture_placeholders: false,
            tab_size,
        };
        let mut math_images = Vec::new();
        let mut math_previews: Vec<InlineMathPreview> = Vec::new();
        if syntax_live.is_some()
            && (self.markdown_options.inline_math || self.markdown_options.latex_delimiters)
            && editor_focused
            && let Some(empty) = self.empty_inline_math()
            && span.start <= empty.start && empty.end <= span.end
        {
            math_previews.push(InlineMathPreview {
                offset: empty.start,
                image: None,
                error: None,
                hint: Some("空行内公式"),
            });
        }
        if let Some(md) = syntax_live {
            let em = heading.map_or(px(self.scale.body_size()), |level| {
                px(self.scale.heading(level).0)
            });
            let start_ix = md.math.partition_point(|formula| formula.range.start < span.start);
            for formula in md.math[start_ix..].iter()
                .take_while(|formula| formula.range.start < span.end)
                .filter(|formula| formula.kind == pumice_core::MathKind::Inline && formula.range.end <= span.end)
            {
                let editing = self.editing_math(formula, editor_focused);
                let (key, result) = self.fetch_inline_math(formula, em, theme.dark, !measure_only, editing);
                let offset = formula.range.start;
                if !editing {
                    match result {
                        Some(Ok(image)) => math_images.push((formula.range.clone(), image)),
                        Some(Err(message)) => math_previews.push(InlineMathPreview {
                            offset,
                            image: None,
                            error: Some(message),
                            hint: None,
                        }),
                        None => {}
                    }
                    continue;
                }
                if math_previews.iter().any(|preview| preview.offset == offset) {
                    continue;
                }
                if key.tex.trim().is_empty() {
                    if !measure_only {
                        self.math.previews.borrow_mut().remove(&offset);
                    }
                    math_previews.push(InlineMathPreview {
                        offset,
                        image: None,
                        error: None,
                        hint: Some("空行内公式"),
                    });
                    continue;
                }
                let (mut last_good, mut error) =
                    self.math_preview_state(offset, &key, result.as_ref(), measure_only);
                if let Some(Ok(image)) = &result {
                    last_good = Some(image.clone());
                    error = None;
                }
                if last_good.is_some() || error.is_some() {
                    math_previews.push(InlineMathPreview {
                        offset,
                        image: last_good,
                        error,
                        hint: None,
                    });
                }
            }
        }
        let row_hash = {
            let mut hasher = DefaultHasher::new();
            for span_r in revealed
                .iter()
                .filter(|r| r.start < span.end && r.end > span.start)
            {
                span_r.start.hash(&mut hasher);
                span_r.end.hash(&mut hasher);
            }
            0xffu8.hash(&mut hasher);
            prewrapped.hash(&mut hasher);
            for hit in hits_in_row(&self.editor.hits, span.clone()) {
                hit.start.hash(&mut hasher);
                hit.end.hash(&mut hasher);
                (current.as_ref() == Some(hit)).hash(&mut hasher);
            }
            for (range, image) in &math_images {
                range.hash(&mut hasher);
                image.image.id.hash(&mut hasher);
            }
            empty_placeholder.hash(&mut hasher);
            task_hide.as_ref().map(|r| (r.start, r.end)).hash(&mut hasher);
            list_indent_hide
                .as_ref()
                .map(|r| (r.start, r.end))
                .hash(&mut hasher);
            task_strike_from.hash(&mut hasher);
            show_br.hash(&mut hasher);
            collapse_ws.hash(&mut hasher);
            tab_size.hash(&mut hasher);
            f32::from(first_line_indent).to_bits().hash(&mut hasher);
            if collapse_ws {
                active_caret.hash(&mut hasher);
            }
            hasher.finish()
        };

        // 仅对位于预编辑起点及之后的行跳过 shapes 缓存，保留光标上方所有可见行的排版缓存命中。
        let row_composing = self
            .editor
            .composition
            .as_ref()
            .is_some_and(|ime| span.end > ime.original.start || span.start >= ime.original.start);
        let mut shape_key = ShapeKey {
            generation: self.editor.generation,
            parsed_revision: self.editor.parsed_revision,
            parsed_generation: self.editor.parsed_generation,
            width: f32::from(shape_width).to_bits(),
            text_scale_bits: self.scale.text_scale.to_bits(),
            end: span.end,
            row_hash,
            source: mode.is_source(),
            in_code,
            segmented,
            composing: row_composing,
            dark: theme.dark,
        };

        let cached = (!segmented && !shape_key.composing)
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
            let raw = if empty_placeholder {
                String::new()
            } else {
                doc.slice(span.clone())
            };
            let row_hits: Vec<Range<usize>> = hits_in_row(&self.editor.hits, span.clone())
                .cloned()
                .collect();
            let code_tokens = if in_code && !raw.is_empty() {
                self.extract_code_tokens(code_meta, None, line, line_start, start, raw.len())
            } else {
                Vec::new()
            };
            let mut projection = Projection::new_with_options(
                raw.as_str(),
                start,
                syntax,
                &revealed,
                marked,
                mode,
                in_code,
                &code_tokens,
                task_hide.as_ref(),
                list_indent_hide.as_ref(),
                task_strike_from,
                &theme,
                self.scale,
                &row_hits,
                current.as_ref(),
                proj_opts,
            );
            for (range, image) in math_images {
                let display = projection.display_range(&range);
                if !display.is_empty() {
                    projection.attach_formula(display, image);
                }
            }
            if segmented {
                let mut natural = if projection.needs_rich_layout() {
                    shape_rich_row(&projection, px(100_000.), window)
                        .iter()
                        .map(|sub| {
                            if prewrapped {
                                sub.width()
                            } else {
                                sub.chunks.last().map_or(px(0.), |chunk| chunk.x_end)
                            }
                        })
                        .max()
                        .unwrap_or(px(0.))
                } else {
                    shape_unwrapped_line(
                        window.text_system(),
                        projection.display.clone(),
                        projection.font_size,
                        &projection.runs,
                    )
                    .width()
                };
                if !prewrapped
                    && (!projection.code_spans().is_empty()
                        || !projection.key_spans.is_empty()
                        || !projection.footnote_spans.is_empty()
                        || !projection.bg_pill_spans().is_empty())
                {
                    natural += px(8.);
                }
                shape_width =
                    if prewrapped { natural } else { natural.ceil() }.clamp(px(1.), shape_width);
                shape_key.width = f32::from(shape_width).to_bits();
            }
            self.shape_or_cached_row(
                start,
                shape_key,
                (!prewrapped).then_some(shape_width),
                projection,
                window,
            )
        };
        // 行内图片把一行拆成多个横向文本分片，测量与命中必须使用同一宽度。
        let (width, text_width) = if segmented {
            (shape_width + indent + gutter_w, shape_width)
        } else {
            (width, text_width)
        };

        let line_height = shape_entry.projection.line_height;
        let font_size = shape_entry.projection.font_size;
        let height = if block_picture_line {
            px(0.)
        } else {
            shape_entry.layout.height(line_height)
        };

        let bullet_top_offset = match &shape_entry.layout {
            RowLayout::Rich(sublines) => sublines.first().map_or(px(0.), |sub| sub.extra_top),
            RowLayout::Wrapped(_) => px(0.),
        };
        let (first_sub_h, first_sub_is_multiline) = match &shape_entry.layout {
            RowLayout::Rich(sublines) => (
                sublines
                    .first()
                    .map_or(line_height, |sub| sub.height(line_height)),
                sublines.len() > 1,
            ),
            RowLayout::Wrapped(lines) => (line_height, lines.len() > 1),
        };
        let text_el = render_text_layer(&shape_entry, line_height, theme);
        let preview_shape = shape_entry.clone();
        let first_line_center_y =
            first_visual_line_optical_center_y(&shape_entry.layout, font_size, line_height);
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let focus_prepaint = focus.clone();
        let preserve_sel = self.preserve_active_selection;
        let preserve_caret = self.preserve_active_caret;
        let readonly = self.readonly;
        let setext_line = syntax_live.is_some_and(|s| s.setext_underline(line_start));
        let heading_underline =
            should_draw_heading_underline(heading, last_row_of_line, setext_line);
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
            move |bounds, geometry, window, cx| {
                if !readonly
                    && source_line_active
                    && (focus.is_focused(window) || (preserve_caret && window.is_window_active()))
                {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() - gutter_w, bounds.top()),
                            size(bounds.size.width + gutter_w, bounds.size.height),
                        ),
                        theme.states.hover,
                    ));
                }
                geometry.paint_code_pills(&theme, window);
                geometry.paint_bg_spans(window);
                geometry.paint_selection(selection, window);
                if mode.is_source() {
                    geometry.paint_selected_source_spaces(
                        selection,
                        source_space_marker,
                        &theme,
                        window,
                    );
                }
                if let Some(origin) = source_space_marker.and_then(|offset| geometry.position(offset))
                {
                    paint_source_space_marker(
                        origin,
                        geometry.projection().font_size,
                        line_height,
                        &theme,
                        window,
                        cx,
                    );
                }
                if rule {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.top() + line_height * 0.5),
                            size(bounds.size.width, px(2.)),
                        ),
                        theme.borders.rule,
                    ));
                }
                if heading_underline {
                    let color = if heading == Some(1) {
                        theme.borders.heading_rule
                    } else {
                        theme.borders.rule
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.bottom() - px(1.)),
                            size(bounds.size.width, px(1.)),
                        ),
                        color,
                    ));
                }
                if !readonly
                    && active
                    && !block_picture_line
                    && caret_on
                    && selection.range().is_empty()
                    && (focus.is_focused(window) || (preserve_caret && window.is_window_active()))
                {
                    caret_pos_writer.set(geometry.caret_geometry(selection.head));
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
                        caret.row_top,
                        caret.font_size,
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

        let bullet = show_bullet.then(|| {
            render_list_bullet(
                item_mark,
                item_depth,
                self.scale,
                line_height,
                font_size,
                bullet_top_offset,
                theme,
            )
        });

        let alert_badge = alert_line.map(|alert| {
            self.render_alert_badge(alert, &revealed, line_height, theme, entity)
        });

        let mut footnote_placeholder: Option<(Point<Pixels>, SharedString)> = None;
        let mut footnote_returns: Option<(Point<Pixels>, Vec<usize>)> = None;
        let mut extra_footnote_h = px(0.);
        if !mode.is_source()
            && !empty_placeholder
            && let Some(def) = syntax_live.and_then(|s| s.footnote_def_at(start))
        {
            let fn_geo = Geometry {
                bounds: Bounds::new(point(px(0.), px(0.)), size(text_width, height)),
                shape: preview_shape.clone(),
                line_height,
                selection: theme.states.sel.into(),
            };
            if def.content.is_empty()
                && self.editor.composition.is_none()
                && span.start <= def.content.start
                && def.content.start <= span.end
            {
                let pos = fn_geo
                    .position(def.content.start)
                    .unwrap_or_else(|| point(px(0.), (height - line_height).max(px(0.))));
                footnote_placeholder = Some((pos, "输入脚注描述".into()));
            }
            if span.start <= def.range.end
                && def.range.end <= span.end
                && let Some(syntax) = syntax_live
                && !syntax.footnote_def_has_continuation(&def.range)
            {
                let refs: Vec<usize> = syntax
                    .footnote_refs_for(&def.key)
                    .map(|r| r.range.start)
                    .collect();
                if !refs.is_empty() {
                    let end_pt = fn_geo
                        .position(span.end)
                        .unwrap_or_else(|| point(px(0.), (height - line_height).max(px(0.))));
                    let placeholder_reserve = if footnote_placeholder.is_some() {
                        92.0 * self.scale.text_scale
                    } else {
                        6.0 * self.scale.text_scale
                    };
                    let returns_w = refs.len() as f32 * 18.0 * self.scale.text_scale;
                    let same_line_x = f32::from(end_pt.x) + placeholder_reserve;
                    let pos = if same_line_x + returns_w <= f32::from(text_width) {
                        point(px(same_line_x), end_pt.y)
                    } else {
                        extra_footnote_h = line_height;
                        point(px(0.), end_pt.y + line_height)
                    };
                    footnote_returns = Some((pos, refs));
                }
            }
        }

        let inner = div()
            .id(("row", span.start))
            .relative()
            .when(alert_badge.is_none(), |el| el.w(text_width))
            .when(alert_badge.is_some(), |el| el.flex_1().min_w(px(1.)))
            .h(height + extra_footnote_h)
            .when(block_picture_line, |el| el.overflow_hidden())
            .text_size(font_size)
            .line_height(line_height)
            .child(bg_canvas)
            .when(!block_picture_line, |el| el.child(text_el))
            .when_some(bullet, |el, b| el.child(b))
            .when_some(footnote_placeholder, |el, (pos, label)| {
                el.child(
                    div()
                        .absolute()
                        .left(pos.x + px(4. * self.scale.text_scale))
                        .top(pos.y)
                        .h(line_height)
                        .flex()
                        .items_center()
                        .text_size(font_size)
                        .line_height(line_height)
                        .text_color(theme.text.muted)
                        .child(label),
                )
            })
            .when_some(footnote_returns, |el, (pos, refs)| {
                el.child(render_single_line_footnote_returns(
                    span.start,
                    pos,
                    refs,
                    self.scale.text_scale,
                    font_size,
                    line_height,
                    theme,
                    entity,
                ))
            })
            .child(caret_canvas);

        let stack = if mode.is_source() {
            let number = (row == rows.first(line)).then_some(line + 1);
            render_source_row(number, gutter_w, line_height, pad_top, pad_bottom, inner, theme)
        } else {
            let task_box = if draw_list_marker {
                task_info.and_then(|(_, _, _, task_range, checked)| {
                    self.render_task_checkbox(
                        task_range,
                        checked,
                        pad_top,
                        bullet_top_offset,
                        line_height,
                        theme,
                        entity,
                    )
                })
            } else {
                None
            };
            let row_body = if let Some(badge) = alert_badge {
                div()
                    .flex()
                    .items_start()
                    .w(text_width)
                    .child(div().pt(bullet_top_offset).flex_shrink_0().child(badge))
                    .child(inner)
                    .into_any_element()
            } else if let Some((pic, status)) = &revealed_block_pic
                && let Some(md) = syntax_live
            {
                let in_link = md.links_enclosing(&pic.range).next().is_some();
                let (pic_font_size, pic_line_height, icon_size) =
                    self.picture_icon_metrics(md, &pic.range);
                let alt_range = pic.alt_range(&doc.slice(pic.range.clone()));
                let icon_el = picture::render_picture_source_icon(
                    self,
                    ("pic-block-icon", pic.range.start).into(),
                    &pic.target,
                    status,
                    pic.range.start,
                    alt_range,
                    pic_font_size,
                    pic_line_height,
                    icon_size,
                    in_link,
                    theme,
                    entity,
                    measure_only,
                );
                div()
                    .flex()
                    .items_start()
                    .w(text_width)
                    .child(icon_el)
                    .child(div().flex_1().min_w_0().child(inner))
                    .into_any_element()
            } else {
                inner.into_any_element()
            };
            div()
                .relative()
                .w(text_width)
                .pt(pad_top)
                .pb(pad_bottom)
                .when_some(task_box, |el, bx| el.child(bx))
                .child(row_body)
                .into_any_element()
        };

        let row_slot: AnyElement = if !mode.is_source() && !segmented && !suppress_block_preview {
            let mut col = div().flex().flex_col().w(text_width).child(stack);
            if let Some(syntax) = syntax_live {
                col = picture::append_picture_decorations(
                    self,
                    col,
                    span.clone(),
                    &revealed,
                    text_width,
                    theme,
                    syntax,
                    entity,
                    false,
                    measure_only,
                    cx,
                );
            }
            col.into_any_element()
        } else {
            stack
        };

        let live_gutter_w = self.live_gutter_width_px();
        let live_line_number = (!mode.is_source()
            && !segmented
            && !suppress_live_line_number
            && first_row_of_line
            && live_gutter_w > 0.0)
            .then(|| {
                let caret_line = doc.line_at(selection.head.min(doc.len()));
                let active_line = editor_focused && caret_line == line;
                render_live_line_number(
                    line + 1,
                    active_line,
                    live_gutter_w,
                    gutter_inset_x,
                    pad_top + first_line_center_y,
                    self.scale,
                    theme,
                )
            });

        let line_row = div()
            .relative()
            .flex()
            .w(width)
            .when_some(live_line_number, |el, num| el.child(num))
            .child(div().w(indent).flex_shrink_0())
            .child(row_slot);
        let top_pad = if mode.is_source() && row == 0 && !segmented {
            self.typewriter_padding(self.typewriter.cached_viewport_h.get()).0 + gap_before
        } else {
            gap_before
        };
        let content = if segmented {
            div()
                .flex()
                .flex_col()
                .items_start()
                .flex_shrink_0()
                .w(width)
                .child(line_row)
        } else {
            div()
                .flex()
                .flex_col()
                .items_center()
                .w_full()
                .when(top_pad > 0., |el| el.pt(px(top_pad)))
                .child(line_row)
        };

        let content = self.attach_inline_popovers(
            content,
            &span,
            math_previews,
            syntax_live,
            &revealed,
            editor_focused,
            preview_shape,
            text_width,
            height,
            line_height,
            width,
            indent,
            pad_top,
            theme,
            entity,
        );
        let seg_metrics = SegmentMetrics {
            width: f32::from(width),
            height: f32::from(height + extra_footnote_h),
            first_sub_h: f32::from(first_sub_h),
            first_sub_extra_top: f32::from(bullet_top_offset),
            first_sub_optical_center: f32::from(first_line_center_y),
            is_multiline: first_sub_is_multiline || extra_footnote_h > px(0.),
        };
        (
            self.attach_link_tooltip(content, start, span, syntax_live, entity),
            seg_metrics,
        )
    }

    /// 渲染 GitHub Alerts 首行图标与类型徽标（供 `row.rs` 与 `inline_wrap.rs` 共用）。
    pub(super) fn render_alert_badge(
        &self,
        alert: &pumice_core::AlertSpan,
        revealed: &[Range<usize>],
        line_height: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = revealed.contains(&alert.tag);
        let (label, icon_path, color_ix) = alert_meta(alert.kind);
        let alert_color = theme.markdown.alerts[color_ix];
        let badge_font = px(self.scale.body_size() * 0.9);
        let icon_size = 14.4 * self.scale.text_scale;
        let owner = entity.clone();
        let tag_end = alert.tag.end;
        div()
            .id(("alert-badge", alert.tag.start))
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(6. * self.scale.text_scale))
            .pr(px(if expanded {
                7. * self.scale.text_scale
            } else {
                0.
            }))
            .h(line_height)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                owner.update(cx, |this, cx| {
                    this.typewriter.focus_scroll_suspended = false;
                    if this.readonly {
                        this.typewriter.preview_focus_range = Some(tag_end..tag_end);
                        cx.notify();
                        return;
                    }
                    this.clear_composition(cx);
                    this.editor.selection = pumice_core::Selection::caret(tag_end);
                    this.editor.caret_on = true;
                    this.editor.focus.focus(window);
                    cx.notify();
                });
            })
            .child(icons::icon(icon_path, icon_size, alert_color))
            .child(
                div()
                    .text_size(badge_font)
                    .line_height(line_height)
                    .font_weight(FontWeight::BOLD)
                    .text_color(alert_color)
                    .child(label),
            )
    }

    /// 实时模式「忽略连续空格与单个换行」：将多行普通正文段落合并为单一流式 `Projection` 排版，
    /// 保留硬换行与 `<br/>` 折行、首行缩进、行内公式、选区与光标定位。
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn editor_merged_paragraph(
        &self,
        first_line: usize,
        last_line: usize,
        width: Pixels,
        gutter_inset_x: f32,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let _ = cx;
        let (doc, selection) = self.editor.view();
        let start = doc.line_start(first_line);
        let end = doc.line_end(last_line);
        let span = start..end;
        let editor_focused = self.is_edit_focused(window);
        let active = selection.head >= start && selection.head <= end;
        let caret_on = self.editor.caret_on;
        let syntax_live = self.editor.view_syntax();
        let revealed = self.resolve_revealed_spans(
            first_line,
            start,
            start,
            &span,
            false,
            syntax_live,
            editor_focused,
        );
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        let first_line_text = doc.slice(start..doc.line_end(first_line));
        let first_line_indent = if self.markdown_settings.indent_first_line
            && !first_line_text.trim().is_empty()
            && !first_line_text.trim().eq_ignore_ascii_case("[toc]")
            && syntax_live.is_some_and(|s| {
                s.quote_depth(start) == 0
                    && s.item_depth_on_line(start, &first_line_text) == 0
                    && s.link_def_on_line(start, end).is_none()
                    && s.footnote_def_at(start).is_none()
                    && !s.in_footnote_def_block(start)
            }) {
            px(2.0 * self.scale.body_size())
        } else {
            px(0.)
        };
        let show_br = self.markdown_settings.show_br_tags;
        let active_caret = syntax_live.and_then(|md| {
            let reveal_ctx = self.reveal_context(md, editor_focused);
            reveal::active_caret_for_ws(&reveal_ctx, self.active_reveal_freeze(), &span)
        });
        let tab_size = self.markdown_settings.effective_code_indent_size();
        let proj_opts = ProjectionOptions {
            show_br_tags: show_br,
            collapse_whitespace: true,
            merge_soft_breaks: true,
            first_line_indent,
            active_caret,
            picture_alt_fallback: false,
            table_picture_placeholders: false,
            tab_size,
        };
        let current = self.editor.current_hit();
        let mut math_images = Vec::new();
        if let Some(md) = syntax_live {
            let em = px(self.scale.body_size());
            let start_ix = md.math.partition_point(|f| f.range.start < span.start);
            for formula in md.math[start_ix..]
                .iter()
                .take_while(|f| f.range.start < span.end)
                .filter(|f| f.kind == pumice_core::MathKind::Inline && f.range.end <= span.end)
            {
                let editing = self.editing_math(formula, editor_focused);
                let (_, result) =
                    self.fetch_inline_math(formula, em, theme.dark, !measure_only, editing);
                if !editing
                    && let Some(Ok(image)) = result
                {
                    math_images.push((formula.range.clone(), image));
                }
            }
        }
        let row_hash = {
            let mut hasher = DefaultHasher::new();
            0x7fu8.hash(&mut hasher);
            for span_r in revealed
                .iter()
                .filter(|r| r.start < span.end && r.end > span.start)
            {
                span_r.start.hash(&mut hasher);
                span_r.end.hash(&mut hasher);
            }
            for hit in hits_in_row(&self.editor.hits, span.clone()) {
                hit.start.hash(&mut hasher);
                hit.end.hash(&mut hasher);
                (current.as_ref() == Some(hit)).hash(&mut hasher);
            }
            for (range, image) in &math_images {
                range.hash(&mut hasher);
                image.image.id.hash(&mut hasher);
            }
            show_br.hash(&mut hasher);
            tab_size.hash(&mut hasher);
            f32::from(first_line_indent).to_bits().hash(&mut hasher);
            active_caret.hash(&mut hasher);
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
            width: f32::from(width).to_bits(),
            text_scale_bits: self.scale.text_scale.to_bits(),
            end: span.end,
            row_hash,
            source: false,
            in_code: false,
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
            let raw = doc.slice(span.clone());
            let row_hits: Vec<Range<usize>> = hits_in_row(&self.editor.hits, span.clone())
                .cloned()
                .collect();
            let mut projection = Projection::new_with_options(
                raw.as_str(),
                start,
                syntax_live,
                &revealed,
                marked,
                super::super::layout::RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                self.scale,
                &row_hits,
                current.as_ref(),
                proj_opts,
            );
            for (range, image) in math_images {
                let display = projection.display_range(&range);
                if !display.is_empty() {
                    projection.attach_formula(display, image);
                }
            }
            self.shape_or_cached_row(start, shape_key, Some(width), projection, window)
        };
        let line_height = shape_entry.projection.line_height;
        let font_size = shape_entry.projection.font_size;
        let height = shape_entry.layout.height(line_height);
        let first_line_center_y =
            first_visual_line_optical_center_y(&shape_entry.layout, font_size, line_height);
        let text_el = render_text_layer(&shape_entry, line_height, theme);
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
            move |_, geometry, window, _| {
                geometry.paint_code_pills(&theme, window);
                geometry.paint_bg_spans(window);
                geometry.paint_selection(selection, window);
                if !readonly
                    && active
                    && caret_on
                    && selection.range().is_empty()
                    && (focus.is_focused(window) || (preserve_caret && window.is_window_active()))
                {
                    caret_pos_writer.set(geometry.caret_geometry(selection.head));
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
                        caret.row_top,
                        caret.font_size,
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

        let live_gutter_w = self.live_gutter_width_px();
        let live_line_number = (live_gutter_w > 0.0).then(|| {
            let caret_line = doc.line_at(selection.head.min(doc.len()));
            let active_line = editor_focused && (first_line..=last_line).contains(&caret_line);
            render_live_line_number(
                first_line + 1,
                active_line,
                live_gutter_w,
                gutter_inset_x,
                first_line_center_y,
                self.scale,
                theme,
            )
        });

        let inner = div()
            .id(("merged-para", span.start))
            .relative()
            .w(width)
            .h(height)
            .text_size(font_size)
            .line_height(line_height)
            .when_some(live_line_number, |el, num| el.child(num))
            .child(bg_canvas)
            .child(text_el)
            .child(caret_canvas);

        let content = div().flex().flex_col().items_center().w_full().child(inner);
        self.attach_link_tooltip(content, start, span, syntax_live, entity)
    }

    /// 块级公式空正文时，在隐藏的闭合围栏行渲染一行可输入的空白源码行（含收起动画期间）。

    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_revealed_spans(
        &self,
        line: usize,
        start: usize,
        line_start: usize,
        span: &Range<usize>,
        empty_placeholder: bool,
        syntax_live: Option<&Markdown>,
        editor_focused: bool,
    ) -> Vec<Range<usize>> {
        let Some(syntax) = syntax_live else {
            return Vec::new();
        };
        let ctx = self.reveal_context(syntax, editor_focused);
        let freeze = self.active_reveal_freeze();
        reveal::resolve_line_reveals(&ctx, freeze, line, start, line_start, span, empty_placeholder)
    }

    pub(super) fn shape_or_cached_row(
        &self,
        start: usize,
        shape_key: ShapeKey,
        wrap_width: Option<Pixels>,
        mut projection: Projection,
        window: &Window,
    ) -> Rc<ShapeEntry> {
        let bg_spans = extract_bg_spans(&mut projection);
        let layout = if projection.needs_rich_layout() {
            RowLayout::Rich(shape_rich_row(
                &projection,
                wrap_width.unwrap_or(px(100_000.)),
                window,
            ))
        } else {
            let lines = window
                .text_system()
                .shape_text(
                    projection.display.clone(),
                    projection.font_size,
                    &projection.runs,
                    wrap_width,
                    None,
                )
                .unwrap_or_default();
            if let Some(width) = wrap_width
                && needs_safe_rewrap(&projection, &lines)
            {
                // 统一安全折行（禁则、break_all 与字形簇保护），同时更新绘制与光标命中几何。
                RowLayout::Rich(shape_rich_row(&projection, width, window))
            } else {
                RowLayout::Wrapped(lines.into_vec())
            }
        };
        let entry = Rc::new(ShapeEntry {
            key: shape_key,
            layout,
            projection,
            bg_spans,
        });
        if !shape_key.composing {
            let max_shapes = super::super::state::MAX_SHAPES_CACHE;
            let mut shapes = self.editor.shapes.borrow_mut();
            if shapes.len() >= max_shapes && !shapes.contains_key(&start) {
                let gen_id = shape_key.generation;
                let parsed_rev = shape_key.parsed_revision;
                shapes.retain(|_, e| e.key.generation == gen_id && e.key.parsed_revision == parsed_rev);
                if shapes.len() >= max_shapes {
                    shapes.clear();
                }
            }
            shapes.insert(start, entry.clone());
        }
        entry
    }

    pub(in super::super) fn fetch_inline_math(
        &self,
        formula: &pumice_core::MathSpan,
        em: Pixels,
        dark: bool,
        enqueue: bool,
        editing: bool,
    ) -> (super::super::math_render::Key, Option<Result<super::super::math_render::FormulaImage, String>>) {
        let key = self.math_key(formula, em * metrics::MATH_INLINE_SCALE, dark);
        let result = self.math.renderer.get(&key, enqueue, editing);
        (key, result)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn attach_inline_math_images(
        &self,
        projection: &mut Projection,
        syntax: Option<&Markdown>,
        span: &Range<usize>,
        revealed: &[Range<usize>],
        em: Pixels,
        dark: bool,
        measure_only: bool,
    ) {
        if !self.markdown_options.inline_math && !self.markdown_options.latex_delimiters {
            return;
        }
        let Some(md) = syntax else {
            return;
        };
        let start_ix = md.math.partition_point(|formula| formula.range.start < span.start);
        for formula in md.math[start_ix..]
            .iter()
            .take_while(|formula| formula.range.start < span.end)
            .filter(|formula| {
                formula.kind == pumice_core::MathKind::Inline
                    && formula.range.end <= span.end
                    && !revealed.contains(&formula.range)
                    && !super::super::reveal::is_inline_math_revealed(
                        &self.reveal_context(md, false),
                        self.active_reveal_freeze(),
                        formula,
                    )
            })
        {
            let (_, result) = self.fetch_inline_math(formula, em, dark, !measure_only, false);
            if let Some(Ok(image)) = result {
                let display = projection.display_range(&formula.range);
                if !display.is_empty() {
                    projection.attach_formula(display, image);
                }
            }
        }
    }
}

/// 源码模式将箭头叠在物理行最后一个空格上，分片仍按原始字节确定归属。
fn source_space_marker_offset(text: &str, line_end: usize, span: &Range<usize>) -> Option<usize> {
    if span.end != line_end || !text.ends_with("  ") || text.trim().is_empty() {
        return None;
    }
    line_end
        .checked_sub(1)
        .filter(|offset| span.contains(offset))
}

/// 从首视觉行实测 DirectWrite 字形度量计算可见正文（中西文/大写字符）的光学垂直中心偏移。
/// 结合 GPUI `paint_line` 的基线公式 `baseline = (line_height - ascent - descent) / 2 + ascent`，
/// 抵消 `Segoe UI` 与等宽数字字体的 ascent 差异，确保行号与正文/标题光学垂直居中对齐。
pub(super) fn first_visual_line_optical_center_y(
    layout: &RowLayout,
    font_size: Pixels,
    line_height: Pixels,
) -> Pixels {
    let metrics = match layout {
        RowLayout::Wrapped(lines) => lines
            .first()
            .map(|l| (px(0.), l.unwrapped_layout.ascent, l.unwrapped_layout.descent)),
        RowLayout::Rich(sublines) => sublines.first().and_then(|sub| {
            sub.chunks
                .iter()
                .find_map(|c| c.shaped.as_ref())
                .map(|s| {
                    (
                        sub.extra_top,
                        s.unwrapped_layout.ascent,
                        s.unwrapped_layout.descent,
                    )
                })
        }),
    };
    if let Some((extra_top, ascent, descent)) = metrics
        && ascent > px(0.)
    {
        let baseline = (line_height - ascent - descent) * 0.5 + ascent;
        extra_top + baseline - font_size * 0.355
    } else {
        line_height * 0.5
    }
}

/// 渲染实时模式左侧独立槽列中的单个源文件物理行号（右对齐等宽字体，光学垂直居中于 `center_y`，光标所在行提亮、不绘制背景条）。
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn render_live_line_number(
    line_number: usize,
    active: bool,
    gutter_w: f32,
    inset_x: f32,
    center_y: Pixels,
    scale: crate::ui::theme::EditorScale,
    theme: Theme,
) -> AnyElement {
    let ts = scale.text_scale.max(0.5);
    let font_size = px(11.5 * ts);
    let box_h = (font_size * 1.4).ceil();
    let color = if active {
        fade(theme.text.primary, 0.88)
    } else {
        fade(theme.text.muted, 0.56)
    };
    div()
        .absolute()
        .left(px(-inset_x - gutter_w))
        .top((center_y - box_h * 0.5).round())
        .w(px(gutter_w))
        .h(box_h)
        .flex()
        .items_center()
        .justify_end()
        .pr(px(layout::live_gutter_pad_right(scale)))
        .font_family(theme.mono())
        .text_size(font_size)
        .line_height(box_h)
        .whitespace_nowrap()
        .when(active, |el| el.font_weight(FontWeight::MEDIUM))
        .text_color(color)
        .child(line_number.to_string())
        .into_any_element()
}

fn render_source_row(
    number: Option<usize>,
    gutter_w: Pixels,
    line_height: Pixels,
    pad_top: Pixels,
    pad_bottom: Pixels,
    inner: Stateful<Div>,
    theme: Theme,
) -> AnyElement {
    let gutter = div()
        .w(gutter_w)
        .h(line_height)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_end()
        .pr(px(12.))
        .text_size(px(11.5))
        .line_height(line_height)
        .whitespace_nowrap()
        .font_family(theme.mono())
        .text_color(fade(theme.text.muted, 0.85))
        .when_some(number, |el, num| el.child(num.to_string()));
    div()
        .flex()
        .items_start()
        .w_full()
        .pt(pad_top)
        .pb(pad_bottom)
        .child(gutter)
        .child(inner)
        .into_any_element()
}


/// 分片边界由右侧文本接管，显示行末尾仍可在最后一个文本分片显示光标。
fn segment_owns_caret(span: &Range<usize>, row_end: usize, head: usize) -> bool {
    span.contains(&head) || head == span.end && head == row_end
}

#[cfg(test)]
mod tests {
    use super::{segment_owns_caret, source_space_marker_offset};

    #[test]
    fn source_space_marker_uses_only_the_last_real_space() {
        let start = 10;
        for (text, show_marker) in [
            ("汉字  ", true),
            ("**汉字**   ", true),
            ("汉字 ", false),
            ("汉字\t", false),
            ("   ", false),
        ] {
            let end = start + text.len();
            let expected = show_marker.then_some(end - 1);
            assert_eq!(source_space_marker_offset(text, end, &(start..end)), expected);
            // 超长行分片正好从最后一个空格开始时，仍只在该分片绘制一次。
            assert_eq!(source_space_marker_offset(text, end, &(end - 1..end)), expected);
            assert_eq!(source_space_marker_offset(text, end, &(start..end - 1)), None);
        }
    }

    #[test]
    fn inline_picture_segments_have_one_caret_at_each_boundary() {
        let segments = [0..4, 4..12, 12..18];
        for (head, owner) in [(4, 1), (12, 2), (18, 2)] {
            let owners: Vec<_> = segments.iter().enumerate()
                .filter(|(_, span)| segment_owns_caret(span, 18, head))
                .map(|(index, _)| index)
                .collect();
            assert_eq!(owners, [owner]);
        }
    }

}
