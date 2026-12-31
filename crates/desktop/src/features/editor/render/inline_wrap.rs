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
    EditorView, alert_meta, layout,
    picture,
    picture_wrap::{CachedPictureWrap, PictureWrap, PictureWrapBuilder, PictureWrapKey},
    projection::{Projection, ProjectionOptions, shape_unwrapped_line},
    reveal,
};
use crate::ui::theme::Theme;

/// 行内混排流中单个弹性子项的度量，用于计算首视觉行的垂直居中与标记对齐。
#[derive(Clone, Copy, Debug)]
struct FlowItemMetrics {
    width: f32,
    height: f32,
    /// 文本分片首视觉行 `(sub_h, extra_top, optical_center, is_multiline)`；非文本项（图标/图片/徽标）为 `None`。
    text: Option<(f32, f32, f32, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FirstRowAlignment {
    marker_top_offset: f32,
    line_number_center_y: f32,
}

/// 按 `flex().flex_wrap().items_center()` 规则扫描第一视觉行，计算列表标记顶部偏移与实时行号光学中心：
/// - 若首行含多行文本分片，直接对齐其首视觉行（不被后续换行拉偏）；
/// - 否则取首行最大高度做垂直居中，并叠加文本分片首行公式/Ruby 的 `extra_top`。
fn compute_first_row_alignment(
    items: &[FlowItemMetrics],
    flow_width: f32,
    base_font_size: f32,
    base_line_height: f32,
) -> FirstRowAlignment {
    let mut used_w = 0.0_f32;
    let mut row1_h = base_line_height;
    let mut first_text: Option<(f32, f32, f32)> = None;
    for item in items {
        if used_w > 0.0 && used_w + item.width > flow_width + 0.5 {
            break;
        }
        used_w += item.width;
        if let Some((sub_h, extra_top, optical_center, is_multiline)) = item.text {
            if is_multiline {
                return FirstRowAlignment {
                    marker_top_offset: extra_top,
                    line_number_center_y: optical_center,
                };
            }
            if first_text.is_none() {
                first_text = Some((sub_h, extra_top, optical_center));
            }
        }
        row1_h = row1_h.max(item.height);
    }
    if let Some((sub_h, extra_top, optical_center)) = first_text {
        let sub_top = ((row1_h - sub_h) * 0.5).max(0.0);
        FirstRowAlignment {
            marker_top_offset: sub_top + extra_top,
            line_number_center_y: sub_top + optical_center,
        }
    } else {
        FirstRowAlignment {
            marker_top_offset: ((row1_h - base_line_height) * 0.5).max(0.0),
            line_number_center_y: row1_h * 0.5 + base_font_size * 0.06,
        }
    }
}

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
            let mut flow_items: Vec<FlowItemMetrics> = Vec::new();
            let mut mixed = false;
            let (base_font_size, base_line_height) = md
                .styles_in(line_start..line_end)
                .find_map(|style| match style.style {
                    MarkdownStyle::Heading(level) => Some(self.scale.heading(level)),
                    _ => None,
                })
                .unwrap_or_else(|| (self.scale.body_size(), self.scale.body_line()));
            let has_inline_pic = md.pictures_in(r.clone()).any(|p| !p.block);
            if has_inline_pic
                && let Some(alert) = md
                    .alert_on_line(line_start, line_end)
                    .filter(|a| a.tag.start >= r.start && a.tag.end <= r.end)
            {
                let revealed_for_alert = span.picture_wrap.map_or_else(
                    || {
                        self.resolve_revealed_spans(
                            line,
                            r.start,
                            line_start,
                            r,
                            false,
                            Some(md),
                            editor_focused,
                        )
                    },
                    |wrap| wrap.revealed.clone(),
                );
                let (label, _, color_ix) = alert_meta(alert.kind);
                let badge_font = px(self.scale.body_size() * 0.9);
                let icon_size = 14.4 * self.scale.text_scale;
                let expanded = revealed_for_alert.contains(&alert.tag);
                let mut badge_font_spec = font(theme.font());
                badge_font_spec.weight = FontWeight::BOLD;
                let label_w = f32::from(
                    shape_unwrapped_line(
                        window.text_system(),
                        label.into(),
                        badge_font,
                        &[TextRun {
                            len: label.len(),
                            font: badge_font_spec,
                            color: theme.markdown.alerts[color_ix].into(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }],
                    )
                    .width(),
                );
                let badge_w = icon_size
                    + 6.0 * self.scale.text_scale
                    + label_w
                    + if expanded {
                        7.0 * self.scale.text_scale
                    } else {
                        0.0
                    };
                flow_items.push(FlowItemMetrics {
                    width: badge_w,
                    height: base_line_height,
                    text: None,
                });
                flow = flow.child(self.render_alert_badge(
                    alert,
                    &revealed_for_alert,
                    px(base_line_height),
                    theme,
                    entity,
                ));
            }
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
                    let (seg_el, seg_m) = self.render_segment_measured(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(cursor..picture_span.start),
                    );
                    flow_items.push(FlowItemMetrics {
                        width: seg_m.width,
                        height: seg_m.height,
                        text: Some((
                            seg_m.first_sub_h,
                            seg_m.first_sub_extra_top,
                            seg_m.first_sub_optical_center,
                            seg_m.is_multiline,
                        )),
                    });
                    flow = flow.child(seg_el);
                }
                if is_revealed && r.contains(&pic.range.start) {
                    // 对标 Typora：展开态与未就绪（加载中/失败）行内图片在语法前保留图标，在链接内随链接着色并加下划线。
                    let in_link = md.links_enclosing(&pic.range).next().is_some();
                    let (font_size, line_height, icon_size) =
                        self.picture_icon_metrics(md, &pic.range);
                    let start = pic.range.start;
                    let alt_range = pic.alt_range(&doc.slice(pic.range.clone()));
                    flow_items.push(FlowItemMetrics {
                        width: icon_size + 2.0,
                        height: line_height,
                        text: None,
                    });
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
                    let (seg_el, seg_m) = self.render_segment_measured(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(picture_span.clone()),
                    );
                    flow_items.push(FlowItemMetrics {
                        width: seg_m.width,
                        height: seg_m.height,
                        text: Some((
                            seg_m.first_sub_h,
                            seg_m.first_sub_extra_top,
                            seg_m.first_sub_optical_center,
                            seg_m.is_multiline,
                        )),
                    });
                    flow = flow.child(seg_el);
                }
                if !source_only
                    && picture::preview_belongs_to_span(&pic.range, &r, is_revealed)
                {
                    let (pic_w, pic_h) = layout::picture_box_sized(
                        status.ready_size(),
                        pic.sizing,
                        flow_w_px,
                        layout::PICTURE_BLOCK_MAX_H,
                        true,
                        self.scale.zoom_scale,
                    );
                    flow_items.push(FlowItemMetrics {
                        width: pic_w + if is_revealed { 2.0 } else { 0.0 },
                        height: pic_h + picture::INLINE_PREVIEW_PAD_Y * 2.0,
                        text: None,
                    });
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
                    let (seg_el, seg_m) = self.render_segment_measured(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(cursor..r.end),
                    );
                    flow_items.push(FlowItemMetrics {
                        width: seg_m.width,
                        height: seg_m.height,
                        text: Some((
                            seg_m.first_sub_h,
                            seg_m.first_sub_extra_top,
                            seg_m.first_sub_optical_center,
                            seg_m.is_multiline,
                        )),
                    });
                    flow = flow.child(seg_el);
                }
                let align = compute_first_row_alignment(
                    &flow_items,
                    flow_w_px,
                    base_font_size,
                    base_line_height,
                );
                let marker_el: Option<AnyElement> = if effective_depth > 0 {
                    let base_lh = px(base_line_height);
                    let base_sz = px(base_font_size);
                    let top_offset = px(align.marker_top_offset);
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
                            top_offset,
                            base_lh,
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
                                    base_lh,
                                    base_sz,
                                    top_offset,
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
                        render_live_line_number(
                            line + 1,
                            active_line,
                            live_gutter_w,
                            span.gutter_inset_x,
                            px(align.line_number_center_y),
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

#[cfg(test)]
mod tests {
    use super::{FirstRowAlignment, FlowItemMetrics, compute_first_row_alignment};

    #[test]
    fn first_row_alignment_centers_marker_with_text_and_tall_inline_image() {
        // 1. 图 1 场景：短文本（24px 高）+ 48px 图片（加上下各 2px 内边距共 52px），同处第一视觉行。
        let items = [
            FlowItemMetrics {
                width: 240.0,
                height: 24.0,
                text: Some((24.0, 0.0, 13.0, false)),
            },
            FlowItemMetrics {
                width: 120.0,
                height: 52.0,
                text: None,
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&items, 600.0, 15.0, 24.0),
            FirstRowAlignment {
                marker_top_offset: 14.0,
                line_number_center_y: 27.0,
            }
        );

        // 2. 小图片（总高 ≤ 行高）不产生额外偏移。
        let small = [
            FlowItemMetrics {
                width: 100.0,
                height: 24.0,
                text: Some((24.0, 0.0, 13.0, false)),
            },
            FlowItemMetrics {
                width: 20.0,
                height: 20.0,
                text: None,
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&small, 600.0, 15.0, 24.0),
            FirstRowAlignment {
                marker_top_offset: 0.0,
                line_number_center_y: 13.0,
            }
        );

        // 3. 图片在前 + 短文本，与文字在前结果对称。
        let img_first = [
            FlowItemMetrics {
                width: 80.0,
                height: 52.0,
                text: None,
            },
            FlowItemMetrics {
                width: 60.0,
                height: 24.0,
                text: Some((24.0, 0.0, 13.0, false)),
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&img_first, 600.0, 15.0, 24.0),
            FirstRowAlignment {
                marker_top_offset: 14.0,
                line_number_center_y: 27.0,
            }
        );

        // 4. 图片在前 + 多行长文折到第二行：首行仅含图片，标记居中于图片。
        let img_then_wrap = [
            FlowItemMetrics {
                width: 80.0,
                height: 52.0,
                text: None,
            },
            FlowItemMetrics {
                width: 300.0,
                height: 48.0,
                text: Some((24.0, 0.0, 13.0, true)),
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&img_then_wrap, 300.0, 15.0, 24.0),
            FirstRowAlignment {
                marker_top_offset: 14.0,
                line_number_center_y: 26.9,
            }
        );

        // 5. 多行文本分片在前：绝不按整段多行总高居中，而是对齐首视觉行。
        let multiline_text = [
            FlowItemMetrics {
                width: 400.0,
                height: 48.0,
                text: Some((24.0, 2.0, 15.0, true)),
            },
            FlowItemMetrics {
                width: 120.0,
                height: 52.0,
                text: None,
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&multiline_text, 400.0, 15.0, 24.0),
            FirstRowAlignment {
                marker_top_offset: 2.0,
                line_number_center_y: 15.0,
            }
        );

        // 6. 展开态行内图预览折到第二行：第一行仅含图标 + 源码文本，偏移保持 0。
        let revealed_wrapped = [
            FlowItemMetrics {
                width: 16.0,
                height: 24.0,
                text: None,
            },
            FlowItemMetrics {
                width: 220.0,
                height: 24.0,
                text: Some((24.0, 0.0, 13.0, false)),
            },
            FlowItemMetrics {
                width: 120.0,
                height: 52.0,
                text: None,
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&revealed_wrapped, 260.0, 15.0, 24.0),
            FirstRowAlignment {
                marker_top_offset: 0.0,
                line_number_center_y: 13.0,
            }
        );

        // 7. 文本 + 高公式（extra_top = 10, extra_bottom = 4, sub_h = 38）+ 图片（36px 与 52px）。
        let formula_taller = [
            FlowItemMetrics {
                width: 180.0,
                height: 38.0,
                text: Some((38.0, 10.0, 23.0, false)),
            },
            FlowItemMetrics {
                width: 80.0,
                height: 36.0,
                text: None,
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&formula_taller, 600.0, 15.0, 24.0),
            FirstRowAlignment {
                marker_top_offset: 10.0,
                line_number_center_y: 23.0,
            }
        );
        let img_taller_than_formula = [
            FlowItemMetrics {
                width: 180.0,
                height: 38.0,
                text: Some((38.0, 10.0, 23.0, false)),
            },
            FlowItemMetrics {
                width: 80.0,
                height: 52.0,
                text: None,
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&img_taller_than_formula, 600.0, 15.0, 24.0),
            FirstRowAlignment {
                marker_top_offset: 17.0,
                line_number_center_y: 30.0,
            }
        );

        // 8. 列表内标题（base_line_height = 36）+ 52px 图片。
        let heading_item = [
            FlowItemMetrics {
                width: 160.0,
                height: 36.0,
                text: Some((36.0, 0.0, 19.0, false)),
            },
            FlowItemMetrics {
                width: 80.0,
                height: 52.0,
                text: None,
            },
        ];
        assert_eq!(
            compute_first_row_alignment(&heading_item, 600.0, 28.0, 36.0),
            FirstRowAlignment {
                marker_top_offset: 8.0,
                line_number_center_y: 27.0,
            }
        );
    }
}
