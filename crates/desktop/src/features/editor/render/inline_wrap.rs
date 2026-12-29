//! 含行内展开图片时的混合行分片渲染与视觉换行预规划。

use std::{ops::Range, rc::Rc};

use gpui::{prelude::*, *};
use pumice_core::{Markdown, Style as MarkdownStyle};

use super::{
    EditorRowSpan,
    list_marks::{render_list_bullet, resolve_live_list_alignment},
    render_live_line_number,
};
use super::super::{
    EditorView, layout,
    picture,
    picture_wrap::{CachedPictureWrap, PictureWrap, PictureWrapBuilder, PictureWrapKey},
    projection::{Projection, ProjectionOptions},
    reveal,
};
use crate::ui::theme::Theme;

impl EditorView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_editor_row_span(
        &self,
        span: &EditorRowSpan<'_>,
        width: Pixels,
        consumed_list_depth: usize,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let (doc, _) = self.editor.view();
        let line = span.line;
        let r = &span.range;
        if !self.editor.source
            && let Some(md) = self.editor.view_syntax()
        {
            let editor_focused = self.is_edit_focused(window);
            let reveal_ctx = self.reveal_context(md, editor_focused);
            let reveal_freeze = self.active_reveal_freeze();
            let line_start = doc.line_start(line);
            let line_end = doc.line_end(line);
            let line_text = span.line_text;
            let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
            let (item_depth, _) = resolve_live_list_alignment(
                doc,
                md,
                line,
                line_text,
                line_start,
                line_end,
                self.editor.soft_break_line == Some(line),
                marked,
            );
            let effective_depth = item_depth.saturating_sub(consumed_list_depth);
            let (indent_px, flow_w_px) =
                layout::list_slot_widths(f32::from(width), effective_depth, self.scale);
            let indent = px(indent_px);
            let flow_width = px(flow_w_px);
            let seg_consumed = consumed_list_depth.max(item_depth);

            let mut cursor = r.start;
            let mut flow = div().flex().flex_wrap().items_center().w(flow_width);
            let mut mixed = false;
            for pic in md.pictures_in(r.clone()).filter(|p| !p.block) {
                let status = picture::peek_picture_status(self, &pic.target, cx);
                let source_only = status.is_source_only();
                let is_revealed = source_only
                    || span.picture_wrap.map_or_else(
                        || reveal::is_picture_revealed(&reveal_ctx, reveal_freeze, pic),
                        |wrap| wrap.revealed.contains(&pic.range),
                    );
                let picture_span = r.start.max(pic.range.start)..r.end.min(pic.range.end);
                mixed = true;
                if cursor < picture_span.start {
                    flow = flow.child(self.render_segment(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(cursor..picture_span.start),
                    ));
                }
                if is_revealed && r.contains(&pic.range.start) {
                    // 对标 Typora：展开态与未就绪（加载中/失败）行内图片在语法前保留图标，在链接内随链接着色并加下划线。
                    let in_link = md.links_enclosing(&pic.range).next().is_some();
                    let (font_size, line_height, icon_size) =
                        self.picture_icon_metrics(md, &pic.range);
                    let start = pic.range.start;
                    let alt_range = pic.alt_range(&doc.slice(pic.range.clone()));
                    flow = flow.child(picture::render_picture_source_icon(
                        self,
                        ("pic-icon", start).into(),
                        &pic.target,
                        &status,
                        start,
                        alt_range,
                        font_size,
                        line_height,
                        icon_size,
                        in_link,
                        theme,
                        entity,
                        measure_only,
                    ));
                }
                if is_revealed {
                    flow = flow.child(self.render_segment(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(picture_span.clone()),
                    ));
                }
                if !source_only
                    && picture::preview_belongs_to_span(&pic.range, &r, is_revealed)
                {
                    let frame = picture::append_picture_decorations(
                        self,
                        div().flex_shrink_0().when(is_revealed, |el| el.pl(px(2.))),
                        picture_span.clone(),
                        if is_revealed { std::slice::from_ref(&pic.range) } else { &[] },
                        flow_width,
                        theme,
                        md,
                        entity,
                        true,
                        measure_only,
                        cx,
                    );
                    flow = flow.child(frame);
                }
                cursor = picture_span.end;
            }
            if mixed {
                if cursor < r.end {
                    flow = flow.child(self.render_segment(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(cursor..r.end),
                    ));
                }
                let marker_el: Option<AnyElement> = if effective_depth > 0 {
                    let body_line = px(self.scale.body_line());
                    let body_size = px(self.scale.body_size());
                    let task_idx = md.tasks.partition_point(|t| t.range.end <= line_start);
                    if let Some(task) = md
                        .tasks
                        .get(task_idx)
                        .filter(|t| t.range.start >= r.start && t.range.start < r.end)
                    {
                        self.render_task_checkbox(
                            task.range.clone(),
                            task.checked,
                            px(0.),
                            px(0.),
                            body_line,
                            theme,
                            entity,
                        )
                    } else {
                        md.item_mark_on_line(line_start, line_text)
                            .filter(|m| m.marker.start >= r.start && m.marker.start < r.end)
                            .map(|mark| {
                                render_list_bullet(
                                    Some(mark),
                                    item_depth,
                                    self.scale,
                                    body_line,
                                    body_size,
                                    px(0.),
                                    theme,
                                )
                                .into_any_element()
                            })
                    }
                } else {
                    None
                };
                let live_gutter_w = self.live_gutter_width_px();
                let live_line_number = (!span.suppress_live_line_number
                    && r.start == line_start
                    && live_gutter_w > 0.0)
                    .then(|| {
                        let (_, selection) = self.editor.view();
                        let caret_line = doc.line_at(selection.head.min(doc.len()));
                        let active_line = editor_focused && caret_line == line;
                        let center_y =
                            px(self.scale.body_line() * 0.5 + self.scale.body_size() * 0.06);
                        render_live_line_number(
                            line + 1,
                            active_line,
                            live_gutter_w,
                            span.gutter_inset_x,
                            center_y,
                            self.scale,
                            theme,
                        )
                    });
                if indent > px(0.) || marker_el.is_some() || live_line_number.is_some() {
                    return div()
                        .relative()
                        .flex()
                        .w(width)
                        .when_some(live_line_number, |el, num| el.child(num))
                        .child(div().w(indent).flex_shrink_0())
                        .child(
                            div()
                                .relative()
                                .w(flow_width)
                                .when_some(marker_el, |el, m| el.child(m))
                                .child(flow),
                        )
                        .into_any_element();
                }
                return flow.into_any_element();
            }
        }
        self.render_segment(
            span,
            width,
            consumed_list_depth,
            theme,
            entity,
            measure_only,
            window,
            cx,
            None,
        )
    }

    pub(super) fn picture_icon_metrics(&self, md: &Markdown, range: &Range<usize>) -> (f32, f32, f32) {
        let (font_size, line_height) = md
            .styles_in(range.clone())
            .find_map(|style| match style.style {
                MarkdownStyle::Heading(level) => Some(self.scale.heading(level)),
                _ => None,
            })
            .unwrap_or_else(|| (self.scale.body_size(), self.scale.body_line()));
        (font_size, line_height, (font_size * 0.95).round())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn picture_wrap_plan(
        &self,
        line: usize,
        range: Range<usize>,
        width: Pixels,
        consumed_list_depth: usize,
        force_reveal_picture: Option<usize>,
        md: &Markdown,
        theme: Theme,
        window: &Window,
        cx: &App,
    ) -> Option<CachedPictureWrap> {
        let mut pictures = md.pictures_in(range.clone()).peekable();
        pictures.peek()?;
        let focused = self.is_edit_focused(window);
        let ctx = self.reveal_context(md, focused);
        let freeze = self.active_reveal_freeze();
        let pictures: Vec<_> = pictures
            .map(|pic| {
                let status = picture::peek_picture_status(self, &pic.target, cx);
                let source_only = status.is_source_only();
                let expanded = source_only
                    || force_reveal_picture == Some(pic.range.start)
                    || reveal::is_picture_revealed(&ctx, freeze, pic);
                (pic, expanded, source_only)
            })
            .collect();
        if !pictures.iter().any(|(_, expanded, _)| *expanded) {
            return None;
        }
        let (doc, _) = self.editor.view();
        let mut revealed = self.resolve_revealed_spans(
            line,
            range.start,
            range.start,
            &range,
            false,
            Some(md),
            focused,
        );
        for (pic, expanded, _) in &pictures {
            if *expanded && !revealed.contains(&pic.range) {
                revealed.push(pic.range.clone());
            }
        }
        if let Some(forced_pic) = force_reveal_picture
            && let Some((pic, _, _)) = pictures.iter().find(|(p, _, _)| p.range.start == forced_pic)
            && !revealed.contains(&pic.range)
        {
            revealed.push(pic.range.clone());
        }
        let collapse_whitespace = self.markdown_settings.ignore_line_break;
        let whitespace_caret = collapse_whitespace
            .then(|| reveal::active_caret_for_ws(&ctx, freeze, &range))
            .flatten()
            .filter(|&caret| {
                // 光标在图片源码内移动时不改变外部连续空格的投影。
                let bytes = doc.rope();
                let from = caret.saturating_sub(2).max(range.start);
                let to = caret.saturating_add(2).min(range.end);
                (from..to.saturating_sub(1))
                    .any(|at| bytes.byte(at) == b' ' && bytes.byte(at + 1) == b' ')
                    && !pictures
                        .iter()
                        .any(|(pic, expanded, _)| *expanded && pic.range.contains(&caret))
            });
        let key = PictureWrapKey {
            generation: self.editor.generation,
            revision: doc.revision(),
            parsed_revision: self.editor.parsed_revision,
            parsed_generation: self.editor.parsed_generation,
            width: f32::from(width).to_bits(),
            text_scale: self.scale.text_scale.to_bits(),
            zoom_scale: self.scale.zoom_scale.to_bits(),
            list_depth: consumed_list_depth,
            collapse_whitespace,
            show_br_tags: self.markdown_settings.show_br_tags,
            revealed,
            whitespace_caret,
        };
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        if marked.is_none()
            && let Some(plan) = self
                .editor
                .picture_wraps
                .borrow()
                .get(&range.start)
                .filter(|cached| cached.key == key)
        {
            return Some(plan.clone());
        }

        let text = doc.slice(range.clone());
        let (item_depth, indent_hide) = resolve_live_list_alignment(
            doc,
            md,
            line,
            &text,
            range.start,
            range.end,
            self.editor.soft_break_line == Some(line),
            marked,
        );
        let (_, flow_width) = layout::list_slot_widths(
            f32::from(width),
            item_depth.saturating_sub(consumed_list_depth),
            self.scale,
        );
        let flow_width = px(flow_width);
        let mut builder = PictureWrapBuilder::new(range.start, flow_width);
        let task_index = md
            .tasks
            .partition_point(|task| task.range.end <= range.start);
        let task_hide = md
            .tasks
            .get(task_index)
            .filter(|task| range.contains(&task.range.start))
            .map(|task| {
                let start = md
                    .styles_in(range.start..task.range.start)
                    .find_map(|style| {
                        matches!(style.style, MarkdownStyle::Bullet).then_some(style.range.start)
                    })
                    .unwrap_or(task.range.start);
                let space = text
                    .as_bytes()
                    .get(task.range.end - range.start)
                    .is_some_and(|byte| matches!(byte, b' ' | b'\t'));
                start..task.range.end + usize::from(space)
            });
        let add_text = |builder: &mut PictureWrapBuilder,
                        span: Range<usize>,
                        picture_source: bool,
                        leading: Pixels| {
            let mut from = span.start;
            while from < span.end {
                // 单次字形测量有界，未排满的行把剩余宽度留给下一个分片。
                let limit = (from + pumice_core::ROW_CHUNK_BYTES).min(span.end);
                let to = if limit == span.end {
                    limit
                } else {
                    doc.grapheme(doc.floor_boundary(limit - 1), true)
                        .min(span.end)
                };
                let raw = &text[from - range.start..to - range.start];
                let projection = Projection::new_with_options(
                    raw,
                    from,
                    Some(md),
                    &key.revealed,
                    marked,
                    self.editor.mode(),
                    false,
                    &[],
                    task_hide.as_ref(),
                    indent_hide.as_ref(),
                    None,
                    &theme,
                    self.scale,
                    &[],
                    None,
                    ProjectionOptions {
                        show_br_tags: key.show_br_tags,
                        collapse_whitespace,
                        active_caret: whitespace_caret,
                        tab_size: self.markdown_settings.effective_code_indent_size(),
                        ..ProjectionOptions::default()
                    },
                );
                let leading = if from == span.start { leading } else { px(0.) };
                builder.add_projection(doc, &projection, !picture_source, leading, window);
                from = to;
            }
        };

        let mut cursor = range.start;
        for (pic, expanded, source_only) in pictures {
            let start = pic.range.start.max(cursor);
            let end = pic.range.end.min(range.end);
            add_text(&mut builder, cursor..start, false, px(0.));
            if expanded {
                let icon = if !pic.block && start == pic.range.start {
                    px(self.picture_icon_metrics(md, &pic.range).2 + 2.)
                } else {
                    px(0.)
                };
                add_text(&mut builder, start..end, true, icon);
            }
            if !pic.block
                && !source_only
                && picture::preview_belongs_to_span(&pic.range, &range, expanded)
            {
                let (width, _, _) = picture::render_embedded_picture(
                    self,
                    pic.range.start,
                    &pic.target,
                    &pic.alt,
                    pic.sizing,
                    f32::from(flow_width),
                    layout::PICTURE_MAX_H,
                    true,
                    theme,
                    true,
                    cx,
                );
                builder.add_preview(px(width + if expanded { 2. } else { 0. }));
            }
            cursor = end;
        }
        add_text(&mut builder, cursor..range.end, false, px(0.));
        let plan = Rc::new(PictureWrap {
            key,
            text,
            breaks: builder.finish(range.end),
        });
        if marked.is_none() {
            let mut cache = self.editor.picture_wraps.borrow_mut();
            if cache.len() >= 32 {
                cache.clear();
            }
            cache.insert(range.start, plan.clone());
        }
        Some(plan)
    }

}
