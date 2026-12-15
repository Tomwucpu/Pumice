//! 公式编辑复用文档选区、普通输入命令与撤销历史。

use std::{ops::Range, time::Duration};

use gpui::{prelude::*, *};
use pumice_core::{MathKind, MathSpan, Selection};

use super::{
    EditorView,
    math_render::{FormulaImage, Key},
};
use crate::ui::theme::{Theme, metrics};

impl EditorView {
    pub(super) fn math_key(&self, formula: &MathSpan, em: Pixels, dark: bool) -> Key {
        let (doc, _) = self.editor.view();
        Key {
            tex: doc.slice(formula.content.clone()),
            kind: formula.kind,
            em: f32::from(em).round() as u16,
            dark,
        }
    }

    pub(super) fn math_by_start(&self, start: usize) -> Option<&MathSpan> {
        let formulas = &self.editor.view_syntax()?.math;
        formulas
            .binary_search_by_key(&start, |formula| formula.range.start)
            .ok()
            .map(|i| &formulas[i])
    }

    pub(super) fn math_at(&self, offset: usize) -> Option<&MathSpan> {
        let formulas = &self.editor.view_syntax()?.math;
        let i = formulas.partition_point(|formula| formula.range.start <= offset);
        formulas
            .get(i.checked_sub(1)?)
            .filter(|formula| offset <= formula.range.end)
    }

    pub(super) fn empty_inline_math(&self) -> Option<Range<usize>> {
        let (MathKind::Inline, start) = self.math_edit? else {
            return None;
        };
        let (doc, selection) = self.editor.view();
        let head = selection.head;
        let width = head.checked_sub(start)?;
        if !selection.range().is_empty() || !(1..=2).contains(&width) || head + width > doc.len() {
            return None;
        }
        let range = start..head + width;
        doc.slice(range.clone())
            .bytes()
            .all(|byte| byte == b'$')
            .then_some(range)
    }

    pub(super) fn editing_math(&self, formula: &MathSpan, focused: bool) -> bool {
        let (_, selection) = self.editor.view();
        let selection = selection.range();
        focused
            && self.math_press.is_none()
            && selection.start >= formula.range.start
            && selection.end <= formula.range.end
            && (self.math_edit == Some((formula.kind, formula.range.start))
                || (selection.is_empty()
                    && selection.start > formula.range.start
                    && selection.end < formula.range.end))
    }

    pub(super) fn open_math(&mut self, start: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(formula) = self.math_by_start(start).cloned() else {
            return;
        };
        self.math_edit = Some((formula.kind, start));
        self.editor.focus.focus(window);
        self.editor.caret_on = true;
        self.editor.selection = match formula.kind {
            MathKind::Inline => Selection {
                anchor: formula.content.start,
                head: formula.content.end,
            },
            MathKind::Display => {
                let content = self.editor.doc.slice(formula.content.clone());
                Selection::caret(
                    formula.content.start + content.trim_end_matches(['\r', '\n']).len(),
                )
            }
        };
        self.editor.preferred_x.set(None);
        self.relayout_math([start], cx);
    }

    pub(crate) fn insert_math_block(
        &mut self,
        fence: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        let doc = &self.editor.doc;
        let range = fence
            .clone()
            .unwrap_or_else(|| self.editor.selection.range());
        let body = if fence.is_some() {
            String::new()
        } else {
            doc.slice(range.clone())
        };
        let line = doc.line_at(range.start);
        let nl = self.newline();
        let at_line_start = range.start == doc.line_start(line) || fence.is_some();
        let at_line_end = range.end == doc.line_end(doc.line_at(range.end));
        let prefix = if at_line_start { "" } else { nl };
        let suffix = if at_line_end { "" } else { nl };
        let start = range.start + prefix.len();
        let head = start + 2 + nl.len() + body.len();
        let text = [prefix, "$$", nl, &body, nl, "$$", suffix].concat();
        self.math_edit = Some((MathKind::Display, start));
        self.replace_with_selection(range, &text, Selection::caret(head), cx);
    }

    pub(super) fn handle_math_enter(&mut self, cx: &mut Context<Self>) -> bool {
        let head = self.editor.selection.head;
        if let Some(formula) = self.math_at(head)
            && formula.kind == MathKind::Display
        {
            if head < formula.content.start || head >= formula.close.start {
                let target = formula.content.start;
                self.math_edit = Some((MathKind::Display, formula.range.start));
                self.editor.move_to(target, false);
                cx.notify();
            } else {
                self.insert(self.newline(), cx);
            }
            return true;
        }
        let doc = &self.editor.doc;
        let line = doc.line_at(head);
        let start = doc.line_start(line);
        let end = doc.line_end(line);
        if self.editor.selection.range().is_empty()
            && head == end
            && doc.slice(start..end).trim() == "$$"
            && self
                .editor
                .parsed
                .code_block_at(head.saturating_sub(1))
                .is_none()
        {
            self.insert_math_block(Some(start..end), cx);
            return true;
        }
        false
    }

    pub(super) fn math_navigation_exit(&mut self, head: usize, direction: &str) -> Option<usize> {
        let formula = self.math_at(head)?;
        if formula.kind != MathKind::Display {
            return None;
        }
        let doc = &self.editor.doc;
        let row = doc.line_at(head);
        let open = doc.line_at(formula.open.start);
        let close = doc.line_at(formula.close.start);
        let last_body = close.saturating_sub(1).max(open);
        let target = match direction {
            "up" if row <= open + 1 => open.checked_sub(1).map(|line| doc.line_end(line)),
            "left" if head <= formula.content.start => {
                open.checked_sub(1).map(|line| doc.line_end(line))
            }
            "down" if row >= last_body => {
                (close + 1 < doc.line_count()).then(|| doc.line_start(close + 1))
            }
            "right" if head >= doc.line_end(last_body) => {
                (close + 1 < doc.line_count()).then(|| doc.line_start(close + 1))
            }
            _ => return None,
        };
        let edge = if direction == "up" || direction == "left" {
            formula.range.start
        } else {
            formula.range.end
        };
        self.math_edit = None;
        Some(target.unwrap_or(edge))
    }

    pub(super) fn finish_math_block(&mut self, start: usize, cx: &mut Context<Self>) {
        let Some(formula) = self.math_by_start(start) else {
            return;
        };
        let end = formula.range.end;
        let doc = &self.editor.doc;
        let close_line = doc.line_at(end);
        let next = doc.line_start(close_line + 1);
        self.math_edit = None;
        if close_line + 1 < doc.line_count() {
            self.editor.move_to(next, false);
            self.relayout_math([start], cx);
        } else {
            let nl = self.newline();
            self.replace_with_selection(end..end, nl, Selection::caret(end + nl.len()), cx);
        }
    }

    pub(super) fn close_or_complete_math(&mut self, cx: &mut Context<Self>) -> bool {
        if self.editor.source {
            return false;
        }
        if let Some(empty) = self.empty_inline_math() {
            self.math_edit = None;
            self.editor.move_to(empty.end, false);
            self.relayout_math([empty.start], cx);
            return true;
        }
        let doc = &self.editor.doc;
        let head = self.editor.selection.head;
        if self.math_edit.is_some()
            && let Some(formula) = self.math_at(head)
            && formula.kind == MathKind::Inline
        {
            let start = formula.range.start;
            let end = formula.range.end;
            self.math_edit = None;
            self.editor.move_to(end, false);
            self.relayout_math([start], cx);
            return true;
        }
        if !self.editor.selection.range().is_empty()
            || !self.markdown_options.inline_math
            || self.math_at(head).is_some()
        {
            return false;
        }
        let line = doc.line_at(head);
        let before = doc.slice(doc.line_start(line)..head);
        let width = before
            .bytes()
            .rev()
            .take_while(|&byte| byte == b'$')
            .count();
        if !(1..=2).contains(&width)
            || before[..before.len() - width]
                .bytes()
                .rev()
                .take_while(|&b| b == b'\\')
                .count()
                % 2
                != 0
            || self
                .editor
                .parsed
                .code_block_at(head.saturating_sub(1))
                .is_some()
            || self
                .editor
                .parsed
                .styles_in(head - width..head)
                .any(|style| style.style == pumice_core::Style::Code)
        {
            return false;
        }
        let delimiter = if width == 1 { "$" } else { "$$" };
        self.math_edit = Some((MathKind::Inline, head - width));
        self.replace_with_selection(head..head, delimiter, Selection::caret(head), cx);
        true
    }

    pub(super) fn watch_math(&mut self, cx: &mut Context<Self>) {
        if self.math_watch.is_some() || !self.math_renderer.pending() {
            return;
        }
        self.math_watch = Some(cx.spawn(async |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(24))
                    .await;
                let keep = weak
                    .update(cx, |this, cx| {
                        let changed = this.math_renderer.poll();
                        if !changed.is_empty() && !this.editor.source {
                            // 只刷新当前文档中仍使用该 TeX 内容的公式。
                            let offsets = this.editor.view_syntax().map_or_else(Vec::new, |md| {
                                let (doc, _) = this.editor.view();
                                md.math
                                    .iter()
                                    .filter(|formula| {
                                        changed.iter().any(|key| {
                                            formula.kind == key.kind
                                                && doc.slice(formula.content.clone()) == key.tex
                                        })
                                    })
                                    .map(|formula| formula.range.start)
                                    .collect::<Vec<_>>()
                            });
                            this.relayout_math(offsets, cx);
                        }
                        let pending = this.math_renderer.pending();
                        if !pending {
                            this.math_watch = None;
                        }
                        pending
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    pub(super) fn relayout_math(
        &mut self,
        offsets: impl IntoIterator<Item = usize>,
        cx: &mut Context<Self>,
    ) {
        let offsets: Vec<_> = offsets.into_iter().collect();
        if offsets.is_empty() || self.editor.source {
            return;
        }
        let anchor = self.capture_viewport_anchor();
        let width = self.fallback_content_width();
        let mut items = Vec::new();
        for offset in offsets {
            let row = self.editor.rows.row(&self.editor.doc, offset);
            let (_, span) = self.editor.rows.range(&self.editor.doc, row);
            self.editor.shapes.borrow_mut().remove(&span.start);
            items.push(self.editor.item_at(offset));
        }
        items.sort_unstable();
        items.dedup();
        let item_count = self.editor.list_len();
        for ix in items.into_iter().filter(|&ix| ix < item_count) {
            let estimate = self.estimate_item_height(ix, width);
            self.editor.heights.invalidate(ix, Some(estimate));
            self.editor.list.splice(ix..ix + 1, 1);
        }
        self.restore_viewport_anchor(anchor);
        cx.notify();
    }
}

pub(super) fn preview_image(image: FormulaImage, width: Pixels, fit: bool) -> AnyElement {
    let scale = if fit {
        (width / image.width).min(1.0)
    } else {
        1.0
    };
    let height = (image.ascent + image.descent) * scale;
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let _ = window.paint_image(bounds, Corners::default(), image.image.clone(), 0, false);
        },
    )
    .w(image.width * scale)
    .h(height)
    .flex_shrink_0()
    .into_any_element()
}

pub(super) fn math_message(message: impl Into<SharedString>, theme: Theme) -> Div {
    div()
        .text_size(px(metrics::BODY_SIZE * 0.8))
        .text_color(theme.text.secondary)
        .child(message.into())
}
