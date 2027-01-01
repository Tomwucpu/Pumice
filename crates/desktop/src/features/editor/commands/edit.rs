//! 编辑器统一源文变更中枢（`replace_with`）、增量列表 splice 与基础文本/结构插入。

use std::ops::Range;

use gpui::*;
use pumice_core::{BlockTree, Markdown, Selection, Style as MarkdownStyle};

use super::super::{
    EditorEvent, EditorView,
    state::{SYNC_PARSE_LIMIT, diff_block_splice, spliced_top_scroll},
};
use crate::features::table;

/// 按本次文本替换区间平移编辑前捕获的视口锚点字节偏移，保持 UTF-8 边界合法。
fn shift_offset_after_edit(offset: usize, range: &Range<usize>, inserted_len: usize) -> usize {
    if offset <= range.start {
        offset
    } else if offset >= range.end {
        offset - range.len() + inserted_len
    } else {
        range.start
    }
}

impl EditorView {
    /// 判断某行是否为 `Shift+Enter` 软换行后尚未键入正文的临时空续行（含引用内纯缩进续行）。
    pub(in super::super) fn line_is_soft_break_blank(doc: &pumice_core::Document, line: usize) -> bool {
        if line >= doc.line_count() {
            return false;
        }
        if doc.is_blank_line(line) {
            return true;
        }
        let ls = doc.line_start(line);
        let le = doc.line_end(line);
        let s = doc.slice(ls..le);
        pumice_core::parse_prefix(&s)
            .is_some_and(|p| p.marker.is_empty() && !p.quote.is_empty() && !p.has_content)
    }

    /// 判断某行是否为归属于列表项的纯缩进空白续行（删光续行正文、跨空续行退格、撤销或导航到达时保持可见）。
    pub(in super::super) fn is_owned_indented_list_blank_line(&self, line: usize) -> bool {
        if self.editor.source || line == 0 || line >= self.editor.doc.line_count() {
            return false;
        }
        let ls = self.editor.doc.line_start(line);
        let le = self.editor.doc.line_end(line);
        let text = self.editor.doc.slice(ls..le);
        if !pumice_core::blocks::is_indented_list_blank_line(&text) {
            return false;
        }
        let Some(syntax) = self.editor.analysis() else {
            return true;
        };
        super::super::render::soft_break_list_alignment(
            &self.editor.doc,
            syntax,
            line,
            &text,
            ls,
            le,
            None,
        )
        .is_some()
    }

    pub(super) fn replace_with(
        &mut self,
        range: Range<usize>,
        text: &str,
        updated_table: Option<Range<usize>>,
        selection_override: Option<Selection>,
        reveal_after: bool,
        is_soft_break: bool,
        cx: &mut Context<Self>,
    ) {
        self.replace_with_inner(
            range,
            text,
            updated_table,
            selection_override,
            reveal_after,
            is_soft_break,
            false,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn replace_with_inner(
        &mut self,
        range: Range<usize>,
        text: &str,
        updated_table: Option<Range<usize>>,
        selection_override: Option<Selection>,
        reveal_after: bool,
        is_soft_break: bool,
        bypass_html_selection_guard: bool,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let html_replacement;
        let (range, text, selection_override) = if !bypass_html_selection_guard
            && let Some(block) = self.collapsed_html_selection_edit(&range)
        {
            let safe_edit = (range == self.editor.selection.range())
                .then(|| {
                    super::super::html_edit::replace_html_selection(
                        &self.editor.doc.slice(block.clone()),
                        range.start - block.start..range.end - block.start,
                        text,
                    )
                })
                .flatten();
            let Some((replacement, caret)) = safe_edit else {
                self.reveal_html_edit_selection(block.start, cx);
                return;
            };
            if text.is_empty()
                && self.html_block_left_empty(block.start, &replacement)
                && let Some(syntax) = self.editor.analysis()
            {
                // 渲染文本删空后，复用块删除规划以清理标签与分隔空行。
                let source = self.editor.doc.snapshot().to_string();
                let plan = pumice_core::plan_format_with(
                    &source,
                    Selection::caret(block.start),
                    syntax,
                    pumice_core::FormatCmd::DeleteBlock,
                    self.effective_edit_options(),
                );
                html_replacement = plan.replacement;
                (plan.range, html_replacement.as_str(), Some(plan.selection))
            } else {
                html_replacement = replacement;
                let after = Selection::caret(block.start + caret);
                (block, html_replacement.as_str(), Some(after))
            }
        } else {
            (range, text, selection_override)
        };
        self.typewriter.focus_scroll_suspended = false;
        self.clear_composition(cx);
        self.editor.cancel_scroll_animations();
        if !self.markdown_settings.code_line_wrapping {
            self.code_scroll.clear_content_widths();
        }
        cx.emit(EditorEvent::Interacted);
        self.editor.caret_on = true;
        let hard_break_replacement;
        let mut reparse_hard_break = false;
        let (range, text, selection_override) = if !self.editor.source
            && !is_soft_break
            && updated_table.is_none()
            && range.is_empty()
            && !text.trim().is_empty()
            && !text.starts_with(['\r', '\n'])
            && self.editor.soft_break_line == Some(self.editor.doc.line_at(range.start))
            && !self.editor.analysis().is_some_and(|syntax| {
                let probe = range.start;
                syntax.code_block_at(probe).is_some()
                    || syntax.front_matter.as_ref().is_some_and(|r| r.contains(&probe))
                    || syntax.html_block_at(probe).is_some()
                    || syntax.math.iter().any(|m| {
                        m.kind == pumice_core::MathKind::Display
                            && m.range.start <= probe
                            && probe < m.range.end
                    })
                    || syntax.tables.iter().any(|t| t.start <= probe && probe < t.end)
            })
            && let Some(prev_start) = pumice_core::soft_break_hard_break_anchor(
                &self.editor.doc.snapshot().to_string(),
                &range,
            )
        {
            let orig_after =
                selection_override.unwrap_or_else(|| Selection::caret(range.start + text.len()));
            let between = self.editor.doc.slice(prev_start..range.start);
            hard_break_replacement = Some(format!("\\{between}{text}"));
            reparse_hard_break = true;
            (
                prev_start..range.end,
                hard_break_replacement.as_deref().unwrap(),
                Some(Selection {
                    anchor: orig_after.anchor + 1,
                    head: orig_after.head + 1,
                }),
            )
        } else {
            (range, text, selection_override)
        };
        let before = self.editor.selection;
        let after = selection_override.unwrap_or_else(|| Selection::caret(range.start + text.len()));
        let prev_top_offset = self.editor.top_offset();
        let prev_scroll = self.editor.list.logical_scroll_top();
        let edit_first_item = self.editor.item_at(range.start.min(self.editor.doc.len()));
        let edit_touches_top_or_above = edit_first_item <= prev_scroll.item_ix;
        let mut pre_edit_anchor = edit_touches_top_or_above.then(|| self.capture_viewport_anchor());
        let restored_top_offset = shift_offset_after_edit(prev_top_offset, &range, text.len());
        if let Some(anchor) = pre_edit_anchor.as_mut() {
            anchor.top_offset = shift_offset_after_edit(anchor.top_offset, &range, text.len());
        }
        let top_was_deleted = updated_table.is_none()
            && !range.is_empty()
            && text.len() < range.len()
            && prev_top_offset > range.start
            && prev_top_offset < range.end;
        let first = self.editor.doc.line_at(range.start);
        let last = self.editor.doc.line_at(range.end);
        let same_line = first == last && !text.contains(['\r', '\n']);
        let old_count = self.editor.doc.line_count();
        let first_row = self.editor.rows.first(first);
        let last_row = self.editor.rows.first(last + 1);
        super::super::offset::shift_btreeset(
            &mut self.editor.open_details,
            &range,
            text.len(),
            super::super::offset::ShiftRule::StrictLeft,
        );
        self.math.on_edit(&range, text.len());
        self.diagram.on_edit(&range, text.len());
        self.hover_tip.clear_footnote();
        self.suggest.on_edit(&range, text.len());
        self.html.on_edit(&range, text.len());
        self.source_reveals
            .borrow_mut()
            .shift_edit(range.clone(), text.len());
        let updated_table = super::super::offset::update_table_after_edit(
            &mut self.table,
            self.editor.source,
            updated_table,
            &range,
            text.len(),
        );
        self.editor.doc.edit(range.clone(), text, before, after);
        if !self.editor.hits.is_empty() || self.editor.hit.is_some() {
            self.editor.hits.clear();
            self.editor.hit = None;
        }
        if self.editor.parsed_generation == self.editor.generation {
            let line_delta = self.editor.doc.line_count() as isize - old_count as isize;
            self.editor.parsed.patch(
                range.clone(),
                text.len(),
                same_line,
                line_delta,
                updated_table,
            );
        }
        self.editor.expanded_inline = None;
        self.editor.reveal_freeze = None;
        self.picture.clear_selection_retention();
        self.picture.dismissed = None;
        self.picture.collapse_anchor = None;
        self.picture.pending_expand_reveal = None;
        self.picture.deferred_caret_reveal = None;
        self.picture.preview_bounds.borrow_mut().clear();
        self.editor.selection = after;
        let after_line = self.editor.doc.line_at(after.head);
        if self.editor.source {
            self.editor.soft_break_line = None;
        } else if is_soft_break {
            self.editor.soft_break_line =
                Self::line_is_soft_break_blank(&self.editor.doc, after_line).then_some(after_line);
        } else if self.editor.soft_break_line == Some(after_line)
            && same_line
            && Self::line_is_soft_break_blank(&self.editor.doc, after_line)
        {
            // 允许在活跃软换行空续行上先键入空格再输入正文，不提前隐藏光标。
        } else if after.range().is_empty() && self.is_owned_indented_list_blank_line(after_line) {
            // 删光列表续行正文或跨空续行回退落入纯缩进空续行时，保持该行活跃可见，根除光标消失。
            self.editor.soft_break_line = Some(after_line);
        } else {
            self.editor.soft_break_line = None;
        }
        self.editing_guard_line = self.compute_editing_guard_line();
        let new_count = self.editor.doc.line_count();
        let added = new_count + last + 1 - first - old_count;
        self.editor
            .rows
            .update(first, last + 1 - first, added, &self.editor.doc);
        if self.editor.source {
            let new_count = self.editor.rows.first(first + added) - first_row;
            self.splice_list_preserving_top(
                first_row..last_row,
                new_count,
                top_was_deleted,
                prev_scroll,
                restored_top_offset,
                after.head,
            );
        }
        let mut invalid_from = self.editor.doc.line_start(first.saturating_sub(1));
        if let Some(syntax) = self.editor.analysis()
            && let Some(block) = syntax.blocks_at_line(first).next()
        {
            invalid_from = invalid_from.min(block.range.start);
        }
        self.editor.invalidate_shapes_from(invalid_from);
        let large_plain = self.editor.is_large_plain_mode();
        let mut prev_math_index = None;
        if !large_plain {
            if reparse_hard_break && self.editor.doc.len() <= SYNC_PARSE_LIMIT {
                prev_math_index = Some(self.editor.parsed.math_index.clone());
                let full_text = self.editor.doc.snapshot().to_string();
                let guard_line = (!self.editor.source)
                    .then_some(self.editing_guard_line)
                    .flatten();
                self.editor.parsed =
                    Markdown::parse_live(&full_text, self.markdown_options, guard_line);
                self.editor.parsed_revision = self.editor.doc.revision();
                self.editor.parsed_generation = self.editor.generation;
            }
            if let Some(prev) = self.sync_parse_after_edit(cx) {
                prev_math_index.get_or_insert(prev);
            }
        }
        if !self.editor.source
            && self.editor.soft_break_line.is_none()
            && after.range().is_empty()
            && Self::line_is_soft_break_blank(&self.editor.doc, after_line)
        {
            let emptied_before_nonblank = !range.is_empty()
                && after_line + 1 < self.editor.doc.line_count()
                && !Self::line_is_soft_break_blank(&self.editor.doc, after_line + 1);
            if self.is_owned_indented_list_blank_line(after_line)
                || emptied_before_nonblank
                || super::super::layout::is_live_hidden_line(
                    self.editor.analysis(),
                    &self.editor.doc,
                    after_line,
                )
            {
                self.editor.soft_break_line = Some(after_line);
            }
        }
        if large_plain {
            if !self.editor.source {
                let byte_delta = text.len() as isize - range.len() as isize;
                let line_delta = new_count as isize - old_count as isize;
                let new_last = (last as isize + line_delta).max(first as isize) as usize;
                let block_metrics = self.scale.block_metrics();
                let (old_splice, spliced_count) = self.editor.block_tree.splice_plain_lines(
                    first,
                    last,
                    &self.editor.doc,
                    new_last,
                    byte_delta,
                    line_delta,
                    &block_metrics,
                    self.editor.soft_break_line,
                );
                self.splice_list_preserving_top(
                    old_splice,
                    spliced_count,
                    top_was_deleted,
                    prev_scroll,
                    restored_top_offset,
                    after.head,
                );
                self.editor.mark_block_tree_synced();
            }
        } else if !self.editor.source {
            let old_items = std::mem::take(&mut self.editor.block_tree.items);
            if self.editor.doc.len() > SYNC_PARSE_LIMIT && same_line {
                let mut shifted = BlockTree { items: old_items.clone() };
                shifted.shift_edit(range.clone(), text.len(), first, last, 0);
                self.editor.block_tree = shifted;
            } else {
                let block_metrics = self.scale.block_metrics();
                self.editor.block_tree = BlockTree::build_with_active_blank(
                    &self.editor.doc.snapshot().to_string(),
                    &self.editor.parsed,
                    &block_metrics,
                    &self.editor.open_details,
                    self.editor.soft_break_line,
                );
            }
            self.editor.mark_block_tree_synced();
            let new_items = &self.editor.block_tree.items;
            let line_delta = new_count as isize - old_count as isize;
            self.editor.layout_gap_anim = super::super::state::detect_layout_gap_anim(
                &old_items,
                new_items,
                after_line,
                line_delta,
                self.scale.body_line(),
                self.editor.layout_gap_anim,
                std::time::Instant::now(),
            );
            let (old_splice, new_count) =
                diff_block_splice(&old_items, new_items, &range, text.len());
            self.splice_list_preserving_top(
                old_splice,
                new_count,
                top_was_deleted,
                prev_scroll,
                restored_top_offset,
                after.head,
            );
        }
        // 公式重排依赖已与新文档同步的 `block_tree`、`heights` 与 `list`，必须在块树拼接完成后执行。
        if let Some(prev_math_index) = prev_math_index {
            self.relayout_math_for_index_change(&prev_math_index, cx);
        }
        let tw_auto_center =
            self.editor_settings.typewriter_mode && self.editor_settings.always_keep_caret_in_middle;
        if reveal_after {
            if tw_auto_center {
                // 打字机居中模式下由居中逻辑统一控制滚动，避免与 caret_reveal / anchor 相互抢占导致闪烁跳跃。
                self.typewriter.pending_center = true;
                self.typewriter.reveal_budget = 2;
            } else {
                let table_cell = (!self.editor.source)
                    .then(|| self.table.selected.map(|g| (g.start, g.head)))
                    .flatten();
                self.editor.request_caret_reveal(table_cell);
            }
        }
        if !tw_auto_center
            && edit_touches_top_or_above
            && pre_edit_anchor.is_some_and(|a| a.screen_dy.is_some())
        {
            self.editor.pending_anchor = pre_edit_anchor;
        }
        self.schedule_parse(cx);
        cx.emit(EditorEvent::DocEdited);
        cx.notify();
    }

    /// 估算增量插入区间的初始高度；常规局部编辑精确逐项估算，超大批量插入（> 512 项，如全选删除后撤销）
    /// 走 $O(1)$ 行高快估避免阻塞 UI 主线程，首屏实测与后台解析会自动校准。
    pub(in super::super) fn estimate_splice_heights(
        &self,
        range: Range<usize>,
        width: f32,
    ) -> Vec<f32> {
        const BULK_ESTIMATE_THRESHOLD: usize = 512;
        if range.len() <= BULK_ESTIMATE_THRESHOLD {
            return range.map(|ix| self.estimate_item_height(ix, width)).collect();
        }
        let total = self.editor.list_len();
        let (top_doc_pad, bottom_doc_pad) =
            self.typewriter_padding(self.typewriter.cached_viewport_h.get());
        let line_h = if self.editor.source {
            self.scale.code_line_height()
        } else {
            self.scale.body_line()
        };
        if self.editor.source {
            return range
                .map(|ix| {
                    let top = if ix == 0 { top_doc_pad } else { 0.0 };
                    let bottom = if ix + 1 == total { bottom_doc_pad } else { 0.0 };
                    top + line_h + bottom
                })
                .collect();
        }
        let items = &self.editor.block_tree.items;
        range
            .map(|ix| {
                let top = if ix == 0 { top_doc_pad } else { 0.0 };
                let bottom = if ix + 1 == total { bottom_doc_pad } else { 0.0 };
                let body = items.get(ix).map_or(line_h, |block| {
                    let lines = block.last_line.saturating_sub(block.first_line) + 1;
                    block.gap_before + lines as f32 * line_h
                });
                top + body + bottom
            })
            .collect()
    }

    /// 增量更新高度表与虚拟列表，并在视口首行受影响时维持顶部滚动锚点。
    pub(in super::super) fn splice_list_preserving_top(
        &mut self,
        old_splice: Range<usize>,
        new_count: usize,
        top_was_deleted: bool,
        prev_scroll: ListOffset,
        prev_top_offset: usize,
        after_head: usize,
    ) {
        let width = self.fallback_content_width();
        let new_estimates =
            self.estimate_splice_heights(old_splice.start..old_splice.start + new_count, width);
        self.editor.heights.splice(old_splice.clone(), new_estimates);
        self.editor.list.splice(old_splice.clone(), new_count);
        let restored_top_item = (!top_was_deleted && old_splice.contains(&prev_scroll.item_ix))
            .then(|| self.editor.item_at(prev_top_offset))
            .unwrap_or(prev_scroll.item_ix);
        if let Some(scroll) = spliced_top_scroll(
            &old_splice,
            prev_scroll,
            top_was_deleted,
            restored_top_item,
            self.editor.item_at(after_head),
        ) {
            self.editor.list.scroll_to(scroll);
        }
    }

    /// 在空公式块（`$$\n$$`）、空围栏代码块（` ```\n``` `）或空 Front Matter（`---\n---`）首行插入文本时，
    /// 自动在文本末尾补一个换行，防止单字/多字 IME 提交或粘贴将内容直接黏连到闭合围栏上。
    pub(in super::super) fn protect_empty_closed_block_insert(
        &self,
        range: &Range<usize>,
        text: &str,
    ) -> Option<(String, Selection)> {
        if self.editor.source
            || !range.is_empty()
            || text.is_empty()
            || text.ends_with('\n')
            || text.ends_with('\r')
        {
            return None;
        }
        let close_prefix = (|| {
            if let Some((pumice_core::MathKind::Display, start)) = self.math.edit
                && let Some(formula) = self.math_by_start(start)
                && formula.delimiter != pumice_core::MathDelimiter::Fence
                && self.editor.doc.line_at(formula.open.start)
                    != self.editor.doc.line_at(formula.close.start)
                && formula.content.is_empty()
                && range.start == formula.content.start
            {
                let close_ls = self
                    .editor
                    .doc
                    .line_start(self.editor.doc.line_at(formula.close.start));
                return Some(self.editor.doc.slice(close_ls..formula.close.start));
            }
            if let Some(block) = self
                .editor
                .analysis()
                .and_then(|syntax| syntax.code_block_at(range.start))
                && block.fenced
                && block.content.is_empty()
                && let Some(close) = block
                    .close_line
                    .as_ref()
                    .filter(|close| range.start == close.start)
            {
                let close_ls = self
                    .editor
                    .doc
                    .line_start(self.editor.doc.line_at(close.start));
                return Some(self.editor.doc.slice(close_ls..close.start));
            }
            if let Some(syntax) = self.editor.analysis()
                && syntax.front_matter_body().is_some_and(|body| body.is_empty())
            {
                let line = self.editor.doc.line_at(range.start);
                if line > 0
                    && syntax.front_matter_fence(self.editor.doc.line_start(line))
                    && range.start == self.editor.doc.line_start(line)
                {
                    return Some(String::new());
                }
            }
            None
        })();
        let close_prefix = close_prefix?;
        let nl = self.newline();
        Some((
            format!("{text}{nl}{close_prefix}"),
            Selection::caret(range.start + text.len()),
        ))
    }

    /// 返回当前选区中的单行非空文本（超长或跨行返回 `None`），供查找浮条自动预填。
    pub fn selected_single_line_text(&self) -> Option<String> {
        let range = self.editor.selection.range();
        if range.is_empty() || range.len() > 256 {
            return None;
        }
        let text = self.editor.doc.slice(range);
        (!text.contains(['\r', '\n'])).then_some(text)
    }

    /// 供文内查找替换执行单处或批量连续区间替换（绕过折叠 HTML 选区保护，单次调用对应一步撤销）。
    pub fn replace_find_range(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        selection_override: Option<Selection>,
        reveal_after: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.readonly {
            return false;
        }
        let len = self.editor.doc.len();
        if range.start > range.end
            || range.end > len
            || self.editor.doc.floor_boundary(range.start) != range.start
            || self.editor.doc.floor_boundary(range.end) != range.end
        {
            return false;
        }
        self.replace_with_inner(
            range,
            replacement,
            None,
            selection_override,
            reveal_after,
            false,
            true,
            cx,
        );
        true
    }

    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        let raw_range = self.editor.selection.range();
        if let Some(span) = self.active_cell_span_containing(&raw_range) {
            let range = raw_range.start.clamp(span.start, span.end)
                ..raw_range.end.clamp(span.start, span.end);
            let prev = if range.start > span.start {
                self.editor.doc.slice(span.start..range.start)
            } else {
                String::new()
            };
            let escaped = pumice_core::Table::escape_cell_input(text, &prev, true);
            let after = Selection::caret(range.start + escaped.len());
            self.replace_cell_span(range, &escaped, after, cx);
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&raw_range) {
            self.replace_selection_in_single_table(table_range, raw_range, text, cx);
            return;
        }
        if self.collapsed_html_selection_edit(&raw_range).is_some() {
            self.replace(raw_range, text, cx);
            return;
        }
        if self.active_html_preview_table_block().is_some() {
            self.replace_html_preview_edit(raw_range, text, cx);
            return;
        }
        let range = self.editor.selection.range();
        // 跨表格边界的非空选区键入（含 `(`/`*`/` ` 等自动配对符号）：优先走结构感知跨表编辑，防止包裹撕裂表格管道符。
        if self.try_apply_cross_table_selection_edit(self.editor.selection, text, cx) {
            return;
        }
        // 跨过包裹结构时先保住围栏，避免单字符自动配对直接包裹源选区。
        if !self.editor.source
            && !range.is_empty()
            && !self.editor.is_large_plain_mode()
            && let Some(syntax) = self.editor.analysis()
            && pumice_core::is_wrapped_block_boundary_selection(
                &self.editor.doc.snapshot().to_string(),
                self.editor.selection,
                syntax,
            )
            && self.try_apply_selection_erase(self.editor.selection, text, cx)
        {
            return;
        }
        if let Some((inserted, after)) = self.protect_empty_closed_block_insert(&range, text) {
            self.replace_with_selection(range, &inserted, after, cx);
            return;
        }
        if !self.editor.source && text.chars().count() == 1 {
            let doc = &self.editor.doc;
            let first_line = doc.line_at(range.start);
            let last_line = doc.line_at(range.end);
            let ctx_start = doc.line_start(first_line);
            let ctx_end = doc.line_end(last_line);
            let context = doc.slice(ctx_start..ctx_end);
            let local = Selection {
                anchor: self.editor.selection.anchor - ctx_start,
                head: self.editor.selection.head - ctx_start,
            };
            let head = self.editor.selection.head;
            let head_line_start = doc.line_start(doc.line_at(head));
            let in_literal_block = self.editor.analysis().is_some_and(|syntax| {
                syntax.code_block_at(head).is_some()
                    || head
                        .checked_sub(1)
                        .and_then(|p| syntax.code_block_at(p))
                        .is_some_and(|b| head_line_start < b.range.end)
                    || syntax.front_matter.as_ref().is_some_and(|r| r.contains(&head))
                    || syntax.html_block_at(head).is_some()
                    || {
                        let idx = syntax.math.partition_point(|f| f.range.start <= head);
                        idx > 0 && {
                            let f = &syntax.math[idx - 1];
                            let inside = head < f.range.end;
                            let skipping_inline_close = f.kind == pumice_core::MathKind::Inline
                                && text == "$"
                                && head >= f.close.start
                                && head < f.close.end;
                            inside && !skipping_inline_close
                        }
                    }
                    || syntax
                        .inline_spans_enclosing(head, head, false)
                        .into_iter()
                        .any(|s| {
                            s.kind == MarkdownStyle::Code
                                && s.content.start <= head
                                && head <= s.content.end
                                && !(text == "`" && head == s.content.end)
                        })
            });
            let mut plan = pumice_core::plan_text_input_with(
                &context,
                local,
                text,
                self.effective_edit_options(),
                in_literal_block,
            );
            plan.range = (plan.range.start + ctx_start)..(plan.range.end + ctx_start);
            plan.selection = Selection {
                anchor: plan.selection.anchor + ctx_start,
                head: plan.selection.head + ctx_start,
            };
            // 非包裹型的跨行/容器非空选区覆写输入：走结构感知选区删除再插入，与退格后打字保持 100% 一致。
            if !range.is_empty()
                && plan.range == range
                && plan.replacement == text
                && self.try_apply_selection_erase(self.editor.selection, text, cx)
            {
                return;
            }
            // 空段首次输字：若下一行非空自动补 1 个同容器分隔空行（下一行已是空行则自然向下截取）。
            if range.is_empty()
                && !in_literal_block
                && !self.editor.is_large_plain_mode()
                && !plan.replacement.trim().is_empty()
                && !plan.replacement.ends_with(['\r', '\n'])
            {
                let full_text = self.editor.doc.snapshot().to_string();
                if let Some(sep) = pumice_core::empty_paragraph_trailing_separator(
                    &full_text,
                    range.start,
                    Some(&self.editor.parsed),
                    self.effective_edit_options(),
                ) {
                    plan.replacement.push_str(&sep);
                }
            }
            self.apply_plan(plan, cx);
        } else {
            if !self.editor.source && !self.editor.is_large_plain_mode() {
                if self.try_apply_selection_erase(self.editor.selection, text, cx) {
                    return;
                } else if range.is_empty() && !text.trim().is_empty() && !text.ends_with(['\r', '\n']) {
                    let full_text = self.editor.doc.snapshot().to_string();
                    if let Some(sep) = pumice_core::empty_paragraph_trailing_separator(
                        &full_text,
                        range.start,
                        Some(&self.editor.parsed),
                        self.effective_edit_options(),
                    ) {
                        self.replace_with_selection(
                            range.clone(),
                            &format!("{text}{sep}"),
                            Selection::caret(range.start + text.len()),
                            cx,
                        );
                        return;
                    }
                }
            }
            self.replace(range, text, cx);
        }
    }

    pub fn insert_front_matter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        table::grid_leave(self, window, cx);
        self.clear_composition(cx);
        let nl = self.newline();
        let options = self.markdown_options;
        let parsed;
        let syntax = if let Some(syntax) = self.editor.analysis() {
            syntax
        } else {
            parsed = Markdown::parse_with(&self.editor.doc.snapshot().to_string(), options);
            &parsed
        };
        if syntax.front_matter.is_some() {
            let at = self.editor.doc.line_start(1);
            if syntax.front_matter_fence(at) {
                self.replace_with_selection(at..at, nl, Selection::caret(at), cx);
            } else {
                self.jump(at, window, cx);
            }
        } else {
            self.replace_with_selection(
                0..0,
                &format!("---{nl}{nl}---{nl}"),
                Selection::caret(3 + nl.len()),
                cx,
            );
        }
        self.editor.focus.focus(window);
    }

    pub(in super::super) fn toggle_task(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        let raw = self.editor.doc.slice(range.clone());
        let checked = raw.contains(['x', 'X']);
        let next_checked = !checked;
        let replacement = if next_checked { "[x]" } else { "[ ]" };
        let selection = self.editor.selection;
        self.editor.task_toggle_seq = self.editor.task_toggle_seq.wrapping_add(1);
        self.editor.task_anim = Some((range.start, next_checked, self.editor.task_toggle_seq));

        // 实时模式下 `[ ]` ↔ `[x]` 是等长原地切换，不改变行数、块结构与项高度：
        // 直接原地改文档并更新解析态，跳过 `ListState::splice`、高度表估算覆盖、
        // `anchor_scroll_after_edit` 与后台整表重解析，彻底避免点击复选框时视口跳屏。
        if !self.editor.source && matches!(raw.as_str(), "[ ]" | "[x]" | "[X]") {
            self.clear_composition(cx);
            self.editor.cancel_scroll_animations();
            let prev_revision = self.editor.doc.revision();
            self.editor
                .doc
                .edit(range.clone(), replacement, selection, selection);
            if self.editor.parsed_generation == self.editor.generation {
                self.editor.parsed.set_task_checked(&range, next_checked);
                if self.editor.parsed_revision == prev_revision {
                    self.editor.parsed_revision = self.editor.doc.revision();
                }
            }
            let task_line = self.editor.doc.line_at(range.start);
            let mut invalid_from = self.editor.doc.line_start(task_line.saturating_sub(1));
            if let Some(syntax) = self.editor.analysis()
                && let Some(block) = syntax.blocks_at_line(task_line).next()
            {
                invalid_from = invalid_from.min(block.range.start);
            }
            self.editor.invalidate_shapes_from(invalid_from);
            self.typewriter.last_caret = Some(selection.head);
            cx.emit(EditorEvent::Interacted);
            cx.emit(EditorEvent::DocEdited);
            cx.notify();
            return;
        }

        self.replace_with(
            range.clone(),
            replacement,
            None,
            Some(selection),
            false,
            false,
            cx,
        );
        if self.editor.parsed_generation == self.editor.generation {
            self.editor.parsed.set_task_checked(&range, next_checked);
        }
    }
}
