use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Document, Selection};

use crate::editor::{
    Backspace, Copy, Cut, Delete, End, Home, Left, Paste, Right, SelectAll, SelectLeft, SelectRight,
};

pub struct Field {
    text: Document,
    selection: Selection,
    focus: FocusHandle,
    marked: Option<Range<usize>>,
    layout: Option<(Bounds<Pixels>, ShapedLine)>,
}

impl Field {
    pub fn new(text: &str, cx: &mut Context<Self>) -> Self {
        Self {
            text: Document::new(text),
            selection: Selection::caret(text.len()),
            focus: cx.focus_handle(),
            marked: None,
            layout: None,
        }
    }

    pub fn focus(&self) -> &FocusHandle {
        &self.focus
    }
    pub fn text(&self) -> String {
        self.text.snapshot().to_string()
    }

    pub fn set(&mut self, text: &str, cx: &mut Context<Self>) {
        self.text = Document::new(text);
        self.selection = Selection::caret(text.len());
        self.marked = None;
        cx.notify();
    }

    fn modify(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        let after = Selection::caret(range.start + text.len());
        // 单行字段共享文档的 UTF-8 和字素处理。
        self.text.edit(range, text, self.selection, after);
        self.selection = after;
        cx.notify();
    }

    fn move_by(&mut self, forward: bool, extend: bool, cx: &mut Context<Self>) {
        let range = self.selection.range();
        let index = if !extend && !range.is_empty() {
            if forward { range.end } else { range.start }
        } else {
            self.text.grapheme(self.selection.head, forward)
        };
        self.selection.head = index;
        if !extend {
            self.selection.anchor = index;
        }
        cx.notify();
    }

    fn delete(&mut self, forward: bool, cx: &mut Context<Self>) {
        let mut range = self.selection.range();
        if range.is_empty() {
            let next = self.text.grapheme(range.start, forward);
            range = next.min(range.start)..next.max(range.start);
        }
        self.modify(range, "", cx);
    }

    fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        let range = self.selection.range();
        if range.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(self.text.slice(range.clone())));
        if cut {
            self.modify(range, "", cx);
        }
    }

    fn point_index(&self, p: Point<Pixels>) -> Option<usize> {
        let (bounds, line) = self.layout.as_ref()?;
        Some(line.closest_index_for_x(p.x - bounds.left()))
    }
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let input = entity.clone();
        let focus = self.focus.clone();
        let selection = self.selection;
        let text: SharedString = self.text().into();
        let mark = self.marked.clone();
        div()
            .id("field")
            .key_context("Editor")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .h(px(32.))
            .w_full()
            .overflow_hidden()
            .border_1()
            .border_color(rgb(0x9eb9c7))
            .rounded_sm()
            .px_2()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window);
                    if let Some(index) = this.point_index(event.position) {
                        this.selection = Selection::caret(index);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|this, _: &Left, _, cx| this.move_by(false, false, cx)))
            .on_action(cx.listener(|this, _: &Right, _, cx| this.move_by(true, false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| this.move_by(false, true, cx)))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| this.move_by(true, true, cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| {
                this.selection = Selection::caret(0);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &End, _, cx| {
                this.selection = Selection::caret(this.text.len());
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selection = Selection {
                    anchor: 0,
                    head: this.text.len(),
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.delete(false, cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.delete(true, cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(false, cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.copy(true, cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|data| data.text()) {
                    if text.contains(['\r', '\n', '\t']) {
                        cx.propagate();
                    } else {
                        this.modify(this.selection.range(), &text, cx);
                    }
                }
            }))
            .child(
                canvas(
                    move |bounds, window, _| {
                        let run = TextRun {
                            len: text.len(),
                            font: font("Segoe UI"),
                            color: rgb(0x202b32).into(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let line = window.text_system().shape_line(text, px(15.), &[run], None);
                        let scroll = if focus.is_focused(window) {
                            (line.x_for_index(selection.head) + px(4.) - bounds.size.width)
                                .max(px(0.))
                        } else {
                            px(0.)
                        };
                        let shifted = Bounds::new(
                            point(bounds.origin.x - scroll, bounds.origin.y),
                            bounds.size,
                        );
                        (line, shifted, focus)
                    },
                    move |bounds, (line, shifted, focus), window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, input), cx);
                        if focus.is_focused(window) {
                            let range = selection.range();
                            let left = shifted.left() + line.x_for_index(range.start);
                            let right = shifted.left() + line.x_for_index(range.end);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(left, bounds.top() + px(4.)),
                                    size((right - left).max(px(1.)), px(24.)),
                                ),
                                rgb(if range.is_empty() { 0x1b6480 } else { 0xc7e5f1 }),
                            ));
                        }
                        let _ = line.paint(shifted.origin, px(30.), window, cx);
                        if let Some(mark) = mark {
                            let left = shifted.left() + line.x_for_index(mark.start);
                            let right = shifted.left() + line.x_for_index(mark.end);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(left, bounds.bottom() - px(5.)),
                                    size(right - left, px(1.)),
                                ),
                                rgb(0x1b6480),
                            ));
                        }
                        entity.update(cx, |this, _| this.layout = Some((shifted, line)));
                    },
                )
                .size_full(),
            )
    }
}

impl EntityInputHandler for Field {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.text.from_utf16(range.start)..self.text.from_utf16(range.end);
        *actual = Some(self.text.to_utf16(range.start)..self.text.to_utf16(range.end));
        Some(self.text.slice(range))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = self.selection.range();
        Some(UTF16Selection {
            range: self.text.to_utf16(range.start)..self.text.to_utf16(range.end),
            reversed: self.selection.head < self.selection.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let range = self.marked.as_ref()?;
        Some(self.text.to_utf16(range.start)..self.text.to_utf16(range.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|range| self.text.from_utf16(range.start)..self.text.from_utf16(range.end))
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| self.selection.range());
        self.marked = None;
        self.modify(range, &text.replace(['\r', '\n'], ""), cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_text_in_range(range, text, window, cx);
        self.marked =
            Some(self.selection.head - text.len().min(self.selection.head)..self.selection.head);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (bounds, line) = self.layout.as_ref()?;
        Some(Bounds::new(
            point(
                bounds.left() + line.x_for_index(self.text.from_utf16(range.start)),
                bounds.top(),
            ),
            size(px(1.), bounds.size.height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.text.to_utf16(self.point_index(point)?))
    }
}
