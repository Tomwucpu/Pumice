//! 输入法组合（IME Preedit）与系统选区协议实现。

use std::ops::Range;

use gpui::*;
use pumice_core::{Rows, Selection};

use super::{
    EditorView,
    geometry::hit,
    state::Composition,
};
use crate::features::table::TableHost;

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
        if !self.editor.source
            && self.table.is_active()
            && !self.table.is_multi_selection()
            && let Some(span) = self.table.active_span.clone()
        {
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
        let original = self
            .editor
            .composition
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
        let syntax = match self
            .editor
            .composition
            .as_ref()
            .and_then(|ime| ime.syntax.clone())
        {
            Some(mut previous) => {
                let marked = self
                    .editor
                    .composition
                    .as_ref()
                    .map_or(0, |ime| ime.marked.len());
                previous.shift_for_composition(start, marked, text.len());
                Some(previous)
            }
            None => {
                let mut fresh = self.editor.analysis().cloned().unwrap_or_default();
                fresh.shift_for_composition(original.start, original.len(), text.len());
                Some(fresh)
            }
        };
        let scroll = self.editor.list.logical_scroll_top();
        let rows = Rows::new(&view);
        let mut block_tree = self.editor.block_tree.clone();
        let first = self.editor.doc.line_at(original.start);
        let last = self.editor.doc.line_at(original.end);
        block_tree.shift_edit(
            original.clone(),
            text.len(),
            first,
            last,
            view.line_at(original.start + text.len()) - first,
        );
        self.editor.composition = Some(Composition {
            block_tree,
            original,
            view,
            rows,
            marked: start..start + text.len(),
            selection,
            syntax,
        });
        self.editor.reset_items();
        self.editor.list.scroll_to(scroll);
        self.editor.pending_reveal = Some(selection.head);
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
            && !self.table.is_multi_selection()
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
            && !self.table.is_multi_selection()
            && let Some(index) =
                TableHost::cell_hit_offset(self, selected.start, selected.head, point)
        {
            return Some(self.editor.view().0.to_utf16(index));
        }
        let index = hit(&self.editor.layouts.borrow(), point, false)?;
        Some(self.editor.view().0.to_utf16(index))
    }
}
