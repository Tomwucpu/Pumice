//! 编辑器编辑、导航、剪贴板、历史撤销/重做与格式命令执行。

use std::{ops::Range, time::Instant};

use gpui::*;
use pumice_core::{BlockTree, Markdown, Rows, Selection, Style as MarkdownStyle};

use super::{
    EditorEvent, EditorView, layout,
    state::{
        EditorState, SYNC_PARSE_LIMIT, ScrollAnim, code_block_body_lines,
        code_block_copy_range, diff_block_splice, is_hidden_fence_line,
        is_hidden_math_fence_line, spliced_top_scroll,
    },
};
use crate::features::{
    editor::code_block,
    table,
};
use crate::ui::anim;

impl EditorView {
    pub fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.editor.task_anim = None;
        self.replace_with_selection(
            range.clone(),
            text,
            Selection::caret(range.start + text.len()),
            cx,
        );
    }

    pub fn replace_with_selection(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        self.editor.task_anim = None;
        self.replace_with(range, text, None, Some(selection), true, false, cx);
    }

    pub(crate) fn replace_table(
        &mut self,
        range: Range<usize>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let mut scroll = self.editor.list.logical_scroll_top();
        let next_range = range.start..range.start + text.len();
        self.replace_with(range, text, Some(next_range), None, false, false, cx);
        let max_row = self.editor.rows.count(&self.editor.doc).saturating_sub(1);
        if scroll.item_ix > max_row {
            scroll.item_ix = max_row;
            scroll.offset_in_item = px(0.);
        }
        self.editor.list.scroll_to(scroll);
    }

    /// 整表替换并精确设置编辑后选区/光标（用于表格跨格连续文本编辑、删除与格式应用）。
    pub(super) fn replace_table_with_selection(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        let mut scroll = self.editor.list.logical_scroll_top();
        let next_range = range.start..range.start + text.len();
        self.editor.task_anim = None;
        self.replace_with(
            range,
            text,
            Some(next_range),
            Some(selection),
            true,
            false,
            cx,
        );
        let max_row = self.editor.rows.count(&self.editor.doc).saturating_sub(1);
        if scroll.item_ix > max_row {
            scroll.item_ix = max_row;
            scroll.offset_in_item = px(0.);
        }
        self.editor.list.scroll_to(scroll);
        table::sync_table_after_selection_change(self);
    }

    /// 非空选区完全落在同一张实时渲染 GFM 表格内时，返回该表格在文档中的字节范围。
    pub(super) fn single_table_for_range(&self, range: &Range<usize>) -> Option<Range<usize>> {
        if self.editor.source || range.is_empty() {
            return None;
        }
        // 整篇文档恰好是一张表时，正文全选已退出表格编辑态。
        if !self.readonly
            && range.start == 0
            && range.end == self.editor.doc.len()
            && !self.table.is_active()
        {
            return None;
        }
        let syntax = self.editor.view_syntax()?;
        let t = syntax
            .tables
            .iter()
            .find(|t| t.start <= range.start && range.end <= t.end)?;
        if self.table.source_tables.contains(&t.start) {
            return None;
        }
        Some(t.clone())
    }

    /// 当实时模式选区完全落在当前活跃单元格内时，返回该单元格的文档字节跨度。
    pub(super) fn active_cell_span_containing(&self, range: &Range<usize>) -> Option<Range<usize>> {
        if self.editor.source || !self.table.is_active() {
            return None;
        }
        let span = self.table.active_span.as_ref()?;
        (range.start >= span.start && range.end <= span.end).then(|| span.clone())
    }

    /// 保护表结构 `|` 与分隔行，在单张表格的跨格连续选区内执行替换或删除。
    pub(super) fn replace_selection_in_single_table(
        &mut self,
        table_range: Range<usize>,
        range: Range<usize>,
        replacement: &str,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || table_range.end > self.editor.doc.len() {
            return;
        }
        let source = self.editor.doc.slice(table_range.clone());
        let Some((next_src, next_caret)) = pumice_core::Table::replace_selection_in_table(
            &source,
            table_range.start,
            range,
            replacement,
        ) else {
            return;
        };
        if next_src != source {
            self.replace_table_with_selection(
                table_range,
                &next_src,
                Selection::caret(next_caret),
                cx,
            );
        }
    }

    /// 保护表结构 `|`，在单张表格的跨格连续选区内逐格应用行内格式命令并保留合并后的选区范围。
    fn format_selection_in_single_table(
        &mut self,
        table_range: Range<usize>,
        range: Range<usize>,
        cmd: pumice_core::FormatCmd,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.readonly || table_range.end > self.editor.doc.len() {
            return false;
        }
        let source = self.editor.doc.slice(table_range.clone());
        let Some((next_src, next_sel)) = pumice_core::Table::format_selection_in_table(
            &source,
            table_range.start,
            range,
            cmd,
            self.markdown_options,
        ) else {
            return false;
        };
        let after = Selection {
            anchor: next_sel.start,
            head: next_sel.end,
        };
        self.replace_table_with_selection(table_range, &next_src, after, cx);
        true
    }

    /// 表格单格内局部编辑：直接修改主 `Document` 字节区间并同步平移 `selected.end` / `active_span`，
    /// 保持 `locked_widths` 不变，避免每次键入重排整张表格。
    pub(crate) fn replace_cell_span(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        let mut scroll = self.editor.list.logical_scroll_top();
        let updated_table = self.table.selected.map(|sel| {
            let delta = text.len() as isize - range.len() as isize;
            let next_end = (sel.end as isize + delta).max(sel.start as isize) as usize;
            sel.start..next_end
        });
        self.editor.task_anim = None;
        self.replace_with(range, text, updated_table, Some(selection), true, false, cx);
        let max_row = self.editor.rows.count(&self.editor.doc).saturating_sub(1);
        if scroll.item_ix > max_row {
            scroll.item_ix = max_row;
            scroll.offset_in_item = px(0.);
        }
        self.editor.list.scroll_to(scroll);
    }

    /// 判断某行是否为 `Shift+Enter` 软换行后尚未键入正文的临时空续行（含引用内纯缩进续行）。
    pub(super) fn line_is_soft_break_blank(doc: &pumice_core::Document, line: usize) -> bool {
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
    pub(super) fn is_owned_indented_list_blank_line(&self, line: usize) -> bool {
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
        super::render::soft_break_list_alignment(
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

    fn replace_with(
        &mut self,
        range: Range<usize>,
        text: &str,
        updated_table: Option<Range<usize>>,
        selection_override: Option<Selection>,
        reveal_after: bool,
        is_soft_break: bool,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let html_replacement;
        let (range, text, selection_override) =
            if let Some(block) = self.collapsed_html_selection_edit(&range) {
                let safe_edit = if range == self.editor.selection.range()
                    && block.start <= range.start
                    && range.end <= block.end
                {
                    super::html_edit::replace_html_selection(
                        &self.editor.doc.slice(block.clone()),
                        range.start - block.start..range.end - block.start,
                        text,
                    )
                } else {
                    None
                };
                let Some((replacement, caret)) = safe_edit else {
                    self.reveal_html_edit_selection(block.start, cx);
                    return;
                };
                html_replacement = replacement;
                let after = Selection::caret(block.start + caret);
                (block, html_replacement.as_str(), Some(after))
            } else {
                (range, text, selection_override)
            };
        self.focus_scroll_suspended = false;
        self.clear_composition(cx);
        self.editor.cancel_scroll_animations();
        if !self.markdown_settings.code_line_wrapping {
            self.code_content_w.borrow_mut().clear();
        }
        cx.emit(EditorEvent::Interacted);
        self.editor.caret_on = true;
        let before = self.editor.selection;
        let after = selection_override.unwrap_or_else(|| Selection::caret(range.start + text.len()));
        let prev_top_offset = self.editor.top_offset();
        let prev_scroll = self.editor.list.logical_scroll_top();
        let top_was_deleted =
            !range.is_empty() && prev_top_offset >= range.start && prev_top_offset <= range.end;
        let before_pad = if self.editor.source {
            0.
        } else {
            self.editor
                .tree()
                .items
                .get(self.editor.item_at(range.start))
                .map_or(0., |block| block.gap_before)
        };
        let first = self.editor.doc.line_at(range.start);
        let last = self.editor.doc.line_at(range.end);
        let same_line = first == last && !text.contains(['\r', '\n']);
        let old_count = self.editor.doc.line_count();
        let first_row = self.editor.rows.first(first);
        let last_row = self.editor.rows.first(last + 1);
        self.editor.open_details = self
            .editor
            .open_details
            .iter()
            .filter_map(|&start| {
                if start < range.start {
                    Some(start)
                } else if start >= range.end {
                    Some(start - range.len() + text.len())
                } else {
                    None
                }
            })
            .collect();
        self.math_edit = self.math_edit.and_then(|(kind, start)| {
            if start <= range.start {
                Some((kind, start))
            } else if start >= range.end {
                Some((kind, start - range.len() + text.len()))
            } else {
                None
            }
        });
        {
            let mut previews = self.math_previews.borrow_mut();
            if !previews.is_empty() {
                let shifted = std::mem::take(&mut *previews)
                    .into_iter()
                    .filter_map(|(start, state)| {
                        if start <= range.start {
                            Some((start, state))
                        } else if start >= range.end {
                            Some((start - range.len() + text.len(), state))
                        } else {
                            None
                        }
                    })
                    .collect();
                *previews = shifted;
            }
        }
        self.diagram_edit = self.diagram_edit.and_then(|start| {
            if start <= range.start {
                Some(start)
            } else if start >= range.end {
                Some(start - range.len() + text.len())
            } else {
                None
            }
        });
        self.footnote_tip_timer.take();
        self.footnote_tip = None;
        self.emoji_edit = self.emoji_edit.and_then(|start| {
            if start <= range.start {
                Some(start)
            } else if start >= range.end {
                Some(start - range.len() + text.len())
            } else {
                None
            }
        });
        self.html_edit = self.html_edit.and_then(|start| {
            if start <= range.start {
                Some(start)
            } else if start >= range.end {
                Some(start - range.len() + text.len())
            } else {
                None
            }
        });
        self.source_reveals
            .borrow_mut()
            .shift_edit(range.clone(), text.len());
        {
            let mut previews = self.html_previews.borrow_mut();
            if !previews.is_empty() {
                let shifted = std::mem::take(&mut *previews)
                    .into_iter()
                    .filter_map(|(start, state)| {
                        if start <= range.start {
                            Some((start, state))
                        } else if start >= range.end {
                            Some((start - range.len() + text.len(), state))
                        } else {
                            None
                        }
                    })
                    .collect();
                *previews = shifted;
            }
        }
        {
            let mut previews = self.diagram_previews.borrow_mut();
            if !previews.is_empty() {
                let shifted = std::mem::take(&mut *previews)
                    .into_iter()
                    .filter_map(|(start, state)| {
                        if start <= range.start {
                            Some((start, state))
                        } else if start >= range.end {
                            Some((start - range.len() + text.len(), state))
                        } else {
                            None
                        }
                    })
                    .collect();
                *previews = shifted;
            }
        }
        let cell_updated_table = if updated_table.is_none()
            && !self.editor.source
            && let Some(sel) = self.table.selected
            && let Some(span) = &self.table.active_span
            && range.start >= span.start
            && range.end <= span.end
        {
            let delta = text.len() as isize - range.len() as isize;
            let next_end = (sel.end as isize + delta).max(sel.start as isize) as usize;
            Some(sel.start..next_end)
        } else {
            updated_table
        };
        if let Some(ref next_table) = cell_updated_table
            && !self.editor.source
            && let Some(sel) = &mut self.table.selected
            && sel.start == next_table.start
        {
            sel.end = next_table.end;
            if let Some(span) = &mut self.table.active_span
                && range.start >= span.start
                && range.end <= span.end
            {
                let delta = text.len() as isize - range.len() as isize;
                span.end = (span.end as isize + delta).max(span.start as isize) as usize;
            }
        }
        let updated_table = cell_updated_table;
        self.editor.doc.edit(range.clone(), text, before, after);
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
                prev_top_offset,
                after.head,
            );
        }
        self.editor.shapes.borrow_mut().clear();
        let large_plain = self.editor.is_large_plain_mode();
        if !large_plain {
            self.sync_parse_after_edit(cx);
            if !self.editor.source
                && !is_soft_break
                && self.editor.soft_break_line.is_none()
                && after.range().is_empty()
                && self.is_owned_indented_list_blank_line(after_line)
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
                    prev_top_offset,
                    after.head,
                );
            }
        } else {
            let old_items = if self.editor.source {
                Vec::new()
            } else {
                std::mem::take(&mut self.editor.block_tree.items)
            };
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
            if !self.editor.source {
                let new_items = &self.editor.block_tree.items;
                let (old_splice, new_count) =
                    diff_block_splice(&old_items, new_items, &range, text.len());
                self.splice_list_preserving_top(
                    old_splice,
                    new_count,
                    top_was_deleted,
                    prev_scroll,
                    prev_top_offset,
                    after.head,
                );
            }
        }
        let tw_auto_center =
            self.editor_settings.typewriter_mode && self.editor_settings.always_keep_caret_in_middle;
        if reveal_after {
            if tw_auto_center {
                // 打字机居中模式下由居中逻辑统一控制滚动，避免与 pending_reveal / anchor 相互抢占导致闪烁跳跃。
                self.pending_typewriter_center = true;
                self.typewriter_reveal_budget = 2;
            } else {
                self.editor.pending_reveal = Some(after.head);
            }
        }
        if !tw_auto_center {
            self.anchor_scroll_after_edit(before_pad, cx);
        }
        self.schedule_parse(cx);
        cx.emit(EditorEvent::DocEdited);
        cx.notify();
    }

    /// 增量更新高度表与虚拟列表，并在视口首行受影响时维持顶部滚动锚点。
    pub(super) fn splice_list_preserving_top(
        &mut self,
        old_splice: Range<usize>,
        new_count: usize,
        top_was_deleted: bool,
        prev_scroll: ListOffset,
        prev_top_offset: usize,
        after_head: usize,
    ) {
        let width = self.fallback_content_width();
        let new_estimates: Vec<f32> = (old_splice.start..old_splice.start + new_count)
            .map(|ix| self.estimate_item_height(ix, width))
            .collect();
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
        let range = self.editor.selection.range();
        if !self.editor.source
            && range.is_empty()
            && !text.ends_with('\n')
            && !text.ends_with('\r')
            && let Some((pumice_core::MathKind::Display, start)) = self.math_edit
            && let Some(formula) = self.math_by_start(start)
            && formula.delimiter != pumice_core::MathDelimiter::Fence
            && self.editor.doc.line_at(formula.open.start)
                != self.editor.doc.line_at(formula.close.start)
            && formula.content.is_empty()
            && range.start == formula.content.start
        {
            // 空公式块首字符输入补一个换行，避免内容紧贴闭合 $$ 破坏公式结构。
            let nl = self.newline();
            let inserted = format!("{text}{nl}");
            self.replace_with_selection(
                range.clone(),
                &inserted,
                Selection::caret(range.start + text.len()),
                cx,
            );
            return;
        }
        if !self.editor.source
            && range.is_empty()
            && !text.ends_with('\n')
            && !text.ends_with('\r')
            && let Some(block) = self
                .editor
                .analysis()
                .and_then(|syntax| syntax.code_block_at(range.start))
            && block.fenced
            && block.content.is_empty()
            && block
                .close_line
                .as_ref()
                .is_some_and(|close| range.start == close.start)
        {
            let nl = self.newline();
            let inserted = format!("{text}{nl}");
            self.replace_with_selection(
                range.clone(),
                &inserted,
                Selection::caret(range.start + text.len()),
                cx,
            );
            return;
        }
        if !self.editor.source
            && range.is_empty()
            && !text.ends_with('\n')
            && !text.ends_with('\r')
            && let Some(syntax) = self.editor.analysis()
            && syntax.front_matter_body().is_some_and(|body| body.is_empty())
            && let line = self.editor.doc.line_at(range.start)
            && line > 0
            && syntax.front_matter_fence(self.editor.doc.line_start(line))
            && range.start == self.editor.doc.line_start(line)
        {
            let nl = self.newline();
            let inserted = format!("{text}{nl}");
            self.replace_with_selection(
                range.clone(),
                &inserted,
                Selection::caret(range.start + text.len()),
                cx,
            );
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
            let in_literal_block = self.editor.analysis().is_some_and(|syntax| {
                syntax.code_block_at(head).is_some()
                    || syntax.code_block_at(head.saturating_sub(1)).is_some()
                    || syntax.front_matter.as_ref().is_some_and(|r| r.contains(&head))
                    || syntax.html_block_at(head).is_some()
                    || syntax
                        .math
                        .iter()
                        .any(|f| f.range.start <= head && head <= f.range.end)
                    || syntax.inline_spans.iter().any(|s| {
                        s.kind == MarkdownStyle::Code
                            && s.content.start <= head
                            && head <= s.content.end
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
            self.apply_plan(plan, cx);
        } else {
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

    pub fn insert_code_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        table::grid_leave(self, window, cx);
        self.clear_composition(cx);
        let range = self.editor.selection.range();
        let nl = self.newline();
        let line = self.editor.doc.line_at(range.start);
        let at_line_start = range.start == self.editor.doc.line_start(line);
        let prefix = if at_line_start { "" } else { nl };
        let snippet = format!("{prefix}```{nl}{nl}```{nl}");
        let caret = range.start + prefix.len() + 3 + nl.len();
        self.replace_with_selection(range, &snippet, Selection::caret(caret), cx);
        self.editor.focus.focus(window);
    }

    pub(super) fn toggle_task(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        let checked = self.editor.doc.slice(range.clone()).contains(['x', 'X']);
        let next_checked = !checked;
        let selection = self.editor.selection;
        self.editor.task_toggle_seq = self.editor.task_toggle_seq.wrapping_add(1);
        self.editor.task_anim = Some((range.start, next_checked, self.editor.task_toggle_seq));
        self.replace_with(
            range.clone(),
            if next_checked { "[x]" } else { "[ ]" },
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

    pub fn jump(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_footnote_tip(cx);
        self.jump_with(offset, false, true, window, cx);
    }

    pub(super) fn clear_footnote_tip(&mut self, cx: &mut Context<Self>) {
        self.footnote_tip_timer.take();
        if self.footnote_tip.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn schedule_footnote_tip_hide(&mut self, cx: &mut Context<Self>) {
        self.footnote_tip_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.footnote_tip.as_ref().is_some_and(|tip| {
                    !tip.hovered_ref
                        && !tip.hovered_card
                        && !tip.dragging
                        && tip.selection.as_ref().is_none_or(|r| r.is_empty())
                }) {
                    this.footnote_tip = None;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn footnote_ref_bounds(&self, ref_range: &Range<usize>) -> Option<Bounds<Pixels>> {
        let layouts = self.editor.layouts.borrow();
        let (_, row) = layouts.range(..=ref_range.start).next_back()?;
        row.source_span_bounds(ref_range)
    }

    pub(super) fn jump_to_footnote_def(
        &mut self,
        fref: pumice_core::FootnoteRefSpan,
        anchor: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(def) = self.editor.parsed.footnote_def_by_key(&fref.key).cloned() {
            let target = def.content.end.max(def.content.start);
            self.jump(target, window, cx);
            return;
        }
        if let Some(bounds) = anchor {
            self.footnote_tip_timer.take();
            let raw_label = self.editor.doc.slice(fref.label.clone());
            self.footnote_tip = Some(super::FootnoteTipState {
                ref_range: fref.range,
                raw_label,
                key: fref.key,
                anchor: bounds,
                hovered_ref: true,
                hovered_card: false,
                text: std::rc::Rc::new(std::cell::RefCell::new(SharedString::default())),
                layout: std::rc::Rc::new(std::cell::RefCell::new(None)),
                selection: None,
                dragging: false,
                drag_anchor: 0,
                focus: cx.focus_handle(),
            });
            cx.notify();
        }
    }

    pub(super) fn insert_missing_footnote_def(
        &mut self,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        table::grid_leave(self, window, cx);
        self.clear_composition(cx);
        self.clear_footnote_tip(cx);
        let nl = self.newline();
        let doc_len = self.editor.doc.len();
        let (insert_at, prefix) = if let Some(last_def) = self.editor.parsed.footnote_defs.last() {
            let line = self.editor.doc.line_at(last_def.range.end.min(doc_len));
            let line_end = self.editor.doc.line_end(line);
            (line_end, nl)
        } else {
            let tail_start = doc_len.saturating_sub(4);
            let tail = self.editor.doc.slice(tail_start..doc_len);
            let prefix = if doc_len == 0 || tail.ends_with("\n\n") || tail.ends_with("\r\n\r\n") {
                ""
            } else if tail.ends_with('\n') {
                nl
            } else {
                if nl == "\r\n" { "\r\n\r\n" } else { "\n\n" }
            };
            (doc_len, prefix)
        };
        let snippet = format!("{prefix}[^{label}]: ");
        let caret = insert_at + snippet.len();
        self.replace_with_selection(insert_at..insert_at, &snippet, Selection::caret(caret), cx);
        self.jump_with(caret, false, false, window, cx);
    }

    pub fn jump_top(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.jump_with(offset, true, true, window, cx);
    }

    /// 仅将目标偏移平滑滚动到视口顶部，保持编辑器原有光标与选区不动，同时将焦点交回编辑器。
    pub fn scroll_top_preserving_caret(
        &mut self,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_with(offset, true, false, window, cx);
    }

    /// 点击 `[TOC]` 卡片中的标题：若原光标恰在该 `[TOC]` 行上则同步迁出光标，避免聚焦后卡片塌缩为源码。
    pub fn jump_from_toc(
        &mut self,
        toc_line: usize,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (doc, sel) = self.editor.view();
        let move_caret = doc.line_at(sel.head) == toc_line;
        self.jump_with(offset, true, move_caret, window, cx);
    }

    /// 点击 `[TOC]` 卡片非链接区域：定位光标到 `[TOC]` 行并聚焦以进入源码编辑态。
    pub fn focus_toc_source(
        &mut self,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            self.focus_scroll_suspended = false;
            let offset = self.editor.doc.floor_boundary(offset);
            self.preview_focus_range = Some(offset..offset);
            cx.notify();
            return;
        }
        let offset = self.editor.doc.floor_boundary(offset);
        self.editor.cancel_scroll_animations();
        table::grid_leave(self, window, cx);
        self.clear_composition(cx);
        self.selected_picture = None;
        self.editor.place_caret(offset, false);
        self.sync_editing_guard_on_cursor_move(cx);
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn is_offset_comfortably_visible(&self, target_item: usize, offset: usize) -> bool {
        let vp = self.editor.list.viewport_bounds();
        let vp_h = f32::from(vp.size.height);
        if vp_h <= 1.0 {
            return false;
        }
        let margin = px((vp_h * 0.10).clamp(24.0, 64.0));
        let Some(bounds) = self.editor.list.bounds_for_item(target_item) else {
            return false;
        };
        if bounds.size.height <= vp.size.height {
            return bounds.top() >= vp.top() + margin && bounds.bottom() <= vp.bottom() - margin;
        }
        if let Some((caret_top, line_h)) = self
            .editor
            .layouts
            .borrow()
            .range(..=offset)
            .next_back()
            .and_then(|(_, g)| g.position(offset).map(|p| (p.y, g.line_height)))
        {
            return caret_top >= vp.top() + margin
                && caret_top + line_h <= vp.bottom() - margin;
        }
        false
    }

    fn estimated_in_item_y(&self, target_item: usize, offset: usize) -> f32 {
        if self.editor.source {
            return 0.0;
        }
        let Some(block) = self.editor.tree().items.get(target_item) else {
            return 0.0;
        };
        let span_lines = block.last_line.saturating_sub(block.first_line) + 1;
        if span_lines <= 1 {
            return 0.0;
        }
        let line = self.editor.doc.line_at(offset);
        let rel = line.saturating_sub(block.first_line).min(span_lines - 1);
        let ratio = rel as f32 / span_lines as f32;
        self.editor.heights.height(target_item).unwrap_or(0.0) * ratio
    }

    fn jump_with(
        &mut self,
        offset: usize,
        top: bool,
        move_caret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        table::grid_leave(self, window, cx);
        let offset = self.editor.doc.floor_boundary(offset);
        self.focus_scroll_suspended = false;
        if self.readonly {
            self.preview_focus_range = Some(offset..offset);
        } else if move_caret {
            self.editor.place_caret(offset, false);
        }
        self.sync_visible_heights();
        let target_item = self.editor.item_at(offset);
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        let max_scroll = self.editor.estimated_max_scroll(viewport_h);
        let start_y = self.editor.estimated_scroll_y().clamp(0.0, max_scroll);
        if top {
            let target_y = (max_scroll > 1.0)
                .then(|| self.editor.estimated_item_top(target_item))
                .flatten()
                .map(|y| y.clamp(0.0, max_scroll));
            if let Some(target_y) = target_y.filter(|&y| (y - start_y).abs() > 1.0) {
                self.editor.wheel_scroll.cancel();
                self.editor.last_scroll_probe = None;
                self.editor.scroll_anim = Some(ScrollAnim {
                    start_y,
                    target_y,
                    target_item: Some(target_item),
                    target_bias_y: 0.0,
                    started: Instant::now(),
                    duration: anim::SCROLL_JUMP,
                });
                self.wake_scrollbar(cx);
            } else {
                self.editor.cancel_scroll_animations();
                let list_offset = self
                    .editor
                    .clamped_top_scroll_offset(target_item, viewport_h);
                self.editor.list.scroll_to(list_offset);
            }
        } else if !self.is_offset_comfortably_visible(target_item, offset) {
            let in_item_y = self.estimated_in_item_y(target_item, offset);
            let target_bias_y = in_item_y - viewport_h * 0.35;
            let target_y = (max_scroll > 1.0)
                .then(|| self.editor.estimated_item_top(target_item))
                .flatten()
                .map(|y| (y + target_bias_y).clamp(0.0, max_scroll));
            if let Some(target_y) = target_y.filter(|&y| (y - start_y).abs() > 1.0) {
                self.editor.wheel_scroll.cancel();
                self.editor.last_scroll_probe = None;
                self.editor.scroll_anim = Some(ScrollAnim {
                    start_y,
                    target_y,
                    target_item: Some(target_item),
                    target_bias_y,
                    started: Instant::now(),
                    duration: anim::SCROLL_JUMP,
                });
                self.wake_scrollbar(cx);
            } else {
                self.editor.cancel_scroll_animations();
                self.editor.reveal(offset);
            }
        } else {
            self.editor.cancel_scroll_animations();
        }
        if move_caret {
            self.sync_editing_guard_on_cursor_move(cx);
        }
        self.editor.focus.focus(window);
        cx.notify();
    }

    pub(super) fn live_content_start(&self, line: usize) -> usize {
        let start = self.editor.doc.line_start(line);
        if self.editor.source {
            return start;
        }
        let Some(syntax) = self.editor.analysis() else {
            return start;
        };
        let end = self.editor.doc.line_end(line);
        let text = self.editor.doc.slice(start..end);
        if self.editor_settings.expand_simple_block
            && let Some(prefix) = syntax.heading_prefix_range(start, &text)
        {
            return prefix.start;
        }
        let mut pos = syntax.live_content_start(start, &text);
        if let Some(code) = syntax
            .code_block_at(start)
            .or_else(|| syntax.code_block_at(end.saturating_sub(1).max(start)))
            .filter(|b| b.fenced && start >= b.content.start && start < b.content.end)
        {
            pos = pos.max(syntax.code_line_content_start(code, start, end));
        }
        if (self.editor.soft_break_line == Some(line)
            || pumice_core::blocks::is_indented_list_blank_line(&text))
            && let Some((_, hide)) = super::render::soft_break_list_alignment(
                &self.editor.doc,
                syntax,
                line,
                &text,
                start,
                end,
                None,
            )
        {
            pos = pos.max(hide.end.min(end));
        }
        pos
    }

    pub(super) fn is_live_hidden_line(&self, line: usize) -> bool {
        if self.editor.source {
            return false;
        }
        if self.editor.soft_break_line == Some(line)
            && Self::line_is_soft_break_blank(&self.editor.doc, line)
        {
            return false;
        }
        layout::is_live_hidden_line(self.editor.analysis(), &self.editor.doc, line)
    }

    pub(super) fn next_visible_line(&self, mut line: usize, forward: bool) -> Option<usize> {
        let total = self.editor.doc.line_count();
        loop {
            if forward {
                line += 1;
                if line >= total {
                    return None;
                }
            } else {
                line = line.checked_sub(1)?;
            }
            if !self.is_live_hidden_line(line) {
                return Some(line);
            }
        }
    }

    pub(super) fn normalize_live_caret(&mut self) {
        if self.editor.source || self.table.is_active() {
            return;
        }
        let Some(syntax) = self.editor.analysis() else {
            return;
        };
        let doc = &self.editor.doc;
        let head = self.editor.selection.head;
        let line = doc.line_at(head);
        if syntax.front_matter_fence(doc.line_start(line))
            && let Some(body) = syntax.front_matter_body()
            && !body.is_empty()
            && self.editor.selection.range().is_empty()
        {
            let next = if line == 0 {
                body.start
            } else {
                doc.line_end(line - 1)
            };
            self.editor.move_to(next, false);
            return;
        }
        // 块级公式的 $$ 定界行在实时预览中隐藏，光标落入时跳至正文首/末。
        let editing_empty_math = self
            .editing_display_math()
            .is_some_and(|formula| formula.content.is_empty());
        let math_fence = syntax
            .math
            .iter()
            .find(|formula| is_hidden_math_fence_line(doc, formula, line))
            .cloned();
        if let Some(block) = syntax.code_block_at(head)
            && block.fenced
            && is_hidden_fence_line(doc, block, line)
        {
            let open_line = doc.line_at(block.open_line.start);
            let next = if line == open_line {
                if !block.content.is_empty() {
                    block.content.start
                } else {
                    block.close_line.as_ref().map_or(head, |c| c.start)
                }
            } else {
                let (_, last) = code_block_body_lines(doc, block);
                doc.line_end(last)
            };
            if self.editor.selection.range().is_empty() {
                self.editor.selection = Selection::caret(next);
            } else {
                self.editor.selection.head = next;
            }
        }

        if let Some(formula) = math_fence
            && !editing_empty_math
        {
            let open_line = doc.line_at(formula.open.start);
            let close_line = doc.line_at(formula.close.start);
            let next = if line == open_line {
                if !formula.content.is_empty() {
                    Some(formula.content.start)
                } else {
                    None
                }
            } else if !formula.content.is_empty() {
                let first = doc.line_at(formula.content.start);
                let last = close_line.saturating_sub(1).max(first);
                Some(doc.line_end(last))
            } else {
                None
            };
            if let Some(next) = next
                && self.editor.selection.range().is_empty()
            {
                self.editor.selection = Selection::caret(next);
            } else if let Some(next) = next {
                self.editor.selection.head = next;
            }
        }

        if self.editor.selection.range().is_empty() {
            let head = self.editor.selection.head;
            let in_rendered_table = self.editor.analysis().is_some_and(|syntax| {
                syntax.tables.iter().any(|t| {
                    t.contains(&head) && !self.table.source_tables.contains(&t.start)
                })
            });
            let cur = self.editor.doc.line_at(head);
            if !editing_empty_math && !in_rendered_table && self.is_live_hidden_line(cur) {
                // 若紧邻上方存在同一空行段内的可见空段（如文末孤立单换行），优先归位到该空段；
                // 否则优先向下归位到下一可见行首，无下文时向上归位到上一可见行尾。
                let target = if cur > 0
                    && self.editor.doc.is_blank_line(cur)
                    && self.editor.doc.is_blank_line(cur - 1)
                    && !self.is_live_hidden_line(cur - 1)
                {
                    Some((cur - 1, false))
                } else if let Some(down) = self.next_visible_line(cur, true) {
                    Some((down, true))
                } else {
                    self.next_visible_line(cur, false).map(|up| (up, false))
                };
                if let Some((target_line, forward)) = target {
                    let next = if forward {
                        self.live_content_start(target_line)
                    } else {
                        self.editor
                            .doc
                            .line_end(target_line)
                            .max(self.live_content_start(target_line))
                    };
                    self.editor.selection = Selection::caret(next);
                    return;
                }
            }
            let min_col = self.live_content_start(cur);
            if self.editor.selection.head < min_col {
                self.editor.selection = Selection::caret(min_col);
            }
        }
    }

    pub(super) fn handle_soft_break(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        let nl = self.newline();
        let range = self.editor.selection.range();
        if let Some(table_range) = self.single_table_for_range(&range) {
            self.replace_selection_in_single_table(table_range, range, nl, cx);
            return;
        }
        if self.editor.source
            || self
                .math_at(self.editor.selection.head)
                .is_some_and(|formula| formula.kind == pumice_core::MathKind::Display)
            || self.html_block_at(self.editor.selection.head).is_some()
        {
            self.insert(nl, cx);
            return;
        }
        let text = self.editor.doc.snapshot().to_string();
        let plan = pumice_core::plan_enter_with(
            &text,
            self.editor.selection,
            &self.editor.parsed,
            true,
            self.effective_edit_options(),
        );
        if plan.range.is_empty() && plan.replacement.is_empty() {
            self.editor.selection = plan.selection;
            self.editor.reveal(plan.selection.head);
            cx.notify();
        } else {
            self.editor.task_anim = None;
            self.replace_with(
                plan.range,
                &plan.replacement,
                None,
                Some(plan.selection),
                true,
                true,
                cx,
            );
            self.editor.expanded_inline = plan.expand_owner;
        }
    }

    /// 结合当前「默认代码块语言」「触发时机」与窗口内 `last_code_lang` 生成本次编辑的 `EditOptions`。
    pub(super) fn effective_edit_options(&self) -> pumice_core::EditOptions {
        use pumice_storage::{DEFAULT_CODE_LANG_LAST_USED, DefaultCodeLangTrigger};
        let mut opts = self.edit_options.clone();
        let raw_default = self.markdown_settings.default_code_lang.trim();
        let resolved_lang = if raw_default == DEFAULT_CODE_LANG_LAST_USED {
            self.last_code_lang.clone()
        } else if !raw_default.is_empty() {
            Some(raw_default.to_owned())
        } else {
            None
        };
        match self.markdown_settings.default_code_lang_option {
            DefaultCodeLangTrigger::Markdown => {
                opts.default_code_lang_markdown = resolved_lang;
                opts.default_code_lang_menubar = None;
            }
            DefaultCodeLangTrigger::Menubar => {
                opts.default_code_lang_markdown = None;
                opts.default_code_lang_menubar = resolved_lang;
            }
            DefaultCodeLangTrigger::Both => {
                opts.default_code_lang_markdown = resolved_lang.clone();
                opts.default_code_lang_menubar = resolved_lang;
            }
        }
        opts
    }

    pub(super) fn handle_enter(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        if self.commit_emoji_suggest(None, None, cx) {
            return;
        }
        if self.commit_fence_suggest(None, true, None, cx) {
            return;
        }
        let nl = self.newline();
        if self.editor.source {
            self.insert(nl, cx);
            return;
        }
        if self.handle_math_enter(cx) {
            return;
        }
        if self.html_block_at(self.editor.selection.head).is_some() {
            self.insert(nl, cx);
            return;
        }
        // 空闭合代码块（` ```\n``` `）占位行回车：展开为 2 行空行并将光标落在第 2 行，与 ` ```\n\n``` ` 体验完全一致。
        let selection = self.editor.selection;
        let head = selection.head;
        if selection.range().is_empty()
            && let Some(block) = self
                .editor
                .analysis()
                .and_then(|syntax| syntax.code_block_at(head))
            && block.fenced
            && block.content.is_empty()
            && block.close_line.as_ref().is_some_and(|c| head == c.start)
        {
            let inserted = format!("{nl}{nl}");
            self.replace_with_selection(
                head..head,
                &inserted,
                Selection::caret(head + nl.len()),
                cx,
            );
            return;
        }
        // 若当前行是带显式语言的围栏触发行（含列表同行 `- ```rust` 与任意缩进续行），记忆为窗口最近使用语言。
        if selection.range().is_empty() {
            let line = self.editor.doc.line_at(head);
            let ls = self.editor.doc.line_start(line);
            let le = self.editor.doc.line_end(line);
            if head == le {
                let raw_line = self.editor.doc.slice(ls..le);
                let after_container = pumice_core::parse_prefix(&raw_line)
                    .filter(|p| p.task.is_none())
                    .map_or(raw_line.as_str(), |p| &raw_line[p.content..]);
                let trimmed = after_container.trim_start_matches([' ', '\t']);
                if let Some(ch) = trimmed.chars().next()
                    && (matches!(ch, '`' | '~')
                        || (self.edit_options.remap_cjk_punctuation && ch == '·'))
                {
                    let count = trimmed.chars().take_while(|&c| c == ch).count();
                    if count >= 3 {
                        let info = trimmed[count * ch.len_utf8()..].trim();
                        if !info.is_empty() && !info.contains(ch) {
                            if let Some(first) = info.split_whitespace().next()
                                && !first.eq_ignore_ascii_case("plain")
                            {
                                self.last_code_lang = Some(first.to_owned());
                            }
                        }
                    }
                }
            }
        }
        let text = self.editor.doc.snapshot().to_string();
        let plan = pumice_core::plan_enter_with(
            &text,
            self.editor.selection,
            &self.editor.parsed,
            false,
            self.effective_edit_options(),
        );
        self.apply_plan(plan, cx);
    }

    /// 引用链接/脚注定义内按 `Tab`/`Shift+Tab` 在字段间跳转并选中目标字段（对齐 Typora）。
    pub(super) fn navigate_def_field(&mut self, backward: bool, cx: &mut Context<Self>) -> bool {
        if self.editor.source {
            return false;
        }
        let Some(next) = next_def_field_selection(
            &self.editor.parsed,
            &self.editor.doc,
            self.editor.selection,
            backward,
        ) else {
            return false;
        };
        if next != self.editor.selection {
            self.editor.selection = next;
            self.editor.caret_on = true;
            self.editor.preferred_x.set(None);
            cx.notify();
        }
        true
    }

    pub(super) fn indent_list(&mut self, dedent: bool, cx: &mut Context<Self>) {
        if self.readonly || self.editor.source {
            return;
        }
        if !dedent && self.commit_emoji_suggest(None, None, cx) {
            return;
        }
        if !dedent && self.commit_fence_suggest(None, false, None, cx) {
            return;
        }
        if !dedent && self.indent_code_block(false, cx) {
            return;
        }
        if self.navigate_def_field(dedent, cx) {
            return;
        }
        let selection = self.editor.selection;
        let opts = self.effective_edit_options();
        let text = self.editor.doc.snapshot().to_string();
        let list_edit = if dedent {
            pumice_core::plan_list_outdent(&text, selection, opts.indent, opts.ol_style)
        } else {
            pumice_core::plan_list_indent(
                &text,
                selection,
                opts.indent,
                opts.ol_style,
                opts.ul_style,
            )
        };
        if let Some(edit) = list_edit {
            // 首项列表 Tab 返回空编辑（拦截回退插空格变成代码块）。
            if edit.replacement != text[edit.range.clone()] || edit.selection != selection {
                self.replace_with_selection(edit.range, &edit.replacement, edit.selection, cx);
            }
            return;
        }
        if !dedent {
            let fallback = if self.edit_options.indent.size.is_tab() {
                "\t".to_owned()
            } else {
                " ".repeat(self.edit_options.indent.size.effective_width())
            };
            self.insert(&fallback, cx);
        }
    }

    /// 对齐 Typora 1.14.9 `Ctrl+]`（增加缩进）/ `Ctrl+[`（减少缩进）：
    /// - 源码模式：整行增减缩进；
    /// - 表格内：无操作（不跳格）；
    /// - 围栏代码块 / YAML Front Matter：整行增减代码缩进（不触发行内插空白与 Shift+Tab 自动缩进）；
    /// - 列表 / 引用 / 普通段落：复用 `FormatCmd::Indent` / `FormatCmd::Outdent`。
    pub(super) fn handle_indent_command(
        &mut self,
        dedent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        if self.editor.source {
            self.indent_source_lines(dedent, cx);
            return;
        }
        if self.table.is_active() {
            return;
        }
        if self.code_block.is_editing() {
            code_block::cancel_lang_edit(self, window, cx);
        }
        if self.indent_code_block_with(dedent, true, cx) {
            return;
        }
        let cmd = if dedent {
            pumice_core::FormatCmd::Outdent
        } else {
            pumice_core::FormatCmd::Indent
        };
        self.apply_format(cmd, cx);
    }

    /// 源码模式下对当前行或选区覆盖的全部行执行整行缩进/反缩进（对齐 Typora CodeMirror `indentMore` / `indentLess`）。
    fn indent_source_lines(&mut self, dedent: bool, cx: &mut Context<Self>) {
        let doc = &self.editor.doc;
        let last_doc_line = doc.line_count().saturating_sub(1);
        let sel_range = self.editor.selection.range();
        let start_line = doc.line_at(sel_range.start).min(last_doc_line);
        let mut end_line = doc.line_at(sel_range.end).min(last_doc_line);
        if !sel_range.is_empty()
            && end_line > start_line
            && sel_range.end == doc.line_start(end_line)
        {
            end_line -= 1;
        }
        let (unit, dedent_spaces) = if self.edit_options.indent.size.is_tab() {
            ("\t".to_owned(), self.edit_options.indent.size.effective_width())
        } else {
            let width = self.edit_options.indent.size.effective_width();
            (" ".repeat(width), width)
        };
        self.indent_line_range(start_line, end_line, dedent, &unit, dedent_spaces, cx);
    }

    /// 对 `[start_line..=end_line]` 执行整行缩进或反缩进，并精确同步选区锚点与光标位置。
    fn indent_line_range(
        &mut self,
        start_line: usize,
        end_line: usize,
        dedent: bool,
        unit: &str,
        dedent_spaces: usize,
        cx: &mut Context<Self>,
    ) {
        let selection = self.editor.selection;
        let doc = &self.editor.doc;
        let edit_start = doc.line_start(start_line);
        let edit_end = doc.line_end(end_line);
        let nl = self.newline();
        let mut replaced = String::with_capacity(
            edit_end - edit_start + (end_line - start_line + 1) * unit.len(),
        );
        let mut delta_anchor: isize = 0;
        let mut delta_head: isize = 0;

        for line_idx in start_line..=end_line {
            if line_idx > start_line {
                replaced.push_str(nl);
            }
            let ls = doc.line_start(line_idx);
            let le = doc.line_end(line_idx);
            let line_str = doc.slice(ls..le);
            let change: isize = if dedent {
                let removed = if line_str.starts_with('\t') {
                    1
                } else {
                    line_str
                        .bytes()
                        .take(dedent_spaces)
                        .take_while(|b| *b == b' ')
                        .count()
                };
                replaced.push_str(&line_str[removed..]);
                -(removed as isize)
            } else {
                replaced.push_str(unit);
                replaced.push_str(&line_str);
                unit.len() as isize
            };
            if change < 0 {
                let removed = (-change) as usize;
                if selection.anchor > ls {
                    delta_anchor -= (selection.anchor - ls).min(removed) as isize;
                }
                if selection.head > ls {
                    delta_head -= (selection.head - ls).min(removed) as isize;
                }
            } else if change > 0 {
                if selection.anchor >= ls {
                    delta_anchor += change;
                }
                if selection.head >= ls {
                    delta_head += change;
                }
            }
        }

        let new_anchor =
            (selection.anchor as isize + delta_anchor).max(edit_start as isize) as usize;
        let new_head = (selection.head as isize + delta_head).max(edit_start as isize) as usize;
        if replaced == doc.slice(edit_start..edit_end) {
            return;
        }
        self.replace_with_selection(
            edit_start..edit_end,
            &replaced,
            Selection {
                anchor: new_anchor,
                head: new_head,
            },
            cx,
        );
    }

    pub(super) fn indent_code_block(&mut self, dedent: bool, cx: &mut Context<Self>) -> bool {
        self.indent_code_block_with(dedent, false, cx)
    }

    fn indent_code_block_with(
        &mut self,
        dedent: bool,
        line_mode: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.readonly || self.editor.source {
            return false;
        }
        let selection = self.editor.selection;
        let sel_range = selection.range();
        let doc = &self.editor.doc;
        let Some(syntax) = self.editor.analysis() else {
            return false;
        };
        let code_indent = self.markdown_settings.effective_code_indent_size();
        let (first_body, last_body, spaces, is_fenced_code) = if let Some(body) =
            syntax.front_matter_body()
            && body.contains(&sel_range.start)
            && sel_range.end <= body.end
        {
            (
                doc.line_at(body.start),
                doc.line_at(body.end.saturating_sub(1)),
                "  ".to_owned(),
                false,
            )
        } else if let Some(block) = syntax.code_block_at(selection.head).filter(|b| b.fenced) {
            let (first, last) = code_block_body_lines(doc, block);
            (first, last, " ".repeat(code_indent as usize), true)
        } else {
            return false;
        };
        if !line_mode && !dedent && sel_range.is_empty() {
            self.insert(&spaces, cx);
            return true;
        }
        let start_line = doc.line_at(sel_range.start).clamp(first_body, last_body);
        let mut end_line = doc.line_at(sel_range.end).clamp(first_body, last_body);
        if !sel_range.is_empty()
            && end_line > start_line
            && sel_range.end == doc.line_start(end_line)
        {
            end_line -= 1;
        }

        // Shift+Tab 自动调整所选代码缩进：按代码块括号/冒号嵌套层级重排目标行缩进（Ctrl+[ 仅整行反缩进）。
        if !line_mode && dedent && is_fenced_code && self.markdown_settings.shift_tab_auto_indent {
            let body_owned: Vec<String> = (first_body..=last_body)
                .map(|line_idx| doc.slice(doc.line_start(line_idx)..doc.line_end(line_idx)))
                .collect();
            let body_refs: Vec<&str> = body_owned.iter().map(String::as_str).collect();
            let rel_start = start_line - first_body;
            let rel_end = end_line - first_body;
            let reindented = pumice_core::auto_indent_code_block(
                &body_refs,
                rel_start..=rel_end,
                code_indent,
            );
            let nl = self.newline();
            let edit_start = doc.line_start(start_line);
            let edit_end = doc.line_end(end_line);
            let replaced = reindented.join(nl);
            if replaced == doc.slice(edit_start..edit_end) {
                return true;
            }
            let next_sel = if sel_range.is_empty() {
                Selection::caret(edit_start + replaced.len())
            } else {
                Selection {
                    anchor: edit_start,
                    head: edit_start + replaced.len(),
                }
            };
            self.replace_with_selection(edit_start..edit_end, &replaced, next_sel, cx);
            return true;
        }

        self.indent_line_range(start_line, end_line, dedent, &spaces, spaces.len(), cx);
        true
    }

    /// 退出块级编辑卡片（Esc 结束公式/图表/HTML 编辑）：优先跳到下方下一可见行，文末则补齐 `\n\n` 可见空段。
    pub(super) fn move_out_after_block_line(
        &mut self,
        block_last_line: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(next_line) = self.next_visible_line(block_last_line, true) {
            let target = self.live_content_start(next_line);
            self.editor.move_to(target, false);
            cx.notify();
            return;
        }
        let nl = self.newline();
        let end = self.editor.doc.len();
        let ends_nl = end > 0
            && self
                .editor
                .doc
                .slice(end.saturating_sub(1)..end)
                .ends_with('\n');
        let insert = if ends_nl {
            nl.to_owned()
        } else {
            format!("{nl}{nl}")
        };
        let caret = end + insert.len();
        self.replace_with_selection(end..end, &insert, Selection::caret(caret), cx);
    }

    pub(super) fn exit_code_block(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        if self.editor.source {
            self.insert(self.newline(), cx);
            return;
        }
        let head = self.editor.selection.head;
        if let Some(formula) = self.math_at(head)
            && formula.kind == pumice_core::MathKind::Display
        {
            self.math_edit = None;
            self.sync_source_reveals_for(super::source_reveal::RevealKind::Math, None);
        } else if self.mermaid_block_at(head).is_some() {
            self.diagram_edit = None;
            self.sync_source_reveals_for(super::source_reveal::RevealKind::Mermaid, None);
        } else if self.html_block_at(head).is_some() {
            self.html_edit = None;
            self.sync_source_reveals_for(super::source_reveal::RevealKind::Html, None);
        }
        // 统一走 `InsertParagraphAfter`（按 `\n\n` 双换行模型在当前顶层块下方新建可见段落块）：
        // 覆盖列表（有序/无序/任务）、引用、标题、段落、代码块、公式块、HTML 块与 Front Matter，
        // 保证新建段落块始终可见且光标正常显示。
        self.apply_format(pumice_core::FormatCmd::InsertParagraphAfter, cx);
    }

    pub(super) fn select_all_smart(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            self.focus_scroll_suspended = false;
            if !self.editor.source && table::grid_select_all(self, cx) {
                return;
            }
            self.editor.selection = Selection {
                anchor: 0,
                head: self.editor.doc.len(),
            };
            self.preview_focus_range = Some(0..self.editor.doc.len());
            cx.notify();
            return;
        }
        self.editor.reveal_freeze = None;
        if !self.editor.source && table::grid_select_all(self, cx) {
            return;
        }
        if !self.editor.source
            && let Some(body) = self.editor.parsed.front_matter_body()
            && body.contains(&self.editor.selection.head)
        {
            let last = self.editor.doc.line_at(body.end.saturating_sub(1));
            let end = self.editor.doc.line_end(last);
            if body.start < end && self.editor.selection.range() != (body.start..end) {
                self.editor.selection = Selection {
                    anchor: body.start,
                    head: end,
                };
                cx.notify();
                return;
            }
        }
        if !self.editor.source
            && let Some(block) = self
                .editor
                .analysis()
                .and_then(|syntax| syntax.code_block_at(self.editor.selection.head))
                .filter(|block| block.fenced)
        {
            let body = code_block_copy_range(&self.editor.doc, block);
            if !body.is_empty() && self.editor.selection.range() != body {
                self.editor.selection = Selection {
                    anchor: body.start,
                    head: body.end,
                };
                self.editor.caret_on = true;
                cx.notify();
                return;
            }
        }
        table::clear_grid_selection(self);
        self.editor.selection = Selection {
            anchor: 0,
            head: self.editor.doc.len(),
        };
        cx.notify();
    }

    pub(super) fn navigate(&mut self, kind: &str, select: bool, cx: &mut Context<Self>) {
        if self.readonly {
            if !select {
                let step = self.scale.body_line() * 2.0;
                match kind {
                    "up" => {
                        self.scroll_by_stable(-step);
                        cx.notify();
                    }
                    "down" => {
                        self.scroll_by_stable(step);
                        cx.notify();
                    }
                    _ => {}
                }
            }
            return;
        }
        self.focus_scroll_suspended = false;
        self.clear_composition(cx);
        if !select && matches!(kind, "up" | "down") {
            let delta = if kind == "up" { -1 } else { 1 };
            if self.move_emoji_suggest(delta, cx) {
                return;
            }
            if self.move_fence_suggest(delta, cx) {
                return;
            }
        }
        self.editor.cancel_scroll_animations();
        let head = self.editor.selection.head;
        let range = self.editor.selection.range();
        let prev_math_edit = self.math_edit;
        let line = self.editor.doc.line_at(head);
        let start = self.editor.doc.line_start(line);
        let live_min = self.live_content_start(line);
        if !matches!(kind, "up" | "down") {
            self.editor.preferred_x.set(None);
        }
        let math_exit = if !select && !self.editor.source && range.is_empty() {
            self.math_navigation_exit(head, kind)
        } else {
            None
        };
        let mermaid_exit = if math_exit.is_none() && !select && !self.editor.source && range.is_empty() {
            self.mermaid_navigation_exit(head, kind)
        } else {
            None
        };
        let html_exit = if math_exit.is_none()
            && mermaid_exit.is_none()
            && !select
            && !self.editor.source
            && range.is_empty()
        {
            self.html_navigation_exit(head, kind)
        } else {
            None
        };
        let endpoint = math_exit.or(mermaid_exit).or(html_exit).unwrap_or_else(|| match kind {
            "left" if !select && !range.is_empty() => range.start,
            "right" if !select && !range.is_empty() => range.end,
            "left" => {
                if !self.editor.source && head <= live_min {
                    self.next_visible_line(line, false)
                        .map_or(head, |prev| self.editor.doc.line_end(prev))
                } else if select
                    && !self.editor.source
                    && let Some(syntax) = self.editor.view_syntax()
                    && let Some(step) = super::reveal::step_visual_selection(
                        &self.editor.doc,
                        syntax,
                        self.editor.selection.anchor,
                        head,
                        false,
                        live_min,
                        self.editor.doc.line_end(line),
                    )
                {
                    match step {
                        super::reveal::VisualStep::Offset(next) => next,
                        super::reveal::VisualStep::PrevLine => self
                            .next_visible_line(line, false)
                            .map_or(live_min, |prev| self.editor.doc.line_end(prev)),
                        super::reveal::VisualStep::NextLine => head,
                    }
                } else {
                    self.editor.doc.grapheme(head, false).max(live_min)
                }
            }
            "right" => {
                let line_end = self.editor.doc.line_end(line);
                if !self.editor.source && head >= line_end {
                    self.next_visible_line(line, true)
                        .map_or(head, |next| self.live_content_start(next))
                } else if select
                    && !self.editor.source
                    && let Some(syntax) = self.editor.view_syntax()
                    && let Some(step) = super::reveal::step_visual_selection(
                        &self.editor.doc,
                        syntax,
                        self.editor.selection.anchor,
                        head,
                        true,
                        live_min,
                        line_end,
                    )
                {
                    match step {
                        super::reveal::VisualStep::Offset(next) => next,
                        super::reveal::VisualStep::NextLine => self
                            .next_visible_line(line, true)
                            .map_or(line_end, |next| self.live_content_start(next)),
                        super::reveal::VisualStep::PrevLine => head,
                    }
                } else {
                    self.editor.doc.grapheme(head, true)
                }
            }
            "home" => {
                if !self.editor.source {
                    live_min
                } else {
                    start
                }
            }
            "end" => {
                if !self.editor.source
                    && let Some(syntax) = self.editor.analysis()
                    && ((syntax.code_block_at(head).is_some_and(|block| {
                        block.fenced
                            && block.content.is_empty()
                            && block.close_line.as_ref().is_some_and(|c| head == c.start)
                    })) || (syntax.front_matter_body().is_some_and(|b| b.is_empty())
                        && line > 0
                        && syntax.front_matter_fence(start)
                        && head == start))
                {
                    start
                } else {
                    self.editor.doc.line_end(line)
                }
            }
            "start" => {
                if !self.editor.source && self.is_live_hidden_line(0) {
                    self.next_visible_line(0, true)
                        .map_or(0, |first| self.live_content_start(first))
                } else {
                    self.live_content_start(0)
                }
            }
            "finish" => {
                let end = self.editor.doc.len();
                if !self.editor.source {
                    let last = self.editor.doc.line_at(end);
                    if self.is_live_hidden_line(last) {
                        self.next_visible_line(last, false)
                            .map_or(end, |prev| self.editor.doc.line_end(prev))
                    } else {
                        end
                    }
                } else {
                    end
                }
            }
            "up" | "down" => {
                let forward = kind == "down";
                let layouts = self.editor.layouts.borrow();
                let cur_entry = layouts.range(..=head).next_back().filter(|(_, g)| {
                    let p = g.projection();
                    head >= p.source_start && head <= p.source_end
                });
                let pref_x = if let Some(x) = self.editor.preferred_x.get() {
                    Some(x)
                } else {
                    let computed = cur_entry.and_then(|(_, g)| g.position(head).map(|p| p.x));
                    if let Some(x) = computed {
                        self.editor.preferred_x.set(Some(x));
                    }
                    computed
                };
                // 1. 先尝试在当前行的软折行视觉子行内按 preferred_x 步进。
                let in_row = cur_entry.and_then(|(_, g)| {
                    let x = pref_x?;
                    g.step_visual_subline(head, x, forward)
                });
                if let Some(next_off) = in_row.filter(|&o| o != head) {
                    next_off
                } else {
                    let line_end = self.editor.doc.line_end(line);
                    // 2. 若当前源行被分页为多个渲染分段，先跨到同一源行的相邻分段。
                    let sibling_chunk = if let Some(wrap) = self.editor.active_picture_wrap(head) {
                        wrap.step_vertical(&self.editor.doc, &layouts, head, pref_x, forward)
                    } else {
                        cur_entry.and_then(|(&cur_key, _)| {
                            let x = pref_x?;
                            let next_geom = if forward {
                                layouts
                                    .range((
                                        std::ops::Bound::Excluded(cur_key),
                                        std::ops::Bound::Included(line_end),
                                    ))
                                    .next()
                                    .map(|(_, g)| g)
                            } else {
                                layouts.range(start..cur_key).next_back().map(|(_, g)| g)
                            }?;
                            Some(next_geom.byte_at_edge_subline(x, forward))
                        })
                    };
                    if let Some(next_off) = sibling_chunk.filter(|&o| o != head) {
                        next_off
                    } else {
                        // 兼容忽略单换行合并段落：离开时以该合并段落的首/末源行作为跨行起点。
                        let exit_line = cur_entry.map_or(line, |(_, g)| {
                            let p = g.projection();
                            if forward {
                                self.editor.doc.line_at(p.source_end)
                            } else {
                                self.editor.doc.line_at(p.source_start)
                            }
                        });
                        if let Some(target) = self.next_visible_line(exit_line, forward) {
                            let target_start = self.editor.doc.line_start(target);
                            let target_end = self.editor.doc.line_end(target);
                            let target_min = self.live_content_start(target);
                            // 3. 跨源行直接查找目标行 Geometry，向下取首视觉子行、向上取末视觉子行，
                            //    彻底避开 gap_before 段间距盲区。
                            let target_geom = if forward {
                                layouts
                                    .range(target_start..=target_end)
                                    .next()
                                    .or_else(|| {
                                        layouts
                                            .range(..target_start)
                                            .next_back()
                                            .filter(|(_, g)| g.projection().source_end >= target_start)
                                    })
                                    .map(|(_, g)| g)
                            } else {
                                layouts
                                    .range(..=target_end)
                                    .next_back()
                                    .filter(|(_, g)| g.projection().source_end >= target_start)
                                    .map(|(_, g)| g)
                            };
                            if let (Some(geom), Some(x)) = (target_geom, pref_x) {
                                geom.byte_at_edge_subline(x, forward)
                                    .clamp(target_min, target_end)
                            } else {
                                let col = head.saturating_sub(live_min);
                                self.editor
                                    .doc
                                    .floor_boundary((target_min + col).min(target_end))
                                    .max(target_min)
                            }
                        } else {
                            head
                        }
                    }
                }
            }
            _ => head,
        });
        let endpoint = if !self.editor.source
            && let Some(syntax) = self.editor.analysis()
        {
            let doc = &self.editor.doc;
            let landed_line = doc.line_at(endpoint);
            if let Some(block) = syntax.code_block_at(endpoint)
                && is_hidden_fence_line(doc, block, landed_line)
            {
                let open_line = doc.line_at(block.open_line.start);
                let close_line = block.close_line.as_ref().map(|c| doc.line_at(c.start));
                let (first_body, last_body) = code_block_body_lines(doc, block);
                let col = head.saturating_sub(start);
                match kind {
                    "left" => {
                        if landed_line == open_line {
                            self.next_visible_line(open_line, false)
                                .map_or(head, |prev| doc.line_end(prev))
                        } else {
                            doc.line_end(last_body)
                        }
                    }
                    "right" => {
                        if Some(landed_line) == close_line {
                            let c_line = close_line.unwrap();
                            self.next_visible_line(c_line, true)
                                .map_or(head, |next| self.live_content_start(next))
                        } else if !block.content.is_empty() {
                            self.live_content_start(first_body)
                        } else {
                            close_line.map_or(head, |c| doc.line_start(c))
                        }
                    }
                    "up" => {
                        if landed_line == open_line {
                            self.next_visible_line(open_line, false).map_or(head, |t| {
                                doc.floor_boundary((doc.line_start(t) + col).min(doc.line_end(t)))
                                    .max(self.live_content_start(t))
                            })
                        } else {
                            let body_min = self.live_content_start(last_body);
                            doc.floor_boundary(
                                (body_min + col).min(doc.line_end(last_body)),
                            )
                            .max(body_min)
                        }
                    }
                    "down" => {
                        if landed_line == open_line {
                            if !block.content.is_empty() {
                                let body_min = self.live_content_start(first_body);
                                doc.floor_boundary(
                                    (body_min + col).min(doc.line_end(first_body)),
                                )
                                .max(body_min)
                            } else {
                                close_line.map_or(head, |c| doc.line_start(c))
                            }
                        } else if let Some(c_line) = close_line {
                            self.next_visible_line(c_line, true).map_or(head, |t| {
                                doc.floor_boundary((doc.line_start(t) + col).min(doc.line_end(t)))
                                    .max(self.live_content_start(t))
                            })
                        } else {
                            head
                        }
                    }
                    _ => endpoint,
                }
            } else if self.is_live_hidden_line(landed_line) {
                let forward = matches!(kind, "right" | "down" | "start");
                self.next_visible_line(landed_line, forward)
                    .or_else(|| {
                        (!matches!(kind, "left" | "right" | "up" | "down"))
                            .then(|| self.next_visible_line(landed_line, !forward))
                            .flatten()
                    })
                    .map_or(head, |target| {
                        if matches!(kind, "left" | "finish") {
                            doc.line_end(target)
                        } else {
                            self.live_content_start(target)
                        }
                    })
            } else if !select || kind == "home" {
                endpoint.max(self.live_content_start(landed_line))
            } else {
                endpoint
            }
        } else {
            endpoint
        };
        let prev_mermaid = (!self.editor.source)
            .then(|| self.mermaid_block_at(head).map(|b| b.range.start))
            .flatten();
        let prev_html = (!self.editor.source)
            .then(|| self.html_block_at(head).map(|b| b.range.start))
            .flatten();
        self.editor.move_to(endpoint, select);
        if let Some(emoji_start) = self.emoji_edit {
            let keep = self.editor.view_syntax().is_some_and(|s| {
                s.emojis
                    .iter()
                    .find(|e| e.range.start == emoji_start)
                    .is_some_and(|e| e.range.start < endpoint && endpoint < e.range.end)
            });
            if !keep {
                self.emoji_edit = None;
            }
        }
        if let Some((kind, start)) = prev_math_edit {
            let still_editing = self.math_edit == Some((kind, start))
                && self.math_by_start(start).is_some_and(|formula| {
                    let selection = self.editor.selection.range();
                    formula.kind == kind
                        && if kind == pumice_core::MathKind::Inline {
                            selection.start >= formula.range.start
                                && selection.end <= formula.range.end
                        } else {
                            selection.start <= formula.range.end
                                && selection.end >= formula.range.start
                        }
                });
            if !still_editing {
                if self.math_edit == Some((kind, start)) {
                    self.math_edit = None;
                }
                if kind == pumice_core::MathKind::Display {
                    self.sync_source_reveals_for(super::source_reveal::RevealKind::Math, None);
                }
            }
        }
        let next_mermaid = (!self.editor.source)
            .then(|| self.mermaid_block_at(endpoint).map(|b| b.range.start))
            .flatten();
        if prev_mermaid != next_mermaid {
            if let Some(s) = prev_mermaid
                && self.diagram_edit == Some(s)
            {
                self.diagram_edit = None;
            }
            self.sync_source_reveals_for(super::source_reveal::RevealKind::Mermaid, next_mermaid);
        }
        let next_html = (!self.editor.source)
            .then(|| self.html_block_at(endpoint).map(|b| b.range.start))
            .flatten();
        if prev_html != next_html {
            if let Some(s) = prev_html
                && self.html_edit == Some(s)
            {
                self.html_edit = None;
            }
            self.sync_source_reveals_for(super::source_reveal::RevealKind::Html, next_html);
        }
        self.sync_editing_guard_on_cursor_move(cx);
        cx.notify();
    }

    pub(super) fn erase(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        let range = self.editor.selection.range();
        if let Some(span) = self.active_cell_span_containing(&range) {
            if range.is_empty() {
                let head = range.start.clamp(span.start, span.end);
                if (!forward && head <= span.start) || (forward && head >= span.end) {
                    return;
                }
                let other = self.editor.doc.grapheme(head, forward).clamp(span.start, span.end);
                let del = head.min(other)..head.max(other);
                if !del.is_empty() {
                    self.replace_cell_span(del.clone(), "", Selection::caret(del.start), cx);
                }
            } else {
                let clamped = range.start.clamp(span.start, span.end)
                    ..range.end.clamp(span.start, span.end);
                if !clamped.is_empty() {
                    self.replace_cell_span(
                        clamped.clone(),
                        "",
                        Selection::caret(clamped.start),
                        cx,
                    );
                }
            }
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range) {
            // 表格内的分隔符选区没有可删除文本，直接结束本次操作。
            self.replace_selection_in_single_table(table_range, range, "", cx);
            return;
        }
        if !self.editor.source && range.is_empty() {
            let text = self.editor.doc.snapshot().to_string();
            if let Some(plan) = pumice_core::plan_erase_with(
                &text,
                self.editor.selection,
                &self.editor.parsed,
                forward,
                self.effective_edit_options(),
            ) {
                let ordinary = self.editor.doc.grapheme(range.start, forward);
                let normal = ordinary.min(range.start)..ordinary.max(range.start);
                if plan.range != normal
                    || !plan.replacement.is_empty()
                    || plan.selection != Selection::caret(normal.start)
                    || plan.expand_owner.is_some()
                {
                    let moved_only = plan.range.is_empty() && plan.replacement.is_empty();
                    let next_head = plan.selection.head;
                    self.apply_plan(plan, cx);
                    // 退格进入上方表格/公式块/HTML 块时同步对应编辑态，避免光标留在隐藏行。
                    table::sync_table_after_selection_change(self);
                    if !self.table.is_active() {
                        if let Some(formula) = self.math_at(next_head)
                            && formula.kind == pumice_core::MathKind::Display
                        {
                            self.math_edit = Some((formula.kind, formula.range.start));
                            self.sync_source_reveals_for(
                                super::source_reveal::RevealKind::Math,
                                Some(formula.range.start),
                            );
                        } else if let Some(html_start) =
                            self.html_block_at(next_head).map(|h| h.range.start)
                        {
                            self.html_edit = Some(html_start);
                            self.sync_source_reveals_for(
                                super::source_reveal::RevealKind::Html,
                                Some(html_start),
                            );
                        }
                        if moved_only {
                            self.normalize_live_caret();
                        }
                    }
                    cx.notify();
                    return;
                }
            }
        }
        if range.is_empty() {
            if !forward
                && !self.editor.source
                && let Some(syntax) = self.editor.analysis()
                && let Some(block) = syntax.code_block_at(range.start)
                && block.fenced
            {
                let doc = &self.editor.doc;
                let cur_line = doc.line_at(range.start);
                let first_body_line = doc.line_at(block.content.start);
                let cur_ls = doc.line_start(cur_line);
                let cur_le = doc.line_end(cur_line);
                let at_first_body_start = range.start == block.content.start
                    || (cur_line == first_body_line
                        && range.start == syntax.code_line_content_start(block, cur_ls, cur_le));
                if at_first_body_start
                    && syntax.is_single_empty_code_body(block, &doc.slice(block.content.clone()))
                {
                    let full_start = block.range.start;
                    let full_end = block.close_line.as_ref().map_or(block.range.end, |c| c.end);
                    self.replace_with_selection(
                        full_start..full_end,
                        "",
                        Selection::caret(full_start),
                        cx,
                    );
                    return;
                }
            }
            if !forward && !self.editor.source {
                let doc = &self.editor.doc;
                let line = doc.line_at(range.start);
                let line_start = doc.line_start(line);
                if range.start == line_start
                    && line >= 1
                    && self
                        .editor
                        .analysis()
                        .is_some_and(|s| s.front_matter_fence(doc.line_start(line - 1)))
                {
                    if let Some(prev) = self.next_visible_line(line, false) {
                        self.editor.selection = Selection::caret(doc.line_end(prev));
                        self.editor.caret_on = true;
                        cx.notify();
                    }
                    return;
                }
                let in_verbatim = self
                    .editor
                    .analysis()
                    .is_some_and(|s| layout::is_in_verbatim_block(doc, s, line));
                if !in_verbatim
                    && range.start == line_start
                    && line >= 2
                    && self.is_live_hidden_line(line - 1)
                    && layout::is_blank_line(doc, line - 1)
                    && !self.is_live_hidden_line(line - 2)
                {
                    let prev_end = doc.line_end(line - 2);
                    self.replace_with_selection(
                        prev_end..line_start,
                        "",
                        Selection::caret(prev_end),
                        cx,
                    );
                    return;
                }
            }
            if forward
                && !self.editor.source
                && let doc = &self.editor.doc
                && let line = doc.line_at(range.start)
                && !self
                    .editor
                    .analysis()
                    .is_some_and(|s| layout::is_in_verbatim_block(doc, s, line))
                && range.start == doc.line_end(line)
                && line + 2 < doc.line_count()
                && self.is_live_hidden_line(line + 1)
                && layout::is_blank_line(doc, line + 1)
                && !self.is_live_hidden_line(line + 2)
            {
                let next_start = doc.line_start(line + 2);
                self.replace_with_selection(
                    range.start..next_start,
                    "",
                    Selection::caret(range.start),
                    cx,
                );
                return;
            }
            let next = self.editor.doc.grapheme(range.start, forward);
            self.replace(next.min(range.start)..next.max(range.start), "", cx);
        } else {
            self.replace(range, "", cx);
        }
    }

    pub(super) fn edit_history(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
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
        let shifted_previews: Vec<_> = self
            .diagram_previews
            .borrow()
            .iter()
            .map(|(&pos, state)| (self.editor.doc.history_anchor(pos, redo), state.clone()))
            .collect();
        let shifted_math_previews: Vec<_> = self
            .math_previews
            .borrow()
            .iter()
            .map(|(&pos, state)| (self.editor.doc.history_anchor(pos, redo), state.clone()))
            .collect();
        let shifted_html_previews: Vec<_> = self
            .html_previews
            .borrow()
            .iter()
            .map(|(&pos, state)| (self.editor.doc.history_anchor(pos, redo), state.clone()))
            .collect();
        let result = if redo {
            self.editor.doc.redo()
        } else {
            self.editor.doc.undo()
        };
        if let Some(selection) = result {
            self.editor.open_details = detail_positions;
            *self.diagram_previews.borrow_mut() = shifted_previews.into_iter().collect();
            *self.math_previews.borrow_mut() = shifted_math_previews.into_iter().collect();
            *self.html_previews.borrow_mut() = shifted_html_previews.into_iter().collect();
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
                        self.is_owned_indented_list_blank_line(cur_line)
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

    pub(super) fn clipboard_copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        if cut && self.readonly {
            return;
        }
        let range = self.editor.selection.range();
        // 表格内连续文本选区（含单格与跨格，编辑态与只读态统一生效）。
        if let Some(span) = self.active_cell_span_containing(&range) {
            let clamped =
                range.start.clamp(span.start, span.end)..range.end.clamp(span.start, span.end);
            let copy_range = if !clamped.is_empty() {
                clamped
            } else if self.editor_settings.line_wise_copy_cut {
                span
            } else {
                return;
            };
            let raw = self.editor.doc.slice(copy_range.clone());
            let payload = if self.editor_settings.copy_markdown_by_default {
                raw
            } else {
                let md = Markdown::parse_with(&raw, self.markdown_options);
                pumice_core::plain_text_slice(&raw, &md, 0..raw.len())
            };
            cx.write_to_clipboard(ClipboardItem::new_string(payload));
            if cut {
                self.replace_cell_span(
                    copy_range.clone(),
                    "",
                    Selection::caret(copy_range.start),
                    cx,
                );
            }
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range) {
            let source = self.editor.doc.slice(table_range.clone());
            if let Some(copied) = pumice_core::Table::extract_selection_clipboard(
                &source,
                table_range.start,
                range.clone(),
                self.markdown_options,
            ) {
                if self.editor_settings.copy_markdown_by_default {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.markdown));
                } else if crate::ui::clipboard::write_html_and_plain(&copied.html, &copied.plain)
                    .is_err()
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.plain));
                }
                if cut {
                    self.replace_selection_in_single_table(table_range, range, "", cx);
                }
                return;
            }
            if cut {
                return;
            }
        }

        let (copy_range, del_range) = if !range.is_empty() {
            (range.clone(), range)
        } else if self.editor_settings.line_wise_copy_cut {
            let doc = &self.editor.doc;
            let line = doc.line_at(range.start.min(doc.len()));
            let line_start = doc.line_start(line);
            let line_end = doc.line_end(line);
            let del = if line + 1 < doc.line_count() {
                line_start..doc.line_start(line + 1)
            } else if line > 0 {
                doc.line_end(line - 1)..line_end
            } else {
                0..doc.len()
            };
            (line_start..line_end, del)
        } else {
            return;
        };

        let copy_plain_text = !self.editor.source && !self.editor_settings.copy_markdown_by_default;
        let payload = if copy_plain_text {
            let doc = &self.editor.doc;
            let probe = copy_range.start.min(doc.len());
            let in_literal = self.editor.analysis().is_some_and(|md| {
                md.code_blocks
                    .iter()
                    .any(|cb| super::doc_span_contains_caret(doc, &cb.range, probe))
                    || md.math.iter().any(|m| {
                        m.kind == pumice_core::MathKind::Display
                            && super::doc_span_contains_caret(doc, &m.range, probe)
                    })
                    || md.html_blocks.iter().any(|hb| {
                        self.html_edit == Some(hb.range.start)
                            && super::doc_span_contains_caret(doc, &hb.range, probe)
                    })
                    || md
                        .front_matter
                        .as_ref()
                        .is_some_and(|r| super::doc_span_contains_caret(doc, r, probe))
            });
            if in_literal {
                self.editor.doc.slice(copy_range.clone())
            } else {
                let text = self.editor.doc.snapshot().to_string();
                let owned_md;
                let md = if self.editor.parsed_generation == self.editor.generation
                    && self.editor.parsed_revision == self.editor.doc.revision()
                {
                    &self.editor.parsed
                } else if text.len() <= SYNC_PARSE_LIMIT {
                    owned_md = Markdown::parse_with(&text, self.markdown_options);
                    &owned_md
                } else {
                    &self.editor.parsed
                };
                self.plain_text_with_rendered_html(&text, md, copy_range.clone())
            }
        } else {
            self.editor.doc.slice(copy_range.clone())
        };

        cx.write_to_clipboard(ClipboardItem::new_string(payload));
        if cut {
            self.replace_with_selection(
                del_range.clone(),
                "",
                Selection::caret(del_range.start),
                cx,
            );
        }
    }

    pub(super) fn apply_plan(&mut self, plan: pumice_core::EditPlan, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        if plan.range.is_empty() && plan.replacement.is_empty() {
            self.editor.selection = plan.selection;
            self.editor.reveal(plan.selection.head);
            cx.notify();
        } else {
            self.replace_with_selection(plan.range, &plan.replacement, plan.selection, cx);
            self.editor.expanded_inline = plan.expand_owner;
        }
    }

    pub fn apply_format(&mut self, cmd: pumice_core::FormatCmd, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        let range = self.editor.selection.range();
        if let Some(block) = self.collapsed_html_selection_edit(&range) {
            self.reveal_html_edit_selection(block.start, cx);
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range)
            && self.active_cell_span_containing(&range).is_none()
        {
            if matches!(
                cmd,
                pumice_core::FormatCmd::Bold
                    | pumice_core::FormatCmd::Italic
                    | pumice_core::FormatCmd::Underline
                    | pumice_core::FormatCmd::Code
                    | pumice_core::FormatCmd::Strike
                    | pumice_core::FormatCmd::Highlight
                    | pumice_core::FormatCmd::Superscript
                    | pumice_core::FormatCmd::Subscript
                    | pumice_core::FormatCmd::Link
                    | pumice_core::FormatCmd::ClearFormat
            ) {
                let _ = self.format_selection_in_single_table(table_range, range, cmd, cx);
            }
            return;
        }
        let text = self.editor.doc.snapshot().to_string();
        let owned_md;
        let md = if self.editor.parsed_generation == self.editor.generation
            && self.editor.parsed_revision == self.editor.doc.revision()
        {
            &self.editor.parsed
        } else if text.len() <= SYNC_PARSE_LIMIT {
            owned_md = Markdown::parse_with(&text, self.markdown_options);
            &owned_md
        } else {
            &self.editor.parsed
        };
        let plan = pumice_core::plan_format_with(
            &text,
            self.editor.selection,
            md,
            cmd,
            self.effective_edit_options(),
        );
        self.apply_plan(plan, cx);
    }

    pub fn apply_toolbar_format(
        &mut self,
        cmd: pumice_core::FormatCmd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        if matches!(
            cmd,
            pumice_core::FormatCmd::Indent | pumice_core::FormatCmd::Outdent
        ) {
            self.handle_indent_command(cmd == pumice_core::FormatCmd::Outdent, window, cx);
            return;
        }
        if !self.editor.source && self.table.selected.is_some() {
            if cmd == pumice_core::FormatCmd::DeleteBlock {
                let fallback = self
                    .table
                    .selected
                    .map(|s| s.start..s.end)
                    .unwrap_or(0..0);
                table::grid_delete_table(self, fallback, window, cx);
                return;
            }
            if matches!(
                cmd,
                pumice_core::FormatCmd::InsertParagraphBefore
                    | pumice_core::FormatCmd::InsertParagraphAfter
                    | pumice_core::FormatCmd::InsertFootnote
                    | pumice_core::FormatCmd::InsertLinkReference
                    | pumice_core::FormatCmd::InsertToc
                    | pumice_core::FormatCmd::Table
                    | pumice_core::FormatCmd::TableWithSize { .. }
            ) {
                let target_start = self
                    .table
                    .selected
                    .map(|s| s.start)
                    .unwrap_or(self.editor.selection.head);
                table::grid_leave(self, window, cx);
                self.editor.place_caret(target_start, false);
                self.apply_format(cmd, cx);
                self.editor.focus.focus(window);
                return;
            }
            // 单格与跨格连续选区统一交由 `apply_format` 处理（单格直改单元格，跨格逐格改写并护 `|`）。
            self.apply_format(cmd, cx);
            self.editor.focus.focus(window);
            return;
        }

        if self.code_block.is_editing() {
            code_block::cancel_lang_edit(self, window, cx);
        }
        self.apply_format(cmd, cx);
        if !self.editor.source {
            let head = self.editor.selection.head;
            if cmd == pumice_core::FormatCmd::MathBlock {
                if let Some(formula) = self.math_at(head)
                    && formula.kind == pumice_core::MathKind::Display
                {
                    let start = formula.range.start;
                    self.math_edit = Some((pumice_core::MathKind::Display, start));
                    self.sync_source_reveals_for(super::source_reveal::RevealKind::Math, Some(start));
                } else {
                    self.math_edit = None;
                    self.sync_source_reveals_for(super::source_reveal::RevealKind::Math, None);
                }
            } else if matches!(
                cmd,
                pumice_core::FormatCmd::CodeFence
                    | pumice_core::FormatCmd::Paragraph
                    | pumice_core::FormatCmd::DeleteBlock
            ) {
                let still_in_display_math = self
                    .math_at(head)
                    .is_some_and(|f| f.kind == pumice_core::MathKind::Display);
                if !still_in_display_math {
                    self.math_edit = None;
                    self.sync_source_reveals_for(super::source_reveal::RevealKind::Math, None);
                }
            }
        }
        self.editor.focus.focus(window);
    }

    fn fallback_block_copy_range(&self, text: &str, md: &Markdown, include_any_block: bool) -> Option<(Range<usize>, bool)> {
        let at = self.editor.selection.head.min(text.len());
        if let Some(rule) = md.blocks.iter().find(|b| {
            b.kind == pumice_core::BlockKind::Rule
                && pumice_core::span_contains_caret(text, &b.range, at)
        }) {
            return Some((rule.range.start..rule.range.end.min(text.len()), true));
        }
        if let Some(formula) = md.math.iter().find(|m| {
            m.kind == pumice_core::MathKind::Display
                && pumice_core::span_contains_caret(text, &m.range, at)
        }) {
            return Some((formula.range.clone(), false));
        }
        if let Some(tbl) = md
            .tables
            .iter()
            .find(|t| pumice_core::span_contains_caret(text, t, at))
        {
            return Some((tbl.clone(), false));
        }
        if let Some(cb) = md
            .code_blocks
            .iter()
            .find(|cb| pumice_core::span_contains_caret(text, &cb.range, at))
        {
            return Some((cb.range.clone(), false));
        }
        if include_any_block {
            if let Some(block) = md
                .blocks
                .iter()
                .filter(|b| pumice_core::span_contains_caret(text, &b.range, at))
                .max_by_key(|b| b.range.len())
            {
                return Some((block.range.clone(), false));
            }
            let line = self.editor.doc.line_at(at);
            let start = self.editor.doc.line_start(line);
            let end = self.editor.doc.line_end(line);
            if start < end {
                return Some((start..end, false));
            }
        }
        None
    }

    pub(super) fn copy_with_mode(
        &mut self,
        mode: table::TableCopyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sel_range = self.editor.selection.range();
        if let Some(table_range) = self.single_table_for_range(&sel_range) {
            let source = self.editor.doc.slice(table_range.clone());
            if let Some(copied) = pumice_core::Table::extract_selection_clipboard(
                &source,
                table_range.start,
                sel_range.clone(),
                self.markdown_options,
            ) {
                match mode {
                    table::TableCopyMode::Default => {
                        if self.editor_settings.copy_markdown_by_default {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.markdown));
                        } else if crate::ui::clipboard::write_html_and_plain(
                            &copied.html,
                            &copied.plain,
                        )
                        .is_err()
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.plain));
                        }
                    }
                    table::TableCopyMode::Markdown => {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.markdown));
                    }
                    table::TableCopyMode::Html => {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.html));
                    }
                    table::TableCopyMode::Plain => {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.plain));
                    }
                }
                self.editor.focus.focus(window);
                return;
            }
        }
        if !self.editor.source
            && self.table.selected.is_some()
            && table::grid_copy_as(self, mode, self.markdown_options, cx)
        {
            return;
        }

        let text = self.editor.doc.snapshot().to_string();
        let owned_md;
        let md = if self.editor.parsed_generation == self.editor.generation
            && self.editor.parsed_revision == self.editor.doc.revision()
        {
            &self.editor.parsed
        } else if text.len() <= SYNC_PARSE_LIMIT {
            owned_md = Markdown::parse_with(&text, self.markdown_options);
            &owned_md
        } else {
            &self.editor.parsed
        };

        let sel_range = self.editor.selection.range();
        let (range, is_rule) = if !sel_range.is_empty() {
            (sel_range, false)
        } else if let Some(found) = self.fallback_block_copy_range(
            &text,
            md,
            mode != table::TableCopyMode::Default,
        ) {
            found
        } else {
            self.editor.focus.focus(window);
            return;
        };

        let output = match mode {
            table::TableCopyMode::Default | table::TableCopyMode::Markdown => {
                if is_rule {
                    "---".to_owned()
                } else {
                    text[range].trim_end_matches(['\r', '\n']).to_owned()
                }
            }
            table::TableCopyMode::Plain => {
                if is_rule {
                    String::new()
                } else {
                    self.plain_text_with_rendered_html(&text, md, range)
                        .trim_end_matches(['\r', '\n'])
                        .to_owned()
                }
            }
            table::TableCopyMode::Html => {
                if is_rule {
                    "<hr />".to_owned()
                } else if self.markdown_settings.math_format_on_copy
                    == pumice_storage::MathCopyFormat::Svg
                {
                    let opts = self.markdown_options;
                    let tags_mode = super::math_render::MathTagsMode::from(opts.auto_numbering);
                    let physics = opts.allow_physics_conflict;
                    let known_labels = {
                        let list = md.math_index.known_labels();
                        (!list.is_empty()).then(|| std::sync::Arc::<[(String, String)]>::from(list))
                    };
                    let build_key = |tex: &str, kind: pumice_core::MathKind, offset: usize| {
                        let eq_seed = if kind == pumice_core::MathKind::Display {
                            md.math_index.eq_seed_for(offset)
                        } else {
                            0
                        };
                        let preamble = md
                            .math_index
                            .preamble_before(&text, offset)
                            .map(std::sync::Arc::<str>::from);
                        super::math_render::Key::with_context(
                            tex.to_owned(),
                            kind,
                            160,
                            false,
                            tags_mode,
                            physics,
                            eq_seed,
                            preamble,
                            known_labels.clone(),
                        )
                    };
                    // 第一次扫描收集选区内所有公式键并检查内存缓存命中率。
                    let mut jobs: Vec<(usize, super::math_render::Key)> = Vec::new();
                    let mut cached: std::collections::HashMap<usize, String> =
                        std::collections::HashMap::new();
                    let mut missing_idx: Vec<usize> = Vec::new();
                    let mut missing_keys: Vec<super::math_render::Key> = Vec::new();
                    let _ = pumice_core::slice_to_html_with_math(
                        &text,
                        range.clone(),
                        opts,
                        |tex, kind, offset| {
                            let idx = jobs.len();
                            let key = build_key(tex, kind, offset);
                            if let Some(svg) = self.math_renderer.cached_export_svg(&key) {
                                cached.insert(idx, svg);
                            } else {
                                missing_idx.push(idx);
                                missing_keys.push(key.clone());
                            }
                            jobs.push((idx, key));
                            None
                        },
                    );
                    if missing_keys.is_empty() {
                        let mut cursor = 0usize;
                        pumice_core::slice_to_html_with_math(&text, range, opts, |_, _, _| {
                            let idx = cursor;
                            cursor += 1;
                            cached.get(&idx).cloned()
                        })
                    } else {
                        self.editor.focus.focus(window);
                        let bg_text = text;
                        let bg_range = range;
                        cx.spawn(async move |weak, cx| {
                            let rendered = cx
                                .background_executor()
                                .spawn(async move {
                                    super::math_render::MathRenderer::render_export_svgs_blocking(
                                        missing_keys,
                                    )
                                })
                                .await;
                            for (idx, svg) in missing_idx.into_iter().zip(rendered) {
                                if let Some(svg) = svg {
                                    cached.insert(idx, svg);
                                }
                            }
                            let mut cursor = 0usize;
                            let html = pumice_core::slice_to_html_with_math(
                                &bg_text,
                                bg_range,
                                opts,
                                |_, _, _| {
                                    let idx = cursor;
                                    cursor += 1;
                                    cached.get(&idx).cloned()
                                },
                            );
                            _ = weak.update(cx, |_, cx| {
                                if !html.is_empty() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(html));
                                    cx.emit(EditorEvent::Notice(
                                        "已复制为 HTML 代码（含公式 SVG）".into(),
                                    ));
                                }
                            });
                        })
                        .detach();
                        return;
                    }
                } else {
                    pumice_core::slice_to_html(&text, range, self.markdown_options)
                }
            }
        };

        if !output.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(output));
        }
        self.editor.focus.focus(window);
    }

    pub(super) fn paste_from_toolbar(
        &mut self,
        plain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let sel_range = self.editor.selection.range();
        if let Some(table_range) = self.single_table_for_range(&sel_range)
            && self.active_cell_span_containing(&sel_range).is_none()
        {
            if let Some(text) = cx.read_from_clipboard().and_then(|data| data.text()) {
                let is_tsv = !plain
                    && (text.contains('\t')
                        || (text.contains('\n')
                            && pumice_core::Table::from_tsv(&text, "\n").is_some()));
                if is_tsv && self.table.selected.is_some() {
                    let _ = table::grid_paste_text(self, plain, window, cx);
                } else {
                    self.replace_selection_in_single_table(table_range, sel_range, &text, cx);
                }
            }
            self.editor.focus.focus(window);
            return;
        }
        if !self.editor.source
            && self.table.selected.is_some()
            && table::grid_paste_text(self, plain, window, cx)
        {
            return;
        }
        if plain {
            if let Some(text) = cx.read_from_clipboard().and_then(|data| data.text()) {
                self.replace(self.editor.selection.range(), &text, cx);
            }
        } else {
            self.clipboard_paste(cx);
        }
        self.editor.focus.focus(window);
    }

    pub(super) fn clipboard_paste(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        if let Some(data) = cx.read_from_clipboard() {
            if let Some(ClipboardEntry::Image(image)) = data
                .entries()
                .iter()
                .find(|entry| matches!(entry, ClipboardEntry::Image(_)))
            {
                cx.emit(EditorEvent::PasteImage(image.bytes().to_vec()));
            } else if let Some(text) = data.text() {
                let sel_range = self.editor.selection.range();
                if let Some(table_range) = self.single_table_for_range(&sel_range)
                    && self.active_cell_span_containing(&sel_range).is_none()
                {
                    self.replace_selection_in_single_table(table_range, sel_range, &text, cx);
                    return;
                }
                if self.collapsed_html_selection_edit(&sel_range).is_some() {
                    self.replace(sel_range, &text, cx);
                    return;
                }
                if self
                    .editor
                    .parsed
                    .front_matter
                    .as_ref()
                    .is_some_and(|span| span.contains(&self.editor.selection.head))
                {
                    self.replace(self.editor.selection.range(), &text, cx);
                    return;
                }
                let doc = self.editor.doc.snapshot().to_string();
                let at = self.editor.selection.head.min(doc.len());
                let line_start = doc[..at].rfind('\n').map_or(0, |i| i + 1);
                let in_inline_code = doc[line_start..at].matches('`').count() % 2 == 1;
                let in_table = self
                    .editor
                    .parsed
                    .tables
                    .iter()
                    .any(|t| pumice_core::span_contains_caret(&doc, t, at));
                let in_prose = !self.editor.source
                    && !in_inline_code
                    && !in_table
                    && !pumice_core::is_in_literal_or_hr(&doc, &self.editor.parsed, at);
                let skip_web = in_inline_code
                    || pumice_core::is_in_literal_or_hr(&doc, &self.editor.parsed, at);
                self.apply_plan(
                    pumice_core::plan_paste_in_prose_with(
                        &doc,
                        self.editor.selection,
                        &text,
                        in_prose,
                        self.effective_edit_options(),
                    ),
                    cx,
                );
                if !skip_web {
                    let web_urls = extract_remote_image_targets(&text);
                    if !web_urls.is_empty() {
                        cx.emit(EditorEvent::WebImagesPasted(web_urls));
                    }
                }
            }
        }
    }

    /// 将文档中匹配到的远程图片 URL 替换为本地暂存目标（单次 `replace_with`，保留选区与撤销栈）。
    pub fn replace_picture_targets(
        &mut self,
        replacements: &[(String, String)],
        cx: &mut Context<Self>,
    ) -> bool {
        if replacements.is_empty() {
            return false;
        }
        let doc = self.editor.doc.snapshot().to_string();
        let pictures = pumice_core::Markdown::parse(&doc).pictures;
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for pic in &pictures {
            let Some((_, pending_target)) =
                replacements.iter().find(|(orig, _)| orig == &pic.target)
            else {
                continue;
            };
            let current = &doc[pic.range.clone()];
            if let Some((start_rel, end_rel)) =
                pumice_storage::inline_destination_span(current, &pic.target)
            {
                let start = pic.range.start + start_rel;
                let end = pic.range.start + end_rel;
                edits.push((start..end, format!("<{pending_target}>")));
            } else {
                let alt = pic.alt.replace('\\', "\\\\").replace(']', "\\]");
                edits.push((pic.range.clone(), format!("![{alt}](<{pending_target}>)")));
            }
        }
        if edits.is_empty() {
            return false;
        }
        edits.sort_by_key(|(range, _)| range.start);
        let span_start = edits[0].0.start;
        let span_end = edits.iter().map(|(r, _)| r.end).max().unwrap_or(span_start);
        let mut patched = doc[span_start..span_end].to_owned();
        for (range, text) in edits.iter().rev() {
            let rel_start = range.start - span_start;
            let rel_end = range.end - span_start;
            patched.replace_range(rel_start..rel_end, text);
        }
        let sel = self.editor.selection;
        let adjust = |pos: usize| -> usize {
            let mut delta: isize = 0;
            for (range, text) in &edits {
                if range.end <= pos {
                    delta += text.len() as isize - range.len() as isize;
                } else if range.start < pos {
                    return (range.start as isize + delta + text.len() as isize).max(0) as usize;
                } else {
                    break;
                }
            }
            (pos as isize + delta).max(0) as usize
        };
        let next_sel = Selection {
            anchor: adjust(sel.anchor),
            head: adjust(sel.head),
        };
        self.replace_with(
            span_start..span_end,
            &patched,
            None,
            Some(next_sel),
            false,
            false,
            cx,
        );
        true
    }

    pub fn toggle_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.math_edit = None;
        self.math_press = None;
        self.diagram_edit = None;
        self.html_edit = None;
        self.emoji_edit = None;
        self.emoji_press = None;
        self.emoji_suggest.clear();
        self.emoji_suggest.dismissed_colon = None;
        self.fence_suggest.clear();
        self.fence_suggest.dismissed_line = None;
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

    pub(super) fn erase_word(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        let range = self.editor.selection.range();
        if let Some(span) = self.active_cell_span_containing(&range) {
            if range.is_empty() {
                let head = range.start.clamp(span.start, span.end);
                if (!forward && head <= span.start) || (forward && head >= span.end) {
                    return;
                }
                let other = self
                    .editor
                    .doc
                    .word_boundary(head, forward)
                    .clamp(span.start, span.end);
                let del = head.min(other)..head.max(other);
                if !del.is_empty() {
                    self.replace_cell_span(del.clone(), "", Selection::caret(del.start), cx);
                }
            } else {
                let clamped =
                    range.start.clamp(span.start, span.end)..range.end.clamp(span.start, span.end);
                if !clamped.is_empty() {
                    self.replace_cell_span(
                        clamped.clone(),
                        "",
                        Selection::caret(clamped.start),
                        cx,
                    );
                }
            }
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range) {
            self.replace_selection_in_single_table(table_range, range, "", cx);
            return;
        }
        if !range.is_empty() {
            self.replace(range, "", cx);
            return;
        }
        if self.editor.source {
            let target = self.editor.doc.word_boundary(range.start, forward);
            let del = target.min(range.start)..target.max(range.start);
            if !del.is_empty() {
                self.replace(del, "", cx);
            }
            return;
        }
        let text = self.editor.doc.snapshot().to_string();
        if let Some(plan) = pumice_core::plan_erase_word_with(
            &text,
            self.editor.selection,
            &self.editor.parsed,
            forward,
            self.effective_edit_options(),
        ) {
            self.apply_plan(plan, cx);
        }
    }
}

/// 计算引用链接/脚注定义内 `Tab` / `Shift+Tab` 跳转的目标选区（对齐 Typora 字段导航）。
fn next_def_field_selection(
    syntax: &pumice_core::Markdown,
    doc: &pumice_core::Document,
    selection: Selection,
    backward: bool,
) -> Option<Selection> {
    let head = selection.head;
    let fields: Vec<Range<usize>> = if let Some(def) = syntax.link_def_at(head) {
        let mut fs = vec![def.label.clone(), def.dest.clone()];
        if let Some(title) = &def.title {
            let raw = doc.slice(title.clone());
            let inner = if (raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2)
                || (raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2)
                || (raw.starts_with('(') && raw.ends_with(')') && raw.len() >= 2)
            {
                title.start + 1..title.end - 1
            } else {
                title.clone()
            };
            fs.push(inner);
        }
        fs
    } else if let Some(def) = syntax.footnote_def_at(head) {
        vec![def.label.clone(), def.content.clone()]
    } else {
        return None;
    };

    let cur_idx = fields
        .iter()
        .position(|r| r.start <= head && head <= r.end)
        .unwrap_or_else(|| fields.iter().rposition(|r| r.start <= head).unwrap_or(0));

    let target_idx = if backward {
        cur_idx.checked_sub(1)
    } else if cur_idx + 1 < fields.len() {
        Some(cur_idx + 1)
    } else {
        None
    };

    let Some(next) = target_idx.and_then(|i| fields.get(i)) else {
        return Some(selection);
    };
    Some(Selection {
        anchor: next.start,
        head: next.end,
    })
}

fn is_remote_image_target(target: &str) -> bool {
    let trimmed = target.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        return true;
    }
    if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        return true;
    }
    trimmed.starts_with("//") && !trimmed.starts_with(r"\\")
}

impl EditorView {
    /// 右键菜单：剪切（遵循选区与 `line_wise_copy_cut`）。
    pub fn cut_selection_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clipboard_copy(true, cx);
        self.editor.focus.focus(window);
    }

    /// 右键菜单：粘贴 / 粘贴为纯文本。
    pub fn paste_cmd(&mut self, plain: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_from_toolbar(plain, window, cx);
    }

    /// 右键菜单：删除所选范围（或在折叠原始块上删除整块）。
    pub fn delete_selection_cmd(
        &mut self,
        raw_block: Option<super::context::ContextRawBlockKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let range = self.editor.selection.range();
        if !range.is_empty() {
            if let Some(span) = self.active_cell_span_containing(&range) {
                let clamped = range.start.clamp(span.start, span.end)
                    ..range.end.clamp(span.start, span.end);
                if !clamped.is_empty() {
                    self.replace_cell_span(
                        clamped.clone(),
                        "",
                        Selection::caret(clamped.start),
                        cx,
                    );
                }
            } else if let Some(table_range) = self.single_table_for_range(&range) {
                self.replace_selection_in_single_table(table_range, range, "", cx);
            } else {
                self.replace_with_selection(range.clone(), "", Selection::caret(range.start), cx);
            }
            self.editor.focus.focus(window);
            return;
        }
        if let Some(raw) = raw_block {
            let start = match raw {
                super::context::ContextRawBlockKind::Math(s)
                | super::context::ContextRawBlockKind::Diagram(s)
                | super::context::ContextRawBlockKind::Html(s) => s,
            };
            self.delete_block_at_cmd(start..start, window, cx);
        }
    }

    /// 右键菜单：复制为 Markdown / HTML 代码 / 纯文本。
    pub fn copy_as_mode_cmd(
        &mut self,
        mode: table::TableCopyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_with_mode(mode, window, cx);
    }

    /// 右键菜单：复制内容并简化格式（同事务写入 Windows `CF_HTML` + 纯文本）。
    pub fn copy_without_theme_styling_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sel_range = self.editor.selection.range();
        if let Some(table_range) = self.single_table_for_range(&sel_range) {
            let source = self.editor.doc.slice(table_range.clone());
            if let Some(copied) = pumice_core::Table::extract_selection_clipboard(
                &source,
                table_range.start,
                sel_range.clone(),
                self.markdown_options,
            ) {
                if crate::ui::clipboard::write_html_and_plain(&copied.html, &copied.plain).is_ok() {
                    cx.emit(EditorEvent::Notice("已复制简化格式内容".into()));
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.plain));
                    cx.emit(EditorEvent::Notice("已复制纯文本".into()));
                }
                self.editor.focus.focus(window);
                return;
            }
        }
        let text = self.editor.doc.snapshot().to_string();
        let owned_md;
        let md = if self.editor.parsed_generation == self.editor.generation
            && self.editor.parsed_revision == self.editor.doc.revision()
        {
            &self.editor.parsed
        } else if text.len() <= SYNC_PARSE_LIMIT {
            owned_md = Markdown::parse_with(&text, self.markdown_options);
            &owned_md
        } else {
            &self.editor.parsed
        };
        let sel_range = self.editor.selection.range();
        let (range, is_rule) = if !sel_range.is_empty() {
            (sel_range, false)
        } else if let Some(found) = self.fallback_block_copy_range(&text, md, true) {
            found
        } else {
            self.editor.focus.focus(window);
            return;
        };
        let (html, plain) = if is_rule {
            ("<hr />".to_owned(), "---".to_owned())
        } else {
            let html = pumice_core::slice_to_semantic_html(&text, range.clone(), self.markdown_options);
            let plain = pumice_core::plain_text_slice(&text, md, range)
                .trim_end_matches(['\r', '\n'])
                .to_owned();
            (html, plain)
        };
        if crate::ui::clipboard::write_html_and_plain(&html, &plain).is_ok() {
            cx.emit(EditorEvent::Notice("已复制简化格式内容".into()));
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(plain));
            cx.emit(EditorEvent::Notice("已复制纯文本".into()));
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：复制代码块内容。
    pub fn copy_code_block_content_cmd(
        &mut self,
        content_range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = content_range.end.min(self.editor.doc.len());
        let start = content_range.start.min(end);
        let code = self.editor.doc.slice(start..end);
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        cx.emit(EditorEvent::Notice("已复制代码块内容".into()));
        self.editor.focus.focus(window);
    }

    /// 右键菜单：为选中内容 / 整个代码块调整缩进。
    pub fn auto_indent_code_block_cmd(
        &mut self,
        block_start: usize,
        selected_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || self.editor.source {
            return;
        }
        let Some(block) = self
            .editor
            .analysis()
            .and_then(|syntax| syntax.code_block_at(block_start))
            .filter(|b| b.fenced)
            .cloned()
        else {
            return;
        };
        let doc = &self.editor.doc;
        let (first_body, last_body) = code_block_body_lines(doc, &block);
        if first_body > last_body {
            return;
        }
        let (start_line, end_line) = if selected_only {
            let sel = self.editor.selection.range();
            if sel.is_empty() {
                return;
            }
            let s = doc.line_at(sel.start).clamp(first_body, last_body);
            let mut e = doc.line_at(sel.end).clamp(first_body, last_body);
            if e > s && sel.end == doc.line_start(e) {
                e -= 1;
            }
            (s, e)
        } else {
            (first_body, last_body)
        };
        let code_indent = self.markdown_settings.effective_code_indent_size();
        let body_owned: Vec<String> = (first_body..=last_body)
            .map(|line_idx| doc.slice(doc.line_start(line_idx)..doc.line_end(line_idx)))
            .collect();
        let body_refs: Vec<&str> = body_owned.iter().map(String::as_str).collect();
        let reindented = pumice_core::auto_indent_code_block(
            &body_refs,
            (start_line - first_body)..=(end_line - first_body),
            code_indent,
        );
        let nl = self.newline();
        let edit_start = doc.line_start(start_line);
        let edit_end = doc.line_end(end_line);
        let replaced = reindented.join(nl);
        if replaced != doc.slice(edit_start..edit_end) {
            let next_sel = if selected_only {
                Selection {
                    anchor: edit_start,
                    head: edit_start + replaced.len(),
                }
            } else {
                Selection::caret(edit_start)
            };
            self.replace_with_selection(edit_start..edit_end, &replaced, next_sel, cx);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：缩放图片（25%~200%，100% 清除 HTML zoom）。
    pub fn zoom_image_cmd(
        &mut self,
        range: Range<usize>,
        percent: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        let raw = self.editor.doc.slice(range.clone());
        if let Some(updated) = pumice_core::apply_image_zoom(&raw, percent)
            && updated != raw
        {
            self.replace_with_selection(
                range.clone(),
                &updated,
                Selection::caret(range.start + updated.len()),
                cx,
            );
            self.selected_picture = Some(range.start);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：在 Markdown 与 HTML `<img>` 语法间无损切换。
    pub fn switch_image_syntax_cmd(
        &mut self,
        range: Range<usize>,
        to_html: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        let raw = self.editor.doc.slice(range.clone());
        if let Some(updated) = pumice_core::switch_image_syntax(&raw, to_html)
            && updated != raw
        {
            self.replace_with_selection(
                range.clone(),
                &updated,
                Selection::caret(range.start + updated.len()),
                cx,
            );
            self.selected_picture = Some(range.start);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：替换单张图片源码中的目标地址，保留 alt/title/style。
    pub fn replace_single_image_src(
        &mut self,
        range: Range<usize>,
        new_src: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        let raw = self.editor.doc.slice(range.clone());
        if let Some(updated) = pumice_core::replace_image_src(&raw, new_src)
            && updated != raw
        {
            self.replace_with_selection(
                range.clone(),
                &updated,
                Selection::caret(range.start + updated.len()),
                cx,
            );
            self.selected_picture = Some(range.start);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：删除文档中的图片引用语法。
    pub fn delete_image_syntax_cmd(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        self.selected_picture = None;
        self.replace_with_selection(range.clone(), "", Selection::caret(range.start), cx);
        self.editor.focus.focus(window);
    }

    /// 右键菜单：进入公式块 / 图表块 / HTML 块的源码编辑态。
    pub fn enter_raw_block_edit_cmd(
        &mut self,
        kind: super::context::ContextRawBlockKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        match kind {
            super::context::ContextRawBlockKind::Math(start) => self.open_math(start, window, cx),
            super::context::ContextRawBlockKind::Diagram(start) => {
                self.open_diagram(start, window, cx)
            }
            super::context::ContextRawBlockKind::Html(start) => self.open_html(start, window, cx),
        }
    }

    /// 右键菜单：打开命中的超链接（支持 `#锚点` 跳转与外部 URL）。
    pub fn open_context_link_cmd(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(fragment) = trimmed.strip_prefix('#') {
            if let Some(position) = self.editor.parsed.heading_anchor(fragment) {
                self.jump_top(position, window, cx);
            }
        } else {
            cx.open_url(trimmed);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：删除指定范围所在的顶层块。
    pub fn delete_block_at_cmd(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        if !self.editor.source && self.table.selected.is_some() {
            table::grid_delete_table(self, range, window, cx);
            return;
        }
        let at = range.start.min(self.editor.doc.len());
        self.editor.selection = Selection::caret(at);
        self.apply_toolbar_format(pumice_core::FormatCmd::DeleteBlock, window, cx);
    }

    /// 右键菜单：表格动作统一调度入口。
    pub fn run_table_context_action(
        &mut self,
        table_range: Range<usize>,
        cell: table::Cell,
        action: TableContextAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == TableContextAction::CopyTable {
            if table::grid_copy_table(self, Some(table_range), self.markdown_options, cx) {
                cx.emit(EditorEvent::Notice("已复制表格".into()));
            }
            self.editor.focus.focus(window);
            return;
        }
        if self.readonly {
            return;
        }
        // 确保目标表格和单元格处于激活态。
        if self
            .table
            .selected
            .is_none_or(|s| s.start != table_range.start)
        {
            self.table.selected = Some(crate::features::table::TableState::selection_for(
                table_range.clone(),
                cell,
            ));
            let _ = table::actions::sync_active_span(self);
        }
        match action {
            TableContextAction::InsertRowAbove => table::grid_insert_row_above(self, window, cx),
            TableContextAction::InsertRowBelow => table::grid_insert_row_below(self, window, cx),
            TableContextAction::InsertColBefore => {
                table::grid_insert_column_before(self, window, cx)
            }
            TableContextAction::InsertColAfter => table::grid_insert_column_after(self, window, cx),
            TableContextAction::MoveRowUp => table::grid_move_row_up(self, window, cx),
            TableContextAction::MoveRowDown => table::grid_move_row_down(self, window, cx),
            TableContextAction::MoveColLeft => table::grid_move_column_left(self, window, cx),
            TableContextAction::MoveColRight => table::grid_move_column_right(self, window, cx),
            TableContextAction::DeleteRow => table::grid_remove_row_shortcut(self, window, cx),
            TableContextAction::DeleteCol => table::grid_remove_column(self, window, cx),
            TableContextAction::CopyTable => {}
            TableContextAction::ReformatTable => {
                if table::grid_reformat_table(self, window, cx) {
                    cx.emit(EditorEvent::Notice("已格式化表格源码".into()));
                }
            }
            TableContextAction::DeleteTable => {
                table::grid_delete_table(self, table_range, window, cx)
            }
        }
    }

    /// 构造指定公式的完整 MathJax 渲染键（包含文档前置宏、自动编号与已知 `\label`）。
    pub(super) fn build_math_export_key(
        &self,
        ctx_math: &super::context::ContextMath,
    ) -> super::math_render::Key {
        let text = self.editor.doc.snapshot().to_string();
        let md = &self.editor.parsed;
        let opts = self.markdown_options;
        let tags_mode = super::math_render::MathTagsMode::from(opts.auto_numbering);
        let eq_seed = if ctx_math.kind == pumice_core::MathKind::Display {
            md.math_index.eq_seed_for(ctx_math.range.start)
        } else {
            0
        };
        let preamble = md
            .math_index
            .preamble_before(&text, ctx_math.range.start)
            .map(std::sync::Arc::<str>::from);
        let known_labels = {
            let list = md.math_index.known_labels();
            (!list.is_empty()).then(|| std::sync::Arc::<[(String, String)]>::from(list))
        };
        super::math_render::Key::with_context(
            ctx_math.tex.clone(),
            ctx_math.kind,
            160,
            false,
            tags_mode,
            opts.allow_physics_conflict,
            eq_seed,
            preamble,
            known_labels,
        )
    }

    /// 优先取缓存的公式导出 SVG，若未命中则在后台线程同步渲染（返回带浅色墨色的独立 SVG）。
    pub(super) fn resolve_math_export_svg_task(
        &self,
        ctx_math: &super::context::ContextMath,
    ) -> (Option<String>, super::math_render::Key) {
        let key = self.build_math_export_key(ctx_math);
        let cached = self.math_renderer.cached_export_svg(&key);
        (cached, key)
    }

    /// 右键菜单：公式「复制到 MS Word」/「复制为 MathML」。
    pub fn copy_math_as_mathml_cmd(
        &mut self,
        ctx_math: super::context::ContextMath,
        for_word: bool,
        cx: &mut Context<Self>,
    ) {
        let key = self.build_math_export_key(&ctx_math);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { super::math_render::MathRenderer::render_mathml_blocking(key) })
                .await;
            _ = weak.update(cx, |_, cx| match res {
                Ok(mml) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(mml));
                    let msg = if for_word {
                        "已复制公式（可直接粘贴到 MS Word）"
                    } else {
                        "已复制为 MathML"
                    };
                    cx.emit(EditorEvent::Notice(msg.into()));
                }
                Err(err) => {
                    cx.emit(EditorEvent::Notice(format!("导出 MathML 失败：{err}")));
                }
            });
        })
        .detach();
    }

    /// 右键菜单：公式「复制为图片」（导出高分 PNG + CF_DIB）。
    pub fn copy_math_as_image_cmd(
        &mut self,
        ctx_math: super::context::ContextMath,
        cx: &mut Context<Self>,
    ) {
        let (cached, key) = self.resolve_math_export_svg_task(&ctx_math);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let svg = match cached {
                        Some(s) => s,
                        None => super::math_render::MathRenderer::render_export_svgs_blocking(
                            vec![key],
                        )
                        .into_iter()
                        .next()
                        .flatten()
                        .ok_or_else(|| "公式渲染为 SVG 失败".to_owned())?,
                    };
                    let styled = svg.replace("currentColor", "#1f2328");
                    let (w, h, rgba, png) =
                        crate::ui::clipboard::rasterize_svg_to_rgba_and_png(&styled, 3.0)
                            .map_err(|e| e.to_string())?;
                    crate::ui::clipboard::write_image_rgba_and_png(w, h, &rgba, &png)
                        .map_err(|e| e.to_string())
                })
                .await;
            _ = weak.update(cx, |_, cx| match res {
                Ok(()) => cx.emit(EditorEvent::Notice("已复制公式为图片".into())),
                Err(err) => cx.emit(EditorEvent::Notice(format!("复制公式图片失败：{err}"))),
            });
        })
        .detach();
    }

    /// 右键菜单：图表「复制为 HTML 代码」（SVG HTML）。
    pub fn copy_diagram_as_html_cmd(
        &mut self,
        source: String,
        dark: bool,
        cx: &mut Context<Self>,
    ) {
        let theme = self.markdown_settings.mermaid_theme;
        let key = super::diagram_render::DiagramKey {
            source: source.clone(),
            dark,
            theme,
        };
        let cached = self.diagram_renderer.cached_svg(&key);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    match cached {
                        Some(svg) => Ok(svg),
                        None => super::diagram_render::DiagramRenderer::render_export_svg_blocking(
                            source, dark, theme,
                        ),
                    }
                })
                .await;
            _ = weak.update(cx, |_, cx| match res {
                Ok(svg) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(svg));
                    cx.emit(EditorEvent::Notice("已复制图表 SVG HTML".into()));
                }
                Err(err) => cx.emit(EditorEvent::Notice(format!("导出图表失败：{err}"))),
            });
        })
        .detach();
    }

    /// 右键菜单：图表「复制为图片」（PNG + CF_DIB）。
    pub fn copy_diagram_as_image_cmd(
        &mut self,
        source: String,
        dark: bool,
        cx: &mut Context<Self>,
    ) {
        let theme = self.markdown_settings.mermaid_theme;
        let key = super::diagram_render::DiagramKey {
            source: source.clone(),
            dark,
            theme,
        };
        let cached = self.diagram_renderer.cached_svg(&key);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let svg = match cached {
                        Some(svg) => svg,
                        None => super::diagram_render::DiagramRenderer::render_export_svg_blocking(
                            source, dark, theme,
                        )?,
                    };
                    let (w, h, rgba, png) =
                        crate::ui::clipboard::rasterize_svg_to_rgba_and_png(&svg, 2.0)
                            .map_err(|e| e.to_string())?;
                    crate::ui::clipboard::write_image_rgba_and_png(w, h, &rgba, &png)
                        .map_err(|e| e.to_string())
                })
                .await;
            _ = weak.update(cx, |_, cx| match res {
                Ok(()) => cx.emit(EditorEvent::Notice("已复制图表为图片".into())),
                Err(err) => cx.emit(EditorEvent::Notice(format!("复制图表图片失败：{err}"))),
            });
        })
        .detach();
    }

    /// 导出公式为 PNG 或 SVG 字节（供 Workspace「将公式另存为…」使用）。
    pub fn export_math_bytes(
        &self,
        ctx_math: &super::context::ContextMath,
        as_svg: bool,
        cx: &App,
    ) -> Task<Result<Vec<u8>, String>> {
        let (cached, key) = self.resolve_math_export_svg_task(ctx_math);
        cx.background_executor().spawn(async move {
            let svg = match cached {
                Some(s) => s,
                None => super::math_render::MathRenderer::render_export_svgs_blocking(vec![key])
                    .into_iter()
                    .next()
                    .flatten()
                    .ok_or_else(|| "公式渲染为 SVG 失败".to_owned())?,
            };
            let styled = svg.replace("currentColor", "#1f2328");
            if as_svg {
                Ok(styled.into_bytes())
            } else {
                let (_, _, _, png) =
                    crate::ui::clipboard::rasterize_svg_to_rgba_and_png(&styled, 3.0)
                        .map_err(|e| e.to_string())?;
                Ok(png)
            }
        })
    }

    /// 导出图表为 PNG 或 SVG 字节（供 Workspace「将图表另存为…」使用）。
    pub fn export_diagram_bytes(
        &self,
        source: String,
        dark: bool,
        as_svg: bool,
        cx: &App,
    ) -> Task<Result<Vec<u8>, String>> {
        let theme = self.markdown_settings.mermaid_theme;
        let key = super::diagram_render::DiagramKey {
            source: source.clone(),
            dark,
            theme,
        };
        let cached = self.diagram_renderer.cached_svg(&key);
        cx.background_executor().spawn(async move {
            let svg = match cached {
                Some(svg) => svg,
                None => super::diagram_render::DiagramRenderer::render_export_svg_blocking(
                    source, dark, theme,
                )?,
            };
            if as_svg {
                Ok(svg.into_bytes())
            } else {
                let (_, _, _, png) =
                    crate::ui::clipboard::rasterize_svg_to_rgba_and_png(&svg, 2.0)
                        .map_err(|e| e.to_string())?;
                Ok(png)
            }
        })
    }
}

/// 表格右键子菜单动作枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableContextAction {
    InsertRowAbove,
    InsertRowBelow,
    InsertColBefore,
    InsertColAfter,
    MoveRowUp,
    MoveRowDown,
    MoveColLeft,
    MoveColRight,
    DeleteRow,
    DeleteCol,
    CopyTable,
    ReformatTable,
    DeleteTable,
}

fn extract_remote_image_targets(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    if !lower.contains("http://") && !lower.contains("https://") && !text.contains("//") {
        return Vec::new();
    }
    let mut urls: Vec<String> = Vec::new();
    for pic in pumice_core::Markdown::parse(text).pictures {
        if is_remote_image_target(&pic.target) && !urls.contains(&pic.target) {
            urls.push(pic.target);
        }
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::{extract_remote_image_targets, next_def_field_selection};
    use pumice_core::{Document, Markdown, Selection};

    #[test]
    fn extracts_deduplicated_remote_image_targets_only() {
        let sample = "![a](https://example.com/1.png) ![b](http://example.com/2.jpg) \
                      ![dup](https://example.com/1.png) ![local](./a.png) \
                      ![proto](//cdn.example.com/3.webp) ![data](data:image/png;base64,AA==) \
                      `![code](https://example.com/skip.png)`";
        assert_eq!(
            extract_remote_image_targets(sample),
            vec![
                "https://example.com/1.png",
                "http://example.com/2.jpg",
                "//cdn.example.com/3.webp",
            ]
        );
    }

    #[test]
    fn def_tab_navigation_aligns_with_typora() {
        let link_text = "[Typora]: https://support.typora.io \"Typora 支持中心\"";
        let doc = Document::new(link_text);
        let md = Markdown::parse(link_text);
        let def = &md.link_defs[0];

        // label -> dest -> title（去掉引号）
        let s1 = next_def_field_selection(&md, &doc, Selection::caret(def.label.start), false)
            .unwrap();
        assert_eq!(doc.slice(s1.range()), "https://support.typora.io");
        let s2 = next_def_field_selection(&md, &doc, s1, false).unwrap();
        assert_eq!(doc.slice(s2.range()), "Typora 支持中心");
        // 已在末尾字段时保持消费按键不越界。
        let s3 = next_def_field_selection(&md, &doc, s2, false).unwrap();
        assert_eq!(s3, s2);
        // Shift+Tab 反向回退：title -> dest -> label
        let b1 = next_def_field_selection(&md, &doc, s2, true).unwrap();
        assert_eq!(doc.slice(b1.range()), "https://support.typora.io");
        let b2 = next_def_field_selection(&md, &doc, b1, true).unwrap();
        assert_eq!(doc.slice(b2.range()), "Typora");

        // 脚注定义：label <-> content
        let fn_text = "[^1]: 脚注正文";
        let fn_doc = Document::new(fn_text);
        let fn_md = Markdown::parse(fn_text);
        let fn_def = &fn_md.footnote_defs[0];
        let fs1 =
            next_def_field_selection(&fn_md, &fn_doc, Selection::caret(fn_def.label.start), false)
                .unwrap();
        assert_eq!(fn_doc.slice(fs1.range()), "脚注正文");
        let fb1 = next_def_field_selection(&fn_md, &fn_doc, fs1, true).unwrap();
        assert_eq!(fn_doc.slice(fb1.range()), "1");
    }
}
