//! 编辑器宿主接口实现：PictureHost、CodeBlockHost 与 TableHost。

use std::{ops::Range, path::Path};

use gpui::*;
use pumice_core::{Markdown, Selection};
use pumice_storage::{ResolvedPicture, resolve_picture_source};

use super::{
    EditorView,
    code_block::{CodeBlockHost, CodeBlockState},
    context, geometry, layout,
    picture::{EditorImageCache, PictureHost},
    projection::{self, Projection},
    render, reveal, state,
};
use crate::features::table::{self, TableHost, TableState};
use crate::ui::theme::{EditorScale, Theme};
impl PictureHost for EditorView {
    fn resolve_picture(&self, target: &str) -> Option<ResolvedPicture> {
        let yaml = self
            .editor
            .analysis()
            .and_then(|md| md.front_matter_body())
            .map(|body| self.editor.doc.slice(body));
        resolve_picture_source(
            self.doc_path.as_deref(),
            yaml.as_deref(),
            &self.pending_pictures,
            target,
        )
    }

    fn image_cache(&self) -> &Entity<EditorImageCache> {
        &self.picture.image_cache
    }

    fn picture_size(&self, path: &Path) -> Option<(u32, u32)> {
        if let Some(size) = self.picture.sizes.borrow().get(path).copied() {
            return size;
        }
        if self.picture.probing.borrow_mut().insert(path.to_path_buf()) {
            self.picture.pending_probes
                .borrow_mut()
                .push(path.to_path_buf());
        }
        None
    }

    fn slice_doc(&self, range: Range<usize>) -> String {
        self.editor.view().0.slice(range)
    }

    fn zoom_scale(&self) -> f32 {
        self.scale.zoom_scale
    }

    fn record_picture_box(&self, start: usize, w: f32, h: f32) {
        let mut boxes = self.picture.boxes.borrow_mut();
        if let Some((prev_w, prev_h)) = boxes.insert(start, (w, h))
            && ((prev_w - w).abs() > 0.5 || (prev_h - h).abs() > 0.5)
        {
            let mut relayouts = self.picture.pending_relayouts.borrow_mut();
            if !relayouts.contains(&start) {
                relayouts.push(start);
            }
        }
    }

    fn record_picture_preview_bounds(
        &self,
        start: usize,
        bounds: super::picture::PicturePreviewBounds,
    ) {
        self.picture.preview_bounds.borrow_mut().insert(start, bounds);
    }

    fn select_picture(
        &mut self,
        start: usize,
        alt_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        // 图片预览和图标自行处理点击，需要结束旧拖选并激活正文选区。
        self.end_text_drag();
        let was_revealed = !self.editor.source && self.active_picture_start(true) == Some(start);
        self.typewriter.focus_scroll_suspended = false;
        self.editor.preferred_x.set(None);
        self.editor.caret_on = true;
        self.picture.dismissed = None;
        self.picture.collapse_anchor = None;
        self.picture.deferred_caret_reveal = None;
        self.picture.select_explicitly(start);
        let range = alt_range.unwrap_or(start..start);
        self.editor.selection = Selection {
            anchor: range.start,
            head: range.end,
        };
        self.editor.focus.focus(window);
        if !self.editor.source && !was_revealed {
            // 首次点击展开：当帧建立 220ms 展开补间，并在首帧测量后按需平滑滚入源码与光标（Q6/Q7）。
            self.sync_source_reveals_for(super::source_reveal::RevealKind::Picture, Some(start));
            self.picture.pending_expand_reveal = Some(start);
        }
        cx.notify();
    }

    fn open_picture_context_menu(
        &mut self,
        start: usize,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_editor_right_click(
            pos,
            Some(context::ExplicitRightClickTarget::Picture(start)),
            window,
            cx,
        );
    }
}

impl CodeBlockHost for EditorView {
    fn code_block_state(&self) -> &CodeBlockState {
        &self.code_block
    }

    fn code_block_state_mut(&mut self) -> &mut CodeBlockState {
        &mut self.code_block
    }

    fn doc_len(&self) -> usize {
        self.editor.doc.len()
    }

    fn slice_doc(&self, range: Range<usize>) -> String {
        self.editor.doc.slice(range)
    }

    fn selection_head(&self) -> usize {
        self.editor.selection.head
    }

    fn code_block_content_start(&self, block_start: usize) -> Option<usize> {
        self.editor
            .analysis()
            .and_then(|s| s.code_blocks.iter().find(|b| b.range.start == block_start))
            .map(|b| b.content.start)
    }

    fn replace_with_selection(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        self.replace_with_selection(range, text, selection, cx);
    }

    fn update_code_block_language(&mut self, block_start: usize, lang: Option<String>) {
        if let Some(ref l) = lang
            && !l.trim().is_empty()
        {
            self.code_scroll.last_lang = Some(l.trim().to_owned());
        }
        if let Some(block) = self
            .editor
            .parsed
            .code_blocks
            .iter_mut()
            .find(|b| b.range.start == block_start)
        {
            block.language = lang;
        }
    }

    fn leave_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        table::grid_leave(self, window, cx);
    }

    fn clear_composition(&mut self, cx: &mut Context<Self>) {
        self.clear_composition(cx);
    }

    fn focus_editor(&self, window: &mut Window) {
        self.editor.focus.focus(window);
    }

    fn is_readonly(&self) -> bool {
        self.readonly
    }
}

impl TableHost for EditorView {
    type RichCellProjection = Projection;

    fn table_state(&self) -> &TableState {
        &self.table
    }

    fn table_state_mut(&mut self) -> &mut TableState {
        &mut self.table
    }

    fn editor_source(&self) -> bool {
        self.editor.source
    }

    fn editor_scale(&self) -> EditorScale {
        self.scale
    }

    fn overlay_blocked(&self) -> bool {
        self.overlay_blocked
    }

    fn is_readonly(&self) -> bool {
        self.readonly
    }

    fn is_text_dragging(&self) -> bool {
        !matches!(self.editor.text_drag, state::TextDrag::Idle)
    }

    fn render_epoch(&self) -> u64 {
        self.render_epoch
    }

    fn focus_readonly_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.typewriter.focus_scroll_suspended = false;
        self.typewriter.preview_focus_range = Some(range);
        cx.notify();
    }

    fn is_editor_focused(&self, window: &Window) -> bool {
        self.is_edit_focused(window)
    }

    fn caret_visible(&self) -> bool {
        !self.readonly && self.editor.caret_on
    }

    fn doc_len(&self) -> usize {
        self.editor.doc.len()
    }

    fn doc_slice(&self, range: Range<usize>) -> String {
        self.editor.view().0.slice(range)
    }

    fn doc_grapheme_step(&self, offset: usize, forward: bool) -> usize {
        self.editor.view().0.grapheme(offset, forward)
    }

    fn view_syntax(&self) -> Option<&Markdown> {
        self.editor.view_syntax()
    }

    fn doc_selection(&self) -> Selection {
        self.editor.view().1
    }

    fn collapsed_gap_before(&self, row: usize) -> f32 {
        let (doc, _) = self.editor.view();
        let line = self.editor.view_rows().range(doc, row).0;
        let block_metrics = self.scale.block_metrics();
        layout::collapsed_gap_before_with(self.editor.view_syntax(), doc, line, &block_metrics)
    }

    fn replace_table(&mut self, range: Range<usize>, encoded: &str, cx: &mut Context<Self>) {
        self.replace_table(range, encoded, cx);
    }

    fn replace_cell_span(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        self.replace_cell_span(range, text, selection, cx);
    }

    fn delete_table_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.replace(range, "", cx);
    }

    fn set_caret(&mut self, offset: usize) {
        self.editor.selection = Selection::caret(offset);
    }

    fn set_selection(&mut self, selection: Selection, reveal: bool) {
        self.editor.selection = selection;
        self.editor.caret_on = true;
        if reveal {
            self.editor.reveal(selection.head);
        }
    }

    fn reveal_offset(&mut self, offset: usize) {
        self.editor.reveal(offset);
    }

    fn focus_editor(&self, window: &mut Window) {
        self.editor.focus.focus(window);
    }

    fn start_cell_text_drag(&mut self, pos: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        self.editor.reveal_freeze = self.capture_reveal_snapshot(window);
        self.editor.text_drag = state::TextDrag::Pressed(pos);
        self.editor.expanded_inline = None;
        cx.notify();
    }

    fn cancel_text_drag(&mut self) {
        self.editor.text_drag = state::TextDrag::Idle;
        self.editor.reveal_freeze = None;
    }

    fn word_range_in(&self, span: Range<usize>, offset: usize) -> Range<usize> {
        let clamped = offset.clamp(span.start, span.end);
        let text = self.editor.view().0.slice(span.clone());
        let local = (clamped - span.start).min(text.len());
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        let mut s = local;
        while s > 0 {
            let Some(ch) = text[..s].chars().next_back() else {
                break;
            };
            if !is_word(ch) {
                break;
            }
            s -= ch.len_utf8();
        }
        let mut e = local;
        while e < text.len() {
            let Some(ch) = text[e..].chars().next() else {
                break;
            };
            if !is_word(ch) {
                break;
            }
            e += ch.len_utf8();
        }
        if s == e && e < text.len() {
            e += text[e..].chars().next().map_or(0, char::len_utf8);
        }
        (span.start + s)..(span.start + e)
    }

    fn move_out_of_table(
        &mut self,
        table_range: Range<usize>,
        forward: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let doc_len = self.editor.doc.len();
        let target = if forward {
            if table_range.end < doc_len {
                let line = self.editor.doc.line_at(table_range.end);
                self.editor.doc.line_start(line)
            } else {
                doc_len
            }
        } else if table_range.start > 0 {
            let prev_end = table_range.start.saturating_sub(1);
            let line = self.editor.doc.line_at(prev_end);
            self.editor.doc.line_end(line)
        } else {
            0
        };
        self.editor.selection = if extend {
            Selection {
                anchor: self.editor.selection.anchor,
                head: target,
            }
        } else {
            Selection::caret(target)
        };
        self.editor.caret_on = true;
        self.editor.reveal(target);
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn project_cell_text(
        &self,
        span: Range<usize>,
        syntax: Option<&Markdown>,
        text_color: Rgba,
        is_header: bool,
        doc_sel: Option<&Range<usize>>,
        reveal_for_caret: bool,
        force_rich: bool,
        measure_only: bool,
        theme: &Theme,
        window: &Window,
    ) -> table::ProjectedCell<Self::RichCellProjection> {
        if !measure_only {
            self.math.renderer.set_scale_factor(window.scale_factor());
        }
        let (doc, _) = self.editor.view();
        let raw = doc.slice(span.clone());
        let revealed = if reveal_for_caret && let Some(md) = syntax {
            let focused = self.is_edit_focused(window);
            let ctx = self.reveal_context(md, focused);
            let freeze = self.active_reveal_freeze();
            reveal::resolve_cell_reveals(&ctx, freeze, &span)
        } else {
            Vec::new()
        };
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        let mut projection = Projection::new(
            &raw,
            span.start,
            syntax,
            &revealed,
            marked,
            layout::RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            theme,
            self.scale,
            &[],
            None,
        );
        self.attach_inline_math_images(
            &mut projection,
            syntax,
            &span,
            px(self.scale.grid_font_size()),
            theme.dark,
            measure_only,
        );
        let selection_display = projection.apply_cell_styling(text_color, is_header, doc_sel, theme);
        if !force_rich && !projection.needs_rich_layout() && selection_display.is_none() {
            table::ProjectedCell {
                display: projection.display,
                runs: projection.runs,
                rich: None,
                pill_pad_x: 0.,
                selection: selection_display,
            }
        } else {
            projection.use_table_typography(self.scale);
            let pill_pad_x = projection.max_pill_pad_x();
            table::ProjectedCell {
                display: projection.display.clone(),
                runs: Vec::new(),
                rich: Some(projection),
                pill_pad_x,
                selection: selection_display,
            }
        }
    }

    fn rich_cell_width(&self, cell: &Projection, window: &Window) -> Pixels {
        projection::shape_rich_row(cell, Pixels::MAX, window)
            .iter()
            .map(projection::RichSubline::width)
            .max()
            .unwrap_or(px(0.))
    }

    fn render_rich_cell(
        &self,
        table_start: usize,
        cell_id: table::Cell,
        _span: Range<usize>,
        cell: &Projection,
        selection: Option<Range<usize>>,
        caret: Option<(usize, bool)>,
        width: Pixels,
        alignment: pumice_core::Alignment,
        record_layout: bool,
        theme: Theme,
        window: &Window,
    ) -> AnyElement {
        let cell_layouts = record_layout.then(|| self.cell_layouts.clone());
        let sel_color = self.selection_paint_color(&theme, window);
        render::render_rich_cell(
            table_start,
            cell_id,
            cell,
            selection,
            sel_color,
            caret,
            width,
            alignment,
            cell_layouts,
            self.render_epoch,
            theme,
            window,
        )
    }

    fn cell_hit_offset(
        &self,
        table_start: usize,
        cell_id: table::Cell,
        pos: Point<Pixels>,
    ) -> Option<usize> {
        let map = self.cell_layouts.borrow();
        let entry = map.get(&(table_start, cell_id))?;
        if self.render_epoch > 0 && entry.render_epoch != self.render_epoch {
            return None;
        }
        Some(geometry::rich_cell_hit_offset(
            &entry.sublines,
            &entry.projection,
            entry.bounds,
            entry.alignment,
            pos,
        ))
    }

    fn cell_caret_bounds(
        &self,
        table_start: usize,
        cell_id: table::Cell,
        offset: usize,
    ) -> Option<Bounds<Pixels>> {
        let map = self.cell_layouts.borrow();
        let entry = map.get(&(table_start, cell_id))?;
        Some(geometry::rich_cell_caret_bounds(
            &entry.sublines,
            &entry.projection,
            entry.bounds,
            entry.alignment,
            offset,
            entry.scale_factor,
        ))
    }

    fn cell_vertical_step(
        &self,
        table_start: usize,
        cell_id: table::Cell,
        offset: usize,
        preferred_x: Option<f32>,
        dir: isize,
    ) -> Option<usize> {
        let map = self.cell_layouts.borrow();
        let entry = map.get(&(table_start, cell_id))?;
        geometry::rich_cell_vertical_step(
            &entry.sublines,
            &entry.projection,
            entry.bounds,
            entry.alignment,
            offset,
            preferred_x,
            dir,
        )
    }

    fn open_table_context_menu(
        &mut self,
        table_range: Range<usize>,
        cell: table::Cell,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_editor_right_click(
            pos,
            Some(context::ExplicitRightClickTarget::TableCell { table_range, cell }),
            window,
            cx,
        );
    }
}
