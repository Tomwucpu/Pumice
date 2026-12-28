//! 编辑器撤销/重做（edit_history）与实时/源码模式往返切换（	oggle_source）。

use gpui::*;
use pumice_core::{BlockTree, Markdown, Rows};

use super::super::{
    EditorEvent, EditorView,
    state::{EditorState, SYNC_PARSE_LIMIT},
};
use crate::features::{editor::code_block, table};

impl EditorView {
    pub(in super::super) fn edit_history(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        self.editor.cancel_scroll_animations();
        let mut scroll = self.editor.list.logical_scroll_top();
        let start = if self.editor.source {
            let row = scroll
                .item_ix
                .min(self.editor.rows.count(&self.editor.doc).saturating_sub(1));
            self.editor.rows.range(&self.editor.doc, row).1.start
        } else {
            self.editor
                .tree()
                .items
                .get(scroll.item_ix)
                .map_or(self.editor.doc.len(), |block| block.range.start)
        };
        let anchor = self.editor.doc.history_anchor(start, redo);
        let detail_positions = self
            .editor
            .open_details
            .iter()
            .map(|&pos| self.editor.doc.history_anchor(pos, redo))
            .collect();
        let shifted_diagram_previews = self
            .diagram
            .collect_history_previews(&self.editor.doc, redo);
        let shifted_math_previews = self.math.collect_history_previews(&self.editor.doc, redo);
        let shifted_html_previews = self.html.collect_history_previews(&self.editor.doc, redo);
        let result = if redo {
            self.editor.doc.redo()
        } else {
            self.editor.doc.undo()
        };
        if let Some(selection) = result {
            self.picture.clear_selection_retention();
            self.editor.open_details = detail_positions;
            self.diagram.apply_history_previews(shifted_diagram_previews);
            self.math.apply_history_previews(shifted_math_previews);
            self.html.apply_history_previews(shifted_html_previews);
            self.editor.task_anim = None;
            self.editor.focus.focus(window);
            self.editor.selection = selection;
            self.editor.soft_break_line = None;
            self.editing_guard_line = self.compute_editing_guard_line();
            self.editor.caret_on = true;
            self.editor.rows = Rows::new(&self.editor.doc);
            let metrics = self.scale.block_metrics();
            if self.editor.is_large_plain_mode() {
                let text = self.editor.doc.snapshot().to_string();
                let cut = pumice_core::prefix_boundary(&text, SYNC_PARSE_LIMIT);
                if cut > 0 {
                    self.editor.parsed = Markdown::parse_with(&text[..cut], self.markdown_options);
                    self.editor.parsed_generation = self.editor.generation;
                    self.editor.block_tree = BlockTree::build_fast_plain(
                        &text,
                        Some((&self.editor.parsed, cut)),
                        &metrics,
                        &self.editor.open_details,
                    );
                } else {
                    self.editor.parsed = Markdown::default();
                    self.editor.parsed_generation = u64::MAX;
                    self.editor.block_tree =
                        BlockTree::build_fast_plain(&text, None, &metrics, &self.editor.open_details);
                }
                self.editor.parsed_revision = u64::MAX;
            } else {
                if self.editor.doc.len() <= SYNC_PARSE_LIMIT {
                    let text = self.editor.doc.snapshot().to_string();
                    let guard_line = (!self.editor.source)
                        .then_some(self.editing_guard_line)
                        .flatten();
                    let parsed = Markdown::parse_live(&text, self.markdown_options, guard_line);
                    let outline: Vec<_> = parsed
                        .headings
                        .iter()
                        .map(|h| crate::features::outline::Entry {
                            level: h.level,
                            title: h.title.clone(),
                            start: h.range.start,
                        })
                        .collect();
                    self.editor.outline = outline.clone();
                    self.editor.stats = pumice_core::count_doc_stats(&text, self.markdown_options);
                    self.editor.parsed = parsed;
                    self.editor.parsed_revision = self.editor.doc.revision();
                    self.editor.parsed_generation = self.editor.generation;
                    self.last_outline_sync = None;
                    cx.emit(EditorEvent::OutlineChanged(outline));
                }
                self.editor.soft_break_line =
                    if !self.editor.source && self.editor.selection.range().is_empty() {
                        let cur_line = self.editor.doc.line_at(self.editor.selection.head);
                        (self.is_owned_indented_list_blank_line(cur_line)
                            || (Self::line_is_soft_break_blank(&self.editor.doc, cur_line)
                                && super::super::layout::is_live_hidden_line(
                                    self.editor.analysis(),
                                    &self.editor.doc,
                                    cur_line,
                                )))
                        .then_some(cur_line)
                    } else {
                        None
                    };
                self.editor.block_tree = BlockTree::build_with_active_blank(
                    &self.editor.doc.snapshot().to_string(),
                    &self.editor.parsed,
                    &metrics,
                    &self.editor.open_details,
                    self.editor.soft_break_line,
                );
            }
            self.table.unlock_widths();
            table::sync_table_after_selection_change(self);
            self.normalize_live_caret();
            self.rebuild_height_table(self.fallback_content_width());
            self.editor.list = EditorState::build_list_mode(
                self.editor.list_len(),
                self.editor.is_tier1_full_measure(),
                cx,
            );
            scroll.item_ix = self.editor.item_at(anchor);
            self.editor.list.scroll_to(scroll);
            self.spawn_all_picture_probes(cx);
            self.schedule_parse(cx);
            cx.emit(EditorEvent::DocEdited);
            cx.notify();
        }
    }

    pub fn toggle_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_text_drag();
        self.picture.selected = None;
        self.picture.dismissed = None;
        self.picture.collapse_anchor = None;
        self.picture.pending_expand_reveal = None;
        self.picture.deferred_caret_reveal = None;
        self.math.clear_edit_session();
        self.diagram.clear_edit_session();
        self.html.clear_edit_session(false);
        self.suggest.clear_all();
        self.editing_guard_line = None;
        self.editor.soft_break_line = None;
        self.source_reveals.borrow_mut().clear();
        self.hover.clear(true, std::time::Instant::now());
        table::grid_leave(self, window, cx);
        code_block::cancel_lang_edit(self, window, cx);
        self.clear_composition(cx);
        self.editor.cancel_scroll_animations();
        self.editor.pending_reveal = None;
        let top = self.editor.top_offset();
        let anchor_y = self
            .editor
            .layouts
            .borrow()
            .range(..=top)
            .next_back()
            .and_then(|(_, g)| g.position(top))
            .map(|p| p.y);
        let mut scroll = self.editor.list.logical_scroll_top();
        self.clear_footnote_tip(cx);
        self.editor.source = !self.editor.source;
        if !self.readonly {
            self.normalize_live_caret();
        }
        self.editor.measured_source = Some(self.editor.source);
        self.rebuild_height_table(self.fallback_content_width());
        self.editor.list = EditorState::build_list_mode(
            self.editor.list_len(),
            self.editor.is_tier1_full_measure(),
            cx,
        );
        scroll.item_ix = self.editor.item_at(top);
        scroll.offset_in_item = px(0.);
        self.editor.list.scroll_to(scroll);
        if let Some(y) = anchor_y {
            cx.on_next_frame(window, move |this, _, cx| {
                let pos = this
                    .editor
                    .layouts
                    .borrow()
                    .range(..=top)
                    .next_back()
                    .and_then(|(_, g)| g.position(top));
                if let Some(pos) = pos {
                    this.scroll_by_stable(f32::from(pos.y - y));
                    cx.notify();
                }
            });
        }
        if !self.readonly {
            self.editor.focus.focus(window);
        }
        cx.emit(EditorEvent::SourceToggled);
        cx.notify();
    }
}
