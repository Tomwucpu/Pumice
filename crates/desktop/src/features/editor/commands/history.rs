//! 编辑器撤销/重做（edit_history）与实时/源码模式往返切换（toggle_source）。

use gpui::*;
use pumice_core::{BlockTree, Markdown};

use super::super::{
    EditorEvent, EditorView,
    state::{EditorState, SYNC_PARSE_LIMIT, diff_block_splice},
};
use crate::features::{editor::code_block, table};

impl EditorView {
    pub(in super::super) fn edit_history(
        &mut self,
        redo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        self.editor.cancel_scroll_animations();

        let Some(preview) = self.editor.doc.peek_history(redo) else {
            return;
        };

        let prev_scroll = self.editor.list.logical_scroll_top();
        let mut pre_anchor = self.capture_viewport_anchor();
        let old_len = self.editor.doc.len();
        let old_count = self.editor.doc.line_count();
        let was_large_plain = self.editor.is_large_plain_mode();
        let (start, top_block_end) = if self.editor.source {
            let row = prev_scroll
                .item_ix
                .min(self.editor.rows.count(&self.editor.doc).saturating_sub(1));
            let span = self.editor.rows.range(&self.editor.doc, row).1;
            (span.start, span.end)
        } else {
            self.editor
                .tree()
                .items
                .get(prev_scroll.item_ix)
                .map_or((old_len, old_len), |block| (block.range.start, block.range.end))
        };
        let history_touches_top_or_above = preview.range.start <= top_block_end;
        let top_was_deleted = preview.range.start < start && start < preview.range.end;
        pre_anchor.top_offset = self.editor.doc.history_anchor(pre_anchor.top_offset, redo);

        let first = self.editor.doc.line_at(preview.range.start);
        let last = self.editor.doc.line_at(preview.range.end);
        let first_row = self.editor.rows.first(first);
        let last_row = self.editor.rows.first(last + 1);
        let same_line = first == last && preview.inserted_single_line;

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

        let change = if redo {
            self.editor.doc.redo_with_change()
        } else {
            self.editor.doc.undo_with_change()
        };
        let Some(change) = change else {
            return;
        };

        let selection = change.selection;
        let new_count = self.editor.doc.line_count();
        let line_delta = new_count as isize - old_count as isize;
        let added = new_count + last + 1 - first - old_count;

        self.editor.expanded_inline = None;
        self.editor.reveal_freeze = None;
        self.picture.clear_selection_retention();
        self.picture.dismissed = None;
        self.picture.collapse_anchor = None;
        self.picture.pending_expand_reveal = None;
        self.picture.deferred_caret_reveal = None;
        self.picture.preview_bounds.borrow_mut().clear();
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

        // 增量更新行分片索引，彻底避免每次撤销全篇扫描 `Rows::new`。
        self.editor
            .rows
            .update(first, last + 1 - first, added, &self.editor.doc);

        if self.editor.source {
            let new_row_count = self.editor.rows.first(first + added) - first_row;
            self.splice_list_preserving_top(
                first_row..last_row,
                new_row_count,
                top_was_deleted,
                prev_scroll,
                pre_anchor.top_offset,
                selection.head,
            );
        }

        let mut invalid_from = self.editor.doc.line_start(first.saturating_sub(1));
        if let Some(syntax) = self.editor.analysis()
            && let Some(block) = syntax.blocks_at_line(first).next()
        {
            invalid_from = invalid_from.min(block.range.start);
        }
        self.editor.invalidate_shapes_from(invalid_from);

        let metrics = self.scale.block_metrics();
        let is_large_plain = self.editor.is_large_plain_mode();
        if is_large_plain {
            if !was_large_plain {
                let text = self.editor.doc.snapshot().to_string();
                let cut = pumice_core::prefix_boundary(&text, SYNC_PARSE_LIMIT);
                if cut > 0 {
                    self.editor.parsed = Markdown::parse_with(&text[..cut], self.markdown_options);
                    self.editor.parsed_generation = self.editor.generation;
                    if !self.editor.source {
                        self.editor.block_tree = BlockTree::build_fast_plain(
                            &text,
                            Some((&self.editor.parsed, cut)),
                            &metrics,
                            &self.editor.open_details,
                        );
                    }
                } else {
                    self.editor.parsed = Markdown::default();
                    self.editor.parsed_generation = u64::MAX;
                    if !self.editor.source {
                        self.editor.block_tree = BlockTree::build_fast_plain(
                            &text,
                            None,
                            &metrics,
                            &self.editor.open_details,
                        );
                    }
                }
                self.editor.parsed_revision = u64::MAX;
                if !self.editor.source {
                    self.editor.mark_block_tree_synced();
                    let len = self.editor.list_len();
                    let width = self.fallback_content_width();
                    let est = self.estimate_splice_heights(0..len, width);
                    self.editor.heights = super::super::state::HeightTable::from_estimates(est);
                    self.editor.list = EditorState::build_list_mode(
                        len,
                        self.editor.is_tier1_full_measure(),
                        cx,
                    );
                    self.restore_viewport_anchor(pre_anchor);
                }
            } else {
                self.editor.parsed_revision = u64::MAX;
                if !self.editor.source {
                    let byte_delta =
                        change.inserted_len as isize - change.range.len() as isize;
                    let new_last = (last as isize + line_delta).max(first as isize) as usize;
                    let (old_splice, spliced_count) =
                        self.editor.block_tree.splice_plain_lines(
                            first,
                            last,
                            &self.editor.doc,
                            new_last,
                            byte_delta,
                            line_delta,
                            &metrics,
                            self.editor.soft_break_line,
                        );
                    self.splice_list_preserving_top(
                        old_splice,
                        spliced_count,
                        top_was_deleted,
                        prev_scroll,
                        pre_anchor.top_offset,
                        selection.head,
                    );
                    self.editor.mark_block_tree_synced();
                }
            }
        } else {
            let mut prev_math_index = None;
            if self.editor.doc.len() <= SYNC_PARSE_LIMIT {
                prev_math_index = Some(self.editor.parsed.math_index.clone());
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
                self.editor.stats = pumice_core::count_doc_stats_from_markdown(&text, &parsed);
                self.editor.parsed = parsed;
                self.editor.parsed_revision = self.editor.doc.revision();
                self.editor.parsed_generation = self.editor.generation;
                self.last_outline_sync = None;
                cx.emit(EditorEvent::OutlineChanged(outline));
            } else {
                // 大文档先就地平移语法树偏移并局部修补单行变更，避免闪烁与错位，完整重解析交由后台防抖。
                self.editor.parsed.patch(
                    change.range.clone(),
                    change.inserted_len,
                    same_line,
                    line_delta,
                    None,
                );
                if !self.editor.source && same_line && change.inserted_len <= 4096 {
                    prev_math_index = self.sync_parse_after_edit(cx);
                }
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

            if !self.editor.source {
                let old_items = std::mem::take(&mut self.editor.block_tree.items);
                if self.editor.doc.len() > SYNC_PARSE_LIMIT && same_line && !was_large_plain {
                    let mut shifted = BlockTree {
                        items: old_items.clone(),
                    };
                    shifted.shift_edit(
                        change.range.clone(),
                        change.inserted_len,
                        first,
                        last,
                        0,
                    );
                    self.editor.block_tree = shifted;
                } else if old_len == 0 && self.editor.doc.len() > SYNC_PARSE_LIMIT {
                    // 全选删除后撤销恢复整篇大文档时，先用极速纯行块树即时响应，后台解析完成后无缝切换。
                    let text = self.editor.doc.snapshot().to_string();
                    self.editor.block_tree = BlockTree::build_fast_plain(
                        &text,
                        None,
                        &metrics,
                        &self.editor.open_details,
                    );
                } else {
                    self.editor.block_tree = BlockTree::build_with_active_blank(
                        &self.editor.doc.snapshot().to_string(),
                        &self.editor.parsed,
                        &metrics,
                        &self.editor.open_details,
                        self.editor.soft_break_line,
                    );
                }
                self.editor.mark_block_tree_synced();
                let (old_splice, new_block_count) = diff_block_splice(
                    &old_items,
                    &self.editor.block_tree.items,
                    &change.range,
                    change.inserted_len,
                );
                self.splice_list_preserving_top(
                    old_splice,
                    new_block_count,
                    top_was_deleted,
                    prev_scroll,
                    pre_anchor.top_offset,
                    selection.head,
                );
            }
            if let Some(prev_math_index) = prev_math_index {
                self.relayout_math_for_index_change(&prev_math_index, cx);
            }
        }

        if !self.editor.hits.is_empty() || self.editor.hit.is_some() {
            self.editor.hits.clear();
            self.editor.hit = None;
        }
        self.table.unlock_widths();
        table::sync_table_after_selection_change(self);
        self.normalize_live_caret();
        let tw_auto_center =
            self.editor_settings.typewriter_mode && self.editor_settings.always_keep_caret_in_middle;
        if tw_auto_center {
            self.typewriter.pending_center = true;
            self.typewriter.reveal_budget = 2;
        } else {
            if history_touches_top_or_above && pre_anchor.screen_dy.is_some() {
                self.editor.pending_anchor = Some(pre_anchor);
            }
            let table_cell = (!self.editor.source)
                .then(|| self.table.selected.map(|g| (g.start, g.head)))
                .flatten();
            self.editor.request_caret_reveal(table_cell);
        }
        if preview.may_contain_picture || old_len == 0 {
            self.spawn_all_picture_probes(cx);
        }
        self.schedule_parse(cx);
        cx.emit(EditorEvent::DocEdited);
        cx.notify();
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
        self.html.clear_edit_session(true);
        self.suggest.clear_all();
        self.editing_guard_line = None;
        self.editor.soft_break_line = None;
        self.source_reveals.borrow_mut().clear();
        self.hover.clear(true, std::time::Instant::now());
        table::grid_leave(self, window, cx);
        code_block::cancel_lang_edit(self, window, cx);
        self.clear_composition(cx);
        self.editor.cancel_scroll_animations();
        self.editor.caret_reveal = None;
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
        if !self.editor.source {
            let outcome = self.sync_block_tree_for_live();
            if outcome.parsed_updated || outcome.tree_rebuilt {
                self.editor.clear_shape_cache();
            }
            if outcome.parsed_updated {
                self.last_outline_sync = None;
                cx.emit(EditorEvent::OutlineChanged(self.editor.outline.clone()));
            }
            if outcome.needs_async_parse {
                self.schedule_parse(cx);
            }
        }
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
