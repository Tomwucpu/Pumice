//! 输入法组合（IME Preedit）与系统选区协议实现。

use std::ops::Range;

use gpui::*;
use pumice_core::{Document, Rows, Selection};

use super::{
    EditorView,
    geometry::hit,
    state::Composition,
};
use crate::features::table::TableHost;

fn affected_source_rows(doc: &Document, rows: &Rows, range: &Range<usize>) -> Range<usize> {
    rows.first(doc.line_at(range.start))..rows.first(doc.line_at(range.end) + 1)
}

#[cfg(test)]
mod tests {
    use gpui::{ListAlignment, ListState, px};
    use pumice_core::{Document, Rows};

    use super::affected_source_rows;

    #[test]
    fn source_ime_reverts_preview_rows_before_commit() {
        let doc = Document::new("one\ntwo\nthree\nfour");
        let rows = Rows::new(&doc);
        let original = 0.."one\n".len();
        let old = affected_source_rows(&doc, &rows, &original);
        let list = ListState::new(rows.count(&doc), ListAlignment::Top, px(0.0));

        let preview = doc.overlay(original.clone(), "中");
        let preview_rows = Rows::new(&preview);
        let marked = affected_source_rows(&preview, &preview_rows, &(0.."中".len()));
        list.splice(old.clone(), marked.len());
        assert_eq!(list.item_count(), 3);

        // 候选文本可以再次改变行数，下一次替换从当前预览的行区间开始。
        let next_preview = doc.overlay(original, "中文\n");
        let next_rows = Rows::new(&next_preview);
        let next = affected_source_rows(&next_preview, &next_rows, &(0.."中文\n".len()));
        list.splice(marked.clone(), next.len());
        assert_eq!(list.item_count(), 4);
        list.splice(next, marked.len());
        assert_eq!(list.item_count(), 3);

        list.splice(marked.clone(), old.len());
        assert_eq!(list.item_count(), rows.count(&doc));
        list.splice(old, marked.len());
        assert_eq!(list.item_count(), preview_rows.count(&preview));
        let (_, last) = preview_rows.range(&preview, list.item_count() - 1);
        assert_eq!(preview.slice(last), "four");
    }
}

impl EditorView {
    fn splice_composition_source_rows(&mut self, old: Range<usize>, new: Range<usize>) {
        // 以当前显示的预编辑行索引为旧区间，保留未受影响行的测量结果。
        let first = old.start.min(new.start);
        let width = self.fallback_content_width();
        let estimates = (first..new.end)
            .map(|row| self.estimate_item_height(row, width))
            .collect();
        let scroll = self.editor.list.logical_scroll_top();
        self.editor.heights.splice(first..old.end, estimates);
        self.editor.list.splice(first..old.end, new.end - first);
        if old == new && old.contains(&scroll.item_ix) {
            self.editor.list.scroll_to(scroll);
        }
    }

    pub fn clear_composition(&mut self, cx: &mut Context<Self>) {
        let Some(old) = self.editor.composition.take() else {
            return;
        };
        // 预编辑字节偏移只对其临时视图有效。
        self.editor.caret_reveal = None;
        if self.editor.source {
            // 正式写入前将虚拟列表同步回原文行，后续编辑按原文坐标执行 splice。
            let old_rows = affected_source_rows(&old.view, &old.rows, &old.marked);
            let new_rows = affected_source_rows(&self.editor.doc, &self.editor.rows, &old.original);
            self.splice_composition_source_rows(old_rows, new_rows);
        } else if old.block_tree.items.len() == self.editor.block_tree.items.len()
            && !self.editor.block_tree.items.is_empty()
        {
            let max_ix = self.editor.block_tree.items.len() - 1;
            let start_ix = self
                .editor
                .block_tree
                .item_for_offset(old.original.start)
                .min(max_ix);
            let end_probe = old.original.end.saturating_sub(1).max(old.original.start);
            let end_ix = self
                .editor
                .block_tree
                .item_for_offset(end_probe)
                .min(max_ix)
                .max(start_ix);
            for ix in start_ix..=end_ix {
                self.editor.heights.invalidate(ix, None);
            }
            self.editor
                .list
                .splice(start_ix..end_ix + 1, end_ix + 1 - start_ix);
        } else {
            let scroll = self.editor.list.logical_scroll_top();
            self.rebuild_height_table(self.fallback_content_width());
            self.editor.reset_items();
            self.editor.list.scroll_to(scroll);
        }
        cx.notify();
    }
}

impl EntityInputHandler for EditorView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (doc, _) = self.editor.view();
        let range = doc.from_utf16(range.start)..doc.from_utf16(range.end);
        *actual = Some(doc.to_utf16(range.start)..doc.to_utf16(range.end));
        Some(doc.slice(range))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let (doc, selection) = self.editor.view();
        let range = selection.range();
        Some(UTF16Selection {
            range: doc.to_utf16(range.start)..doc.to_utf16(range.end),
            reversed: selection.head < selection.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        if self.readonly {
            return None;
        }
        let ime = self.editor.composition.as_ref()?;
        Some(ime.view.to_utf16(ime.marked.start)..ime.view.to_utf16(ime.marked.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.clear_composition(cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        if range.is_none() && text.is_empty() && self.editor.composition.is_some() {
            self.clear_composition(cx);
            return;
        }
        if range.is_none() && self.editor.composition.is_none() {
            self.insert(text, cx);
            return;
        }
        let original = self
            .editor
            .composition
            .as_ref()
            .map(|ime| ime.original.clone());
        let range = original
            .or_else(|| {
                range.map(|range| {
                    self.editor.doc.from_utf16(range.start)..self.editor.doc.from_utf16(range.end)
                })
            })
            .unwrap_or_else(|| self.editor.selection.range());
        self.clear_composition(cx);
        if let Some(span) = self.active_cell_span_containing(&range) {
            let clamped = range.start.clamp(span.start, span.end)..range.end.clamp(span.start, span.end);
            let prev = if clamped.start > span.start {
                self.editor.doc.slice(span.start..clamped.start)
            } else {
                String::new()
            };
            let escaped = pumice_core::Table::escape_cell_input(text, &prev, true);
            let after = Selection::caret(clamped.start + escaped.len());
            self.replace_cell_span(clamped, &escaped, after, cx);
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range) {
            self.replace_selection_in_single_table(table_range, range, text, cx);
            return;
        }
        if self.active_html_preview_table_block().is_some() {
            self.replace_html_preview_edit(range, text, cx);
            return;
        }
        // 实时模式单字符 IME 上屏统一走智能输入规则（括号/标点配对、中文标点映射与空块保护）。
        if !self.editor.source && text.chars().count() == 1 {
            self.editor.selection = Selection {
                anchor: range.start,
                head: range.end,
            };
            self.insert(text, cx);
            return;
        }
        // 多行多字符 IME 上屏在实时模式下统一走容器感知粘贴（跳过 URL 建链/TSV 转表）。
        if !self.editor.source
            && !self.editor.is_large_plain_mode()
            && text.contains(['\n', '\r'])
        {
            self.editor.selection = Selection {
                anchor: range.start,
                head: range.end,
            };
            self.paste_plain_text(text, cx);
            return;
        }
        // 多字符 IME 上屏到空公式块/空代码块/空 Front Matter 时同样保护闭合围栏。
        if let Some((inserted, after)) = self.protect_empty_closed_block_insert(&range, text) {
            self.replace_with_selection(range, &inserted, after, cx);
            return;
        }
        // 跨表格边界/容器的非空选区多字符 IME 覆写：走结构感知选区保护并同步表格态。
        if self.try_apply_selection_erase(
            Selection {
                anchor: range.start,
                head: range.end,
            },
            text,
            cx,
        ) {
            return;
        }
        // 实时模式多字符 IME 落字到可见空段且下一行非空时，自动补 1 个同容器分隔空行。
        if !self.editor.source
            && !self.editor.is_large_plain_mode()
            && range.is_empty()
            && !text.trim().is_empty()
            && !text.ends_with(['\r', '\n'])
        {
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
        self.replace(range, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        if text.is_empty() {
            self.clear_composition(cx);
            return;
        }
        let prev_ime = self.editor.composition.take();
        let original = prev_ime
            .as_ref()
            .map(|ime| ime.original.clone())
            .or_else(|| {
                range.map(|range| {
                    self.editor.doc.from_utf16(range.start)..self.editor.doc.from_utf16(range.end)
                })
            })
            .unwrap_or_else(|| self.editor.selection.range());
        let start = original.start;
        let view = self.editor.doc.overlay(original.clone(), text);
        let selection = selected.map_or(Selection::caret(start + text.len()), |selected| {
            let base = view.to_utf16(start);
            let end = start + text.len();
            Selection {
                anchor: view.from_utf16(base + selected.start).min(end),
                head: view.from_utf16(base + selected.end).min(end),
            }
        });
        let marked = start..start + text.len();
        let scroll = self.editor.list.logical_scroll_top();
        let first = self.editor.doc.line_at(original.start);
        let last = self.editor.doc.line_at(original.end);
        let new_last = view.line_at(original.start + text.len());
        let old_lines_in_orig = last + 1 - first;
        let new_lines_in_marked = new_last + 1 - first;

        // 增量更新 Rows（克隆空或极小的长行索引后仅局部 update 受影响行，彻底告别每拼音键全量 Rows::new）。
        let mut rows = self.editor.rows.clone();
        rows.update(first, old_lines_in_orig, new_lines_in_marked, &view);

        let source_splice = self.editor.source.then(|| {
            let (old_doc, old_rows, old_range) = match &prev_ime {
                Some(ime) => (&ime.view, &ime.rows, &ime.marked),
                None => (&self.editor.doc, &self.editor.rows, &original),
            };
            let old = affected_source_rows(old_doc, old_rows, old_range);
            let new = affected_source_rows(&view, &rows, &marked);
            (old, new)
        });

        // 预编辑会话第 2..N 个拼音键直接复用并原地平移上一帧的 syntax 与 block_tree（零深拷贝）；
        // 源码模式下完全跳过实时块树与语法树克隆。
        let old_block_len = prev_ime
            .as_ref()
            .map_or(self.editor.block_tree.items.len(), |ime| {
                ime.block_tree.items.len()
            });
        let (syntax, block_tree) = if self.editor.source {
            (None, pumice_core::BlockTree::default())
        } else if let Some(mut prev) = prev_ime
            && prev.original == original
        {
            let prev_marked = prev.marked.clone();
            let prev_last = prev.view.line_at(prev_marked.end);
            if let Some(prev_syntax) = prev.syntax.as_mut() {
                prev_syntax.shift_for_composition(start, prev_marked.len(), text.len());
            }
            prev.block_tree.shift_edit(
                prev_marked,
                text.len(),
                first,
                prev_last,
                new_last - first,
            );
            (prev.syntax, prev.block_tree)
        } else {
            let syntax = self.editor.analysis().map(|s| {
                let mut fresh = s.clone();
                fresh.shift_for_composition(original.start, original.len(), text.len());
                fresh
            });
            let mut block_tree = self.editor.block_tree.clone();
            block_tree.shift_edit(
                original.clone(),
                text.len(),
                first,
                last,
                new_last - first,
            );
            (syntax, block_tree)
        };
        let original_range = original.clone();
        let new_block_len = block_tree.items.len();
        self.editor.composition = Some(Composition {
            block_tree,
            original,
            view,
            rows,
            marked,
            selection,
            syntax,
        });
        // 仅替换预编辑涉及的完整块区间（含跨块选区），保留其余已测高度与视口锚点。
        if let Some((old, new)) = source_splice {
            self.splice_composition_source_rows(old, new);
        } else if old_block_len == new_block_len && old_block_len > 0 {
            let max_ix = old_block_len - 1;
            let start_ix = self
                .editor
                .block_tree
                .item_for_offset(original_range.start)
                .min(max_ix);
            let end_probe = original_range
                .end
                .saturating_sub(1)
                .max(original_range.start);
            let end_ix = self
                .editor
                .block_tree
                .item_for_offset(end_probe)
                .min(max_ix)
                .max(start_ix);
            for ix in start_ix..=end_ix {
                self.editor.heights.invalidate(ix, None);
            }
            self.editor
                .list
                .splice(start_ix..end_ix + 1, end_ix + 1 - start_ix);
        } else {
            self.rebuild_height_table(self.fallback_content_width());
            self.editor.reset_items();
            self.editor.list.scroll_to(scroll);
        }
        let table_cell = (!self.editor.source)
            .then(|| self.table.selected.map(|g| (g.start, g.head)))
            .flatten();
        self.editor.request_caret_reveal(table_cell);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (doc, _) = self.editor.view();
        let start = doc.from_utf16(range.start);
        if !self.editor.source
            && let Some(selected) = self.table.selected
            && let Some(bounds) =
                TableHost::cell_caret_bounds(self, selected.start, selected.head, start)
        {
            return Some(bounds);
        }
        let layouts = self.editor.layouts.borrow();
        let row = layouts.range(..=start).next_back()?.1;
        Some(Bounds::new(
            row.position(start)?,
            size(px(1.), row.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        if !self.editor.source
            && let Some(selected) = self.table.selected
            && let Some(index) =
                TableHost::cell_hit_offset(self, selected.start, selected.head, point)
        {
            return Some(self.editor.view().0.to_utf16(index));
        }
        let index = hit(&self.editor.layouts.borrow(), point, false)?;
        Some(self.editor.view().0.to_utf16(index))
    }
}
