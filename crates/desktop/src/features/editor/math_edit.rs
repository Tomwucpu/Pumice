//! 公式编辑复用文档选区、普通输入命令与撤销历史。

use std::{ops::Range, time::Duration};

use gpui::{prelude::*, *};
use pumice_core::{MathKind, MathSpan, Selection};

use super::{
    EditorView,
    code_block,
    layout,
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
        if self.editor.source || self.math_press.is_some() {
            return false;
        }
        let (_, selection) = self.editor.view();
        let selection = selection.range();
        let overlaps =
            selection.start <= formula.range.end && selection.end >= formula.range.start;
        // 块级公式编辑态由显式退出控制（点击块外、Esc、完成），窗口失焦时保持源码面板布局。
        if formula.kind == MathKind::Display
            && self.math_edit == Some((MathKind::Display, formula.range.start))
        {
            return overlaps;
        }
        if !focused {
            return false;
        }
        if self.math_edit == Some((formula.kind, formula.range.start)) {
            // 行内公式源码选区变化不中断编辑。
            return overlaps;
        }
        selection.is_empty()
            && selection.start > formula.range.start
            && selection.end < formula.range.end
    }

    /// 当前正在编辑的块级公式（用于渲染源码面板与高度估算）。
    pub(super) fn editing_display_math(&self) -> Option<&MathSpan> {
        if self.editor.source {
            return None;
        }
        let (MathKind::Display, start) = self.math_edit? else {
            return None;
        };
        self.math_by_start(start)
            .filter(|formula| formula.kind == MathKind::Display)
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

    pub(super) fn finish_math_block(&mut self, start: usize, cx: &mut Context<Self>) {        let Some(formula) = self.math_by_start(start) else {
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
        if let Some((MathKind::Display, start)) = self.math_edit
            && self
                .math_by_start(start)
                .is_some_and(|formula| formula.kind == MathKind::Display)
        {
            self.finish_math_block(start, cx);
            return true;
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

    pub(super) fn copy_math_source(&mut self, start: usize, cx: &mut Context<Self>) {
        let Some(formula) = self.math_by_start(start).cloned() else {
            return;
        };
        if formula.kind != MathKind::Display {
            return;
        }
        let range = math_copy_range(&self.editor.doc, &formula);
        code_block::copy_code_block(self, start, range, cx);
    }

    /// 估算块级公式（折叠态图片或编辑态源码面板+实时预览卡片）的像素高度。
    pub(super) fn estimate_math_block_height(
        &self,
        formula: &MathSpan,
        content_width: f32,
        dark: bool,
    ) -> Option<f32> {
        if self.editor.source || formula.kind != MathKind::Display {
            return None;
        }
        let key = self.math_key(formula, px(metrics::BODY_SIZE), dark);
        if self.math_edit == Some((formula.kind, formula.range.start)) {
            let image_h = match self.math_renderer.get(&key, false, true) {
                Some(Ok(image)) => f32::from(image.ascent + image.descent),
                _ => return None,
            };
            let doc = &self.editor.doc;
            let mut source_h = if formula.content.is_empty() {
                metrics::CODE_LINE_HEIGHT
            } else {
                let first = doc.line_at(formula.content.start);
                let close_line = doc.line_at(formula.close.start);
                let last = close_line.saturating_sub(1).max(first);
                let total = last.saturating_sub(first) + 1;
                let gutter = layout::code_gutter_width(total);
                let code_w = (content_width - gutter - 48.0).max(80.0);
                let mut h = 0.0f32;
                for line in first..=last {
                    let (_, raw) = doc.line(line);
                    h += layout::estimate_wrapped_lines(
                        &raw,
                        code_w,
                        metrics::CODE_FONT_SIZE,
                        true,
                    ) * metrics::CODE_LINE_HEIGHT;
                }
                h.max(metrics::CODE_LINE_HEIGHT)
            };
            source_h += metrics::CODE_PAD_TOP + metrics::CODE_PAD_BOTTOM;
            // 预览卡片：上下内边距 + 标题行 + 间距 + 公式图高度。
            let preview_h = 10.0 * 2.0 + 24.0 + 6.0 + image_h;
            return Some(source_h + 6.0 + preview_h);
        }
        match self.math_renderer.get(&key, false, false) {
            Some(Ok(image)) => Some(f32::from(image.ascent + image.descent)),
            _ => None,
        }
    }

    /// 编辑态公式的实时预览卡片：位于源码面板下方，点击卡片不退出源码编辑。
    pub(super) fn render_math_live_preview(
        &self,
        start: usize,
        width: Pixels,
        theme: Theme,
        content: AnyElement,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let finish_owner = entity.clone();
        div()
            .id(("math-live-preview", start))
            .mt(px(6.))
            .w(width)
            .px(px(16.))
            .py(px(10.))
            .rounded(px(8.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .flex()
            .flex_col()
            .gap(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.text.muted)
                            .child("公式实时预览"),
                    )
                    .child(super::diagram_edit::action_chip(
                        ("finish-math", start),
                        "完成",
                        theme,
                        false,
                        move |_, _, cx| {
                            finish_owner.update(cx, |this, cx| {
                                this.finish_math_block(start, cx);
                            });
                        },
                    )),
            )
            .child(content)
            .into_any_element()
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

/// 块级公式可复制正文范围（去掉末尾换行，保留全部源码空白）。
pub(super) fn math_copy_range(
    doc: &pumice_core::Document,
    formula: &MathSpan,
) -> Range<usize> {
    let content = doc.slice(formula.content.clone());
    let len = content.trim_end_matches(['\r', '\n']).len();
    formula.content.start..formula.content.start + len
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
