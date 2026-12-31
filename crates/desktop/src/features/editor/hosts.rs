//! 编辑器宿主接口实现：PictureHost、CodeBlockHost 与 TableHost。

use std::ops::Range;

use gpui::{prelude::FluentBuilder, *};
use pumice_core::{Markdown, Selection};
use pumice_storage::{ResolvedPicture, resolve_picture_source};

use super::{
    EditorView,
    code_block::{CodeBlockHost, CodeBlockState},
    context, geometry, layout,
    picture::{self, EditorImageCache, PictureHost},
    projection::{self, InlinePictureMeta, Projection, ProjectionOptions},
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
        resolve_picture_source(self.doc_path.as_deref(), yaml.as_deref(), target)
    }

    fn resolve_data_uri(&self, target: &str) -> Option<Option<picture::CachedDataUri>> {
        const MAX_DATA_URI_CACHE: usize = 64;
        const MAX_DATA_URI_CACHE_BYTES: usize = 16 * 1024 * 1024;
        const MAX_DATA_URI_STR_LEN: usize = 22 * 1024 * 1024;
        let trimmed = target.trim_start();
        if !trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
            return None;
        }
        // O(1) 字符串长度预检：超长 `data:` URI 零分配快速熔断。
        if trimmed.len() > MAX_DATA_URI_STR_LEN {
            return Some(None);
        }
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        target.hash(&mut hasher);
        let key = hasher.finish();
        {
            let mut cache = self.picture.data_uris.borrow_mut();
            if let Some(hit) = cache.get_mut(&key) {
                let stamp = self.picture.data_uri_clock.get().wrapping_add(1);
                self.picture.data_uri_clock.set(stamp);
                hit.last_used = stamp;
                return Some(hit.value.clone());
            }
        }
        let decoded = match resolve_picture_source(None, None, target) {
            Some(ResolvedPicture::DataUri { mime, bytes }) => {
                let resource = picture::data_uri_resource(&mime, &bytes);
                let size = pumice_storage::image_size_of(&bytes);
                Some(picture::CachedDataUri {
                    mime,
                    bytes: std::sync::Arc::new(bytes),
                    resource,
                    size,
                })
            }
            _ => None,
        };
        let new_bytes = decoded.as_ref().map_or(0, |d| d.bytes.len());
        let stamp = self.picture.data_uri_clock.get().wrapping_add(1);
        self.picture.data_uri_clock.set(stamp);
        let mut cache = self.picture.data_uris.borrow_mut();
        let mut total = self.picture.data_uri_bytes.get().saturating_add(new_bytes);
        while cache.len() >= MAX_DATA_URI_CACHE || total > MAX_DATA_URI_CACHE_BYTES {
            let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(&k, _)| k)
            else {
                break;
            };
            if let Some(removed) = cache.remove(&oldest) {
                total = total.saturating_sub(removed.bytes);
            }
        }
        if new_bytes <= MAX_DATA_URI_CACHE_BYTES {
            cache.insert(
                key,
                picture::DataUriCacheEntry {
                    value: decoded.clone(),
                    bytes: new_bytes,
                    last_used: stamp,
                },
            );
            self.picture.data_uri_bytes.set(total);
        } else {
            self.picture
                .data_uri_bytes
                .set(total.saturating_sub(new_bytes));
        }
        Some(decoded)
    }

    fn image_cache(&self) -> &Entity<EditorImageCache> {
        &self.picture.image_cache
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

    fn is_picture_moving(&self, target: &str) -> bool {
        self.picture
            .moving
            .borrow()
            .get(target)
            .is_some_and(|&count| count > 0)
    }

    fn is_picture_drop_target(&self, start: usize) -> bool {
        self.picture.drop_picture == Some(start)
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

impl EditorView {
    fn attach_table_pictures(
        &self,
        projection: &mut Projection,
        syntax: Option<&Markdown>,
        span: &Range<usize>,
        revealed: &[Range<usize>],
        cx: &App,
    ) {
        let Some(md) = syntax else {
            return;
        };
        let (doc, _) = self.editor.view();
        for pic in md.pictures_in(span.clone()) {
            let status = picture::peek_picture_status(self, &pic.target, cx);
            let is_source_only = status.is_source_only();
            let is_failed = matches!(status, picture::PictureStatus::Failed);
            let is_pending = matches!(status, picture::PictureStatus::Loading);
            let in_link = md.links_enclosing(&pic.range).next().is_some();
            let alt_range = pic.alt_range(&doc.slice(pic.range.clone()));
            let is_revealed = revealed.contains(&pic.range);
            let meta = InlinePictureMeta {
                pic_range: pic.range.clone(),
                alt_range,
                target: pic.target.clone(),
                alt: pic.alt.clone(),
                sizing: pic.sizing,
                probed_size: status.ready_size(),
                zoom_scale: self.scale.zoom_scale,
                is_pending,
                is_source_only,
                is_failed,
                in_link,
            };
            projection.attach_table_picture(&pic.range, meta, is_revealed);
        }
    }

    pub(super) fn select_table_picture(
        &mut self,
        table_start: usize,
        cell_id: table::Cell,
        pic_start: usize,
        alt_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let Some(table_range) = self
            .editor
            .view_syntax()
            .and_then(|s| s.tables.iter().find(|t| t.start == table_start).cloned())
        else {
            return;
        };
        let source = self.editor.doc.slice(table_range.clone());
        let spans =
            pumice_core::Table::raw_cell_spans_with(&source, self.markdown_options.inline_math);
        let cell_span = spans
            .get(cell_id.0)
            .and_then(|r| r.get(cell_id.1))
            .map(|rel| (table_range.start + rel.start)..(table_range.start + rel.end))
            .unwrap_or(table_range.start..table_range.start);
        let is_new_table = self
            .table
            .selected
            .is_none_or(|cur| cur.start != table_start);
        if is_new_table {
            self.table.toolbar_gen += 1;
            self.table.unlock_widths();
        }
        self.end_text_drag();
        self.dismiss_non_table_reveals();
        self.typewriter.focus_scroll_suspended = false;
        self.editor.preferred_x.set(None);
        self.editor.caret_on = true;
        self.table.selected = Some(table::TableState::selection_for(table_range, cell_id));
        self.table.active_span = Some(cell_span);
        self.table.preferred_x = None;
        self.picture.dismissed = None;
        self.picture.collapse_anchor = None;
        self.picture.deferred_caret_reveal = None;
        self.picture.select_explicitly(pic_start);
        let sel_range = alt_range.unwrap_or(pic_start..pic_start);
        self.editor.selection = Selection {
            anchor: sel_range.start,
            head: sel_range.end,
        };
        self.editor.focus.focus(window);
        cx.notify();
    }

    pub(super) fn open_table_picture_context_menu(
        &mut self,
        table_start: usize,
        cell_id: table::Cell,
        pic_start: usize,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(table_range) = self
            .editor
            .view_syntax()
            .and_then(|s| s.tables.iter().find(|t| t.start == table_start).cloned())
        else {
            return;
        };
        self.dismiss_non_table_reveals();
        if !self.readonly {
            let source = self.editor.doc.slice(table_range.clone());
            let spans =
                pumice_core::Table::raw_cell_spans_with(&source, self.markdown_options.inline_math);
            let cell_span = spans
                .get(cell_id.0)
                .and_then(|r| r.get(cell_id.1))
                .map(|rel| (table_range.start + rel.start)..(table_range.start + rel.end))
                .unwrap_or(table_range.start..table_range.start);
            let is_new_table = self
                .table
                .selected
                .is_none_or(|cur| cur.start != table_start);
            if is_new_table {
                self.table.toolbar_gen += 1;
                self.table.unlock_widths();
            }
            self.table.selected = Some(table::TableState::selection_for(table_range.clone(), cell_id));
            self.table.active_span = Some(cell_span);
            self.table.preferred_x = None;
        }
        self.handle_editor_right_click(
            pos,
            Some(context::ExplicitRightClickTarget::TableCell {
                table_range,
                cell: cell_id,
                picture_start: Some(pic_start),
            }),
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn build_table_picture_element(
        &self,
        id_prefix: &'static str,
        table_start: usize,
        cell_id: table::Cell,
        meta: &InlinePictureMeta,
        w: f32,
        h: f32,
        icon_only: bool,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        cx: &App,
    ) -> AnyElement {
        let pic_start = meta.pic_range.start;
        let alt_range = meta.alt_range.clone();
        let owner_left = entity.clone();
        let owner_right = entity.clone();
        if icon_only {
            let font_size = self.scale.grid_font_size();
            let icon_size = (font_size * 0.95).round();
            let icon_color = if meta.in_link {
                theme.accent.primary
            } else {
                theme.text.primary
            };
            let icon_path = if meta.is_failed {
                crate::ui::icons::IMAGE_OFF
            } else {
                crate::ui::icons::IMAGE
            };
            let loader = (!measure_only && meta.is_pending)
                .then(|| picture::picture_loader_element(self, &meta.target))
                .flatten();
            return div()
                .id((id_prefix, pic_start))
                .relative()
                .w(px(w))
                .h(px(h))
                .flex()
                .items_center()
                .flex_shrink_0()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    cx.stop_propagation();
                    let pos = event.position;
                    owner_right.update(cx, |this, cx| {
                        this.open_table_picture_context_menu(table_start, cell_id, pic_start, pos, window, cx);
                    });
                })
                .on_click(move |_, window, cx| {
                    let alt = alt_range.clone();
                    owner_left.update(cx, |this, cx| {
                        this.select_table_picture(table_start, cell_id, pic_start, alt, window, cx);
                    });
                })
                .when_some(loader, |el, l| el.child(l))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .h(px(font_size * 1.15))
                        .when(meta.in_link, |el| {
                            el.border_b_1().border_color(theme.accent.primary)
                        })
                        .child(crate::ui::icons::icon(
                            icon_path,
                            icon_size,
                            icon_color,
                        )),
                )
                .into_any_element();
        }
        let img_el = picture::render_embedded_picture_sized(
            self,
            pic_start,
            &meta.target,
            &meta.alt,
            w,
            h,
            theme,
            measure_only,
            cx,
        );
        // 避免外层未取整 `overflow_hidden` 与 `paint_image` 的 `floor/ceil` 对齐冲突而裁掉 1px 描边。
        div()
            .id((id_prefix, pic_start))
            .w(px(w))
            .h(px(h))
            .flex_shrink_0()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let pos = event.position;
                owner_right.update(cx, |this, cx| {
                    this.open_table_picture_context_menu(table_start, cell_id, pic_start, pos, window, cx);
                });
            })
            .on_click(move |_, window, cx| {
                let alt = alt_range.clone();
                owner_left.update(cx, |this, cx| {
                    this.select_table_picture(table_start, cell_id, pic_start, alt, window, cx);
                });
            })
            .child(img_el)
            .into_any_element()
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

    fn overlay_blocked(&self) -> bool {
        self.overlay_blocked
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

    fn try_apply_code_block_language(
        &mut self,
        block_start: usize,
        next_lang: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_indented = self
            .editor
            .analysis()
            .and_then(|s| s.code_blocks.iter().find(|b| b.range.start == block_start))
            .is_some_and(|b| !b.fenced);
        if !is_indented {
            return false;
        }
        if next_lang.is_empty() {
            return true;
        }
        let doc_text = self.editor.doc.snapshot().to_string();
        let Some(md) = self.editor.analysis() else {
            return true;
        };
        if let Some(plan) = pumice_core::plan_convert_indented_code_to_fenced(
            &doc_text,
            md,
            block_start,
            next_lang,
            self.effective_edit_options(),
        ) {
            self.code_scroll.last_lang = Some(next_lang.to_owned());
            self.apply_plan(plan, cx);
            if !self.table.is_active() {
                self.normalize_live_caret();
            }
            self.sync_wrapped_source_edits(false);
        }
        true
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

    fn inline_math_enabled(&self) -> bool {
        self.markdown_options.inline_math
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

    fn exit_table_below(&mut self, table_range: Range<usize>, cx: &mut Context<Self>) {
        let edge = table_range.end.saturating_sub(1).min(self.editor.doc.len());
        let line = self.editor.doc.line_at(edge);
        if self.next_keyboard_line(line, true).is_some() {
            self.table.preferred_x = None;
            self.navigate_out_of_grid(table_range, true, true, false, cx);
            return;
        }
        let text = self.editor.doc.snapshot().to_string();
        let nl = self.newline();
        let plan = pumice_core::plan_exit_table_below(&text, table_range, nl);
        table::clear_grid_selection(self);
        self.apply_plan(plan, cx);
    }

    fn delete_whole_table(&mut self, table_range: Range<usize>, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        let text = self.editor.doc.snapshot().to_string();
        let plan = pumice_core::plan_delete_whole_table(&text, table_range, &self.editor.parsed);
        table::clear_grid_selection(self);
        self.apply_plan(plan, cx);
        self.normalize_live_caret();
        cx.notify();
    }

    fn set_caret(&mut self, offset: usize) {
        self.editor.selection = Selection::caret(offset);
    }

    fn set_selection(&mut self, selection: Selection, reveal: bool) {
        self.editor.selection = selection;
        self.editor.caret_on = true;
        if reveal {
            if !self.editor.source
                && let Some(selected) = self.table.selected
            {
                self.reveal_keyboard_cell(selected.start, selected.head);
            } else {
                self.editor.request_caret_reveal_at(selection.head, None);
            }
        }
    }

    fn reveal_offset(&mut self, offset: usize) {
        self.editor.request_caret_reveal_at(offset, None);
    }

    fn reveal_keyboard_cell(&mut self, table_start: usize, cell: table::Cell) {
        self.typewriter.focus_scroll_suspended = false;
        self.editor.cancel_scroll_animations();
        self.editor.request_keyboard_reveal(Some((table_start, cell)));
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
        vertical: bool,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        self.navigate_out_of_grid(table_range, forward, vertical, extend, cx);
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
        cx: &App,
    ) -> table::ProjectedCell<Self::RichCellProjection> {
        if !measure_only {
            self.math.renderer.set_scale_factor(window.scale_factor());
        }
        let (doc, _) = self.editor.view();
        let raw = doc.slice(span.clone());
        let row_hits: Vec<Range<usize>> = pumice_core::hits_in_row(&self.editor.hits, span.clone())
            .cloned()
            .collect();
        let current_hit = self.editor.current_hit();
        let mut revealed = if (reveal_for_caret || !row_hits.is_empty())
            && let Some(md) = syntax
        {
            let focused = self.is_edit_focused(window);
            let ctx = self.reveal_context(md, focused);
            let freeze = self.active_reveal_freeze();
            reveal::resolve_cell_reveals(&ctx, freeze, &span)
        } else {
            Vec::new()
        };
        if let Some(md) = syntax {
            for pic in md.pictures_in(span.clone()) {
                if picture::peek_picture_status(self, &pic.target, cx).is_source_only()
                    && !revealed.contains(&pic.range)
                {
                    revealed.push(pic.range.clone());
                }
            }
        }
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        let mut projection = Projection::new_with_options(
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
            &row_hits,
            current_hit.as_ref(),
            ProjectionOptions {
                table_picture_placeholders: true,
                tab_size: self.markdown_settings.effective_code_indent_size(),
                ..ProjectionOptions::default()
            },
        );
        self.attach_inline_math_images(
            &mut projection,
            syntax,
            &span,
            &revealed,
            px(self.scale.grid_font_size()),
            theme.dark,
            measure_only,
        );
        self.attach_table_pictures(&mut projection, syntax, &span, &revealed, cx);
        let selection_display = projection.apply_cell_styling(text_color, is_header, doc_sel, theme);
        if !force_rich
            && !projection.needs_rich_layout()
            && projection.revealed_pictures.is_empty()
            && projection.hit_spans.is_empty()
            && selection_display.is_none()
        {
            table::ProjectedCell {
                display: projection.display,
                runs: projection.runs,
                break_all: projection.break_all_ranges,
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
                break_all: projection.break_all_ranges.clone(),
                rich: Some(projection),
                pill_pad_x,
                selection: selection_display,
            }
        }
    }

    fn rich_cell_width(&self, cell: &Projection, window: &Window) -> Pixels {
        self.shape_cell_cached(cell, Pixels::MAX, window)
            .iter()
            .map(projection::RichSubline::width)
            .max()
            .unwrap_or(px(0.))
    }

    fn rich_cell_has_pending_image(&self, cell: &Projection) -> bool {
        cell.has_pending_table_image()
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
        entity: &Entity<Self>,
        window: &Window,
        _cx: &App,
    ) -> AnyElement {
        let cell_layouts = record_layout.then(|| self.cell_layouts.clone());
        let sel_color = self.selection_paint_color(&theme, window);
        let sublines = self.shape_cell_cached(cell, width, window);
        let rendered = render::render_rich_cell(
            table_start,
            cell_id,
            cell,
            sublines,
            selection,
            sel_color,
            caret,
            record_layout.then(|| self.caret_slot.clone()),
            width,
            alignment,
            cell_layouts,
            self.render_epoch,
            theme,
            window,
        );
        let measure_only = !record_layout;
        if rendered.pictures.is_empty() && cell.revealed_pictures.is_empty() {
            return rendered.element;
        }
        let mut text_layer = div()
            .relative()
            .w_full()
            .h(rendered.height)
            .child(rendered.element);
        for pic in &rendered.pictures {
            let el = self.build_table_picture_element(
                if pic.icon_only { "table-pic-icon" } else { "table-pic" },
                table_start,
                cell_id,
                &pic.meta,
                f32::from(pic.width),
                f32::from(pic.height),
                pic.icon_only,
                theme,
                entity,
                measure_only,
                _cx,
            );
            text_layer = text_layer.child(
                div()
                    .absolute()
                    .left(pic.origin.x)
                    .top(pic.origin.y)
                    .child(el),
            );
        }
        if cell.revealed_pictures.is_empty() {
            return text_layer.into_any_element();
        }
        let mut container = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(text_layer);
        for meta in &cell.revealed_pictures {
            let (pw, ph) = layout::table_picture_box_sized(
                meta.probed_size,
                meta.sizing,
                f32::from(width),
                meta.zoom_scale,
            );
            let el = self.build_table_picture_element(
                "table-pic-preview",
                table_start,
                cell_id,
                meta,
                pw,
                ph,
                false,
                theme,
                entity,
                measure_only,
                _cx,
            );
            container = container.child(
                div()
                    .w_full()
                    .flex()
                    .when(alignment == pumice_core::Alignment::Center, |d| {
                        d.justify_center()
                    })
                    .when(alignment == pumice_core::Alignment::Right, |d| {
                        d.justify_end()
                    })
                    .child(el),
            );
        }
        container.into_any_element()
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
            Some(context::ExplicitRightClickTarget::TableCell {
                table_range,
                cell,
                picture_start: None,
            }),
            window,
            cx,
        );
    }

    fn dismiss_external_reveals(&mut self) {
        self.dismiss_non_table_reveals();
    }
}

impl EditorView {
    /// 点击或聚焦 GFM 表格时统一收起其他已展开的块级源码编辑态（HTML / 公式 / Mermaid / 图片）。
    pub(super) fn dismiss_non_table_reveals(&mut self) {
        use super::source_reveal::RevealKind;
        let had_html = self.html.edit.is_some() || self.html.caret_in_preview.is_some();
        self.html.edit = None;
        self.html.caret_in_preview = None;
        self.html.press = None;
        if had_html {
            self.sync_source_reveals_for(RevealKind::Html, None);
        }

        let had_math = self.math.edit.is_some();
        self.math.edit = None;
        self.math.press = None;
        if had_math {
            self.sync_source_reveals_for(RevealKind::Math, None);
        }

        let had_diagram = self.diagram.edit.is_some();
        self.diagram.edit = None;
        if had_diagram {
            self.sync_source_reveals_for(RevealKind::Mermaid, None);
        }

        let had_pic = self.picture.selected.is_some();
        self.picture.selected = None;
        self.picture.pending_expand_reveal = None;
        self.picture.deferred_caret_reveal = None;
        if had_pic {
            self.sync_source_reveals_for(RevealKind::Picture, None);
        }

        self.suggest.emoji_edit = None;
        self.suggest.emoji_press = None;
        self.editor.expanded_inline = None;
    }
}
