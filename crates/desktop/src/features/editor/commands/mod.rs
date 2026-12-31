//! 编辑器命令子模块入口：统一导出编辑、导航、缩进、剪贴板、历史与导出命令。

mod clipboard;
mod edit;
mod export;
mod history;
mod indent;
mod jump;
mod navigation;

use std::ops::Range;

use gpui::*;
use pumice_core::Selection;

use super::EditorView;
use crate::features::table;

pub use export::TableContextAction;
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
        let max_item = self.editor.list_len().saturating_sub(1);
        if scroll.item_ix > max_item {
            scroll.item_ix = max_item;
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
        let max_item = self.editor.list_len().saturating_sub(1);
        if scroll.item_ix > max_item {
            scroll.item_ix = max_item;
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
        let Some((next_src, next_caret)) = pumice_core::Table::replace_selection_in_table_with(
            &source,
            table_range.start,
            range,
            replacement,
            self.markdown_options.inline_math,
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
    pub(self) fn format_selection_in_single_table(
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
        let Some((next_src, next_sel)) = pumice_core::Table::format_selection_in_table_with(
            &source,
            table_range.start,
            range,
            cmd,
            self.markdown_options,
            self.effective_edit_options(),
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

    /// 表格单格内局部编辑：经由 `Table::edit_cell_in_source` 计算安全补丁（含最简表格最小改动保活、
    /// 欠列行物化与格尾反斜杠防护），保持 `locked_widths` 不变并同步 `active_span`。
    pub(crate) fn replace_cell_span(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        let mut scroll = self.editor.list.logical_scroll_top();
        let mut patch_range = range;
        let mut patch_text: std::borrow::Cow<'_, str> = std::borrow::Cow::Borrowed(text);
        let mut next_selection = selection;
        let mut table_delta = text.len() as isize - patch_range.len() as isize;

        if !self.editor.source
            && let Some(sel) = self.table.selected
            && sel.end <= self.editor.doc.len()
        {
            let table_source = self.editor.doc.slice(sel.start..sel.end);
            if let Some(cell_edit) = pumice_core::Table::edit_cell_in_source(
                &table_source,
                sel.start,
                sel.head.0,
                sel.head.1,
                patch_range.clone(),
                text,
                self.markdown_options.inline_math,
            ) {
                patch_range = cell_edit.patch_range;
                patch_text = std::borrow::Cow::Owned(cell_edit.replacement);
                next_selection = Selection::caret(cell_edit.next_caret);
                table_delta = cell_edit.table_delta;
            }
        }

        let updated_table = self.table.selected.map(|sel| {
            let next_end = (sel.end as isize + table_delta).max(sel.start as isize) as usize;
            sel.start..next_end
        });
        self.editor.task_anim = None;
        self.replace_with(
            patch_range,
            patch_text.as_ref(),
            updated_table,
            Some(next_selection),
            true,
            false,
            cx,
        );
        let max_item = self.editor.list_len().saturating_sub(1);
        if scroll.item_ix > max_item {
            scroll.item_ix = max_item;
            scroll.offset_in_item = px(0.);
        }
        self.editor.list.scroll_to(scroll);
        table::sync_table_after_selection_change(self);
    }

    /// 实时模式下对跨表格边界的非空选区执行结构感知清理/覆写，避免键入、自动配对、回车或粘贴撕裂表格。
    pub(in super::super) fn try_apply_cross_table_selection_edit(
        &mut self,
        selection: Selection,
        insert_text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor.source
            || self.editor.is_large_plain_mode()
            || selection.range().is_empty()
        {
            return false;
        }
        let Some(syntax) = self.editor.analysis() else {
            return false;
        };
        let full_text = self.editor.doc.snapshot().to_string();
        let Some(plan) = pumice_core::plan_cross_table_selection_edit(
            &full_text,
            selection,
            syntax,
            self.markdown_options.inline_math,
            insert_text,
        ) else {
            return false;
        };
        self.apply_plan(plan, cx);
        if !self.table.is_active() {
            self.normalize_live_caret();
        }
        self.sync_wrapped_source_edits(false);
        true
    }

    /// 实时模式下对非空选区执行结构感知删除/覆写（含跨表格边界与容器保护），命中时应用计划并同步表格态。
    pub(in super::super) fn try_apply_selection_erase(
        &mut self,
        selection: Selection,
        insert_text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor.source
            || self.editor.is_large_plain_mode()
            || selection.range().is_empty()
        {
            return false;
        }
        let range = selection.range();
        if range == self.editor.selection.range()
            && self.collapsed_html_selection_edit(&range).is_some()
        {
            self.replace(range, insert_text, cx);
            self.sync_wrapped_source_edits(false);
            return true;
        }
        let Some(syntax) = self.editor.analysis() else {
            return false;
        };
        let full_text = self.editor.doc.snapshot().to_string();
        let Some(plan) = pumice_core::plan_selection_erase(
            &full_text,
            selection,
            syntax,
            self.effective_edit_options(),
            insert_text,
        ) else {
            return false;
        };
        self.apply_plan(plan, cx);
        if !self.table.is_active() {
            self.normalize_live_caret();
        }
        self.sync_wrapped_source_edits(false);
        true
    }
}
