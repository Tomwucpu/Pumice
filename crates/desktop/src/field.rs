use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Document, Selection};

use crate::{
    editor::{
        Backspace, Copy, Cut, Delete, End, Home, Left, Paste, Right, SelectAll, SelectLeft,
        SelectRight,
    },
    theme::{MONO_FONT, Theme, UI_FONT, metrics},
};

pub struct Field {
    text: Document,
    selection: Selection,
    focus: FocusHandle,
    marked: Option<Range<usize>>,
    layout: Option<(Bounds<Pixels>, ShapedLine)>,
    theme: Theme,
    mono: bool,
    placeholder: Option<SharedString>,
    plain: bool,
    large: bool,
}

impl Field {
    pub fn new(text: &str, theme: Theme, cx: &mut Context<Self>) -> Self {
        Self::build(text, false, theme, cx)
    }

    pub fn new_mono(text: &str, theme: Theme, cx: &mut Context<Self>) -> Self {
        Self::build(text, true, theme, cx)
    }

    fn build(text: &str, mono: bool, theme: Theme, cx: &mut Context<Self>) -> Self {
        Self {
            text: Document::new(text),
            selection: Selection::caret(text.len()),
            focus: cx.focus_handle(),
            marked: None,
            layout: None,
            theme,
            mono,
            placeholder: None,
            plain: false,
            large: false,
        }
    }

    /// 空输入时显示的浅色提示文字。
    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// 无边框形态：用于查找条与命令面板的内嵌输入。
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// 放大字号与高度：用于命令面板。
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection = Selection {
            anchor: 0,
            head: self.text.len(),
        };
        cx.notify();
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

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme.dark != theme.dark {
            self.theme = theme;
            cx.notify();
        }
    }

    fn font_size(&self) -> Pixels {
        if self.mono { px(12.5) } else { px(13.5) }
    }

    fn font_family(&self) -> &'static str {
        if self.mono { MONO_FONT } else { UI_FONT }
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let input = entity.clone();
        let focus = self.focus.clone();
        let selection = self.selection;
        let text: SharedString = self.text().into();
        let empty = text.is_empty();
        let placeholder = self.placeholder.clone().unwrap_or_default();
        let mark = self.marked.clone();
        let theme = self.theme;
        let font_size = if self.large {
            px(14.)
        } else {
            self.font_size()
        };
        let height = if self.large {
            px(46.)
        } else {
            px(metrics::FIELD_H)
        };
        let plain = self.plain;
        let family = self.font_family();
        let focused = self.focus.is_focused(window);
        let line_color = if focused {
            theme.accent
        } else {
            theme.border_strong
        };
        div()
            .id("field")
            .key_context("Editor")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .h(height)
            .w_full()
            .overflow_hidden()
            .text_color(theme.text)
            .text_size(font_size)
            .font_family(family)
            .when(plain, |el| {
                el.px(px(8.)).bg(transparent_black()).rounded(px(0.))
            })
            .when(!plain, |el| {
                el.border_1()
                    .border_color(line_color)
                    .rounded(px(6.))
                    .px(px(10.))
                    .bg(theme.panel_bg)
            })
            .when(focused && !plain, |el| {
                el.shadow(vec![BoxShadow {
                    color: theme.accent_soft.into(),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(6.),
                    spread_radius: px(3.),
                }])
            })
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
                            font: font(family),
                            color: theme.text.into(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let line = window
                            .text_system()
                            .shape_line(text, font_size, &[run], None);
                        let hint = (empty && !placeholder.is_empty()).then(|| {
                            let run = TextRun {
                                len: placeholder.len(),
                                font: font(family),
                                color: theme.text_3.into(),
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            };
                            window.text_system().shape_line(
                                placeholder.clone(),
                                font_size,
                                &[run],
                                None,
                            )
                        });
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
                        (line, shifted, focus, hint)
                    },
                    move |bounds, (line, shifted, focus, hint), window, cx| {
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
                                if range.is_empty() {
                                    theme.accent
                                } else {
                                    theme.sel
                                },
                            ));
                        }
                        let _ = line.paint(shifted.origin, px(30.), window, cx);
                        if let Some(hint) = hint {
                            let _ = hint.paint(shifted.origin, px(30.), window, cx);
                        }
                        if let Some(mark) = mark {
                            let left = shifted.left() + line.x_for_index(mark.start);
                            let right = shifted.left() + line.x_for_index(mark.end);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(left, bounds.bottom() - px(5.)),
                                    size(right - left, px(1.)),
                                ),
                                theme.accent,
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
