//! 单行文本输入框（读取全局主题 `cx.theme()`）与通用 Enter/Esc 键盘包装辅助。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Document, Selection};

use crate::ui::{
    caret::{caret_bounds, spawn_caret_blink},
    theme::{ActiveTheme, MONO_FONT, UI_FONT, metrics},
};

actions!(
    editor,
    [
        Left,
        Right,
        SelectLeft,
        SelectRight,
        Home,
        End,
        Backspace,
        Delete,
        SelectAll,
        Copy,
        Cut,
        Paste,
    ]
);

/// 为包裹输入框的容器统一绑定 Enter 提交与 Escape 取消。
pub fn bind_submit_cancel<E: InteractiveElement>(
    el: E,
    on_enter: impl Fn(&mut Window, &mut App) + 'static,
    on_esc: impl Fn(&mut Window, &mut App) + 'static,
) -> E {
    el.on_key_down(move |event: &KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
        "enter" => {
            on_enter(window, cx);
            cx.stop_propagation();
        }
        "escape" => {
            on_esc(window, cx);
            cx.stop_propagation();
        }
        _ => {}
    })
}

pub struct Field {
    text: Document,
    content_version: u64,
    selection: Selection,
    focus: FocusHandle,
    marked: Option<Range<usize>>,
    layout: Option<(Bounds<Pixels>, ShapedLine)>,
    mono: bool,
    placeholder: Option<SharedString>,
    suffix: Option<SharedString>,
    integer_max: Option<u32>,
    plain: bool,
    borderless_idle: bool,
    large: bool,
    inline: bool,
    compact: bool,
    font_size_override: Option<Pixels>,
    line_height_override: Option<Pixels>,
    height_override: Option<Pixels>,
    weight: FontWeight,
    text_color_override: Option<Rgba>,
    alignment: Alignment,
    dragging: bool,
    pending_click: Option<Point<Pixels>>,
    caret_on: bool,
    blink_focused: bool,
    blink: Option<Task<()>>,
}

impl Field {
    pub fn new(text: &str, cx: &mut Context<Self>) -> Self {
        Self::build(text, false, cx)
    }

    pub fn new_mono(text: &str, cx: &mut Context<Self>) -> Self {
        Self::build(text, true, cx)
    }

    fn build(text: &str, mono: bool, cx: &mut Context<Self>) -> Self {
        Self {
            text: Document::new(text),
            content_version: 0,
            selection: Selection::caret(text.len()),
            focus: cx.focus_handle(),
            marked: None,
            layout: None,
            mono,
            placeholder: None,
            suffix: None,
            integer_max: None,
            plain: false,
            borderless_idle: false,
            large: false,
            inline: false,
            compact: false,
            font_size_override: None,
            line_height_override: None,
            height_override: None,
            weight: FontWeight::NORMAL,
            text_color_override: None,
            alignment: Alignment::None,
            dragging: false,
            pending_click: None,
            caret_on: true,
            blink_focused: false,
            blink: None,
        }
    }

    /// 无边框内联单元格模式：复用单元格外边距与字形排版，避免进入编辑时发生布局跳动。
    pub fn inline_cell(
        mut self,
        font_size: Pixels,
        line_height: Pixels,
        weight: FontWeight,
        color: Rgba,
        alignment: Alignment,
        click_at: Option<Point<Pixels>>,
    ) -> Self {
        self.inline = true;
        self.plain = true;
        self.font_size_override = Some(font_size);
        self.line_height_override = Some(line_height);
        self.weight = weight;
        self.text_color_override = Some(color);
        self.alignment = alignment;
        self.pending_click = click_at;
        self
    }

    pub fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(index) = self.point_index(position)
            && self.selection.head != index
        {
            self.selection.head = index;
            cx.notify();
        }
    }

    pub fn end_drag(&mut self) {
        self.dragging = false;
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// 空输入时显示的浅色提示文字。
    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// 运行时更新空输入提示文字。
    pub fn set_placeholder(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let next = Some(text.into());
        if self.placeholder != next {
            self.placeholder = next;
            cx.notify();
        }
    }

    /// 输入框右侧内置单位后缀（仅在非 `plain` 形态下显示）。
    pub fn suffix(mut self, text: impl Into<SharedString>) -> Self {
        self.suffix = Some(text.into());
        self
    }

    /// 限制为 `0..=max` 的纯数字整数（允许临时清空以便重新输入），超界或非数字直接拦截。
    pub fn integer_max(mut self, max: u32) -> Self {
        self.integer_max = Some(max);
        self
    }

    fn allows_edit(&self, range: &Range<usize>, text: &str) -> bool {
        let Some(max) = self.integer_max else {
            return true;
        };
        let current = self.text();
        let start = range.start.min(current.len());
        let end = range.end.min(current.len()).max(start);
        let mut candidate = String::with_capacity(current.len() - (end - start) + text.len());
        candidate.push_str(&current[..start]);
        candidate.push_str(text);
        candidate.push_str(&current[end..]);
        candidate.is_empty()
            || (candidate.bytes().all(|b| b.is_ascii_digit())
                && candidate.parse::<u32>().is_ok_and(|n| n <= max))
    }

    /// 无边框形态：用于查找条与命令面板的内嵌输入。
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// 失焦时隐藏描边与背景，仅在聚焦时显示聚焦描边与面板底色。
    pub fn borderless_idle(mut self) -> Self {
        self.borderless_idle = true;
        self
    }

    /// 放大字号与高度：用于命令面板。
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// 紧凑形态：用于文件树内联重命名、内联新建与侧栏搜索框。
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// 显式覆写输入框字号（不影响其他位置的默认形态）。
    pub fn with_font_size(mut self, size: Pixels) -> Self {
        self.font_size_override = Some(size);
        self
    }

    /// 显式覆写输入框高度（未单独指定行高时按边框厚度自动推导内层行高）。
    pub fn with_height(mut self, height: Pixels) -> Self {
        self.height_override = Some(height);
        self
    }

    /// 居中对齐单行文本（用于数值步进框等窄输入场景）。
    pub fn centered(mut self) -> Self {
        self.alignment = Alignment::Center;
        self
    }

    pub fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let start = self.text.floor_boundary(range.start.min(self.text.len()));
        let end = self
            .text
            .floor_boundary(range.end.min(self.text.len()))
            .max(start);
        self.selection = Selection {
            anchor: start,
            head: end,
        };
        cx.notify();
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

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn selected_text(&self) -> String {
        let range = self.selection.range();
        self.text.slice(range)
    }

    pub fn apply_edit_plan(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        if !self.allows_edit(&range, replacement) {
            return;
        }
        let changed = !range.is_empty() || !replacement.is_empty();
        self.text.edit(range, replacement, self.selection, selection);
        if changed {
            self.content_version = self.content_version.wrapping_add(1);
        }
        self.selection = selection;
        if self.blink_focused {
            self.restart_blink(cx);
        } else {
            self.caret_on = true;
        }
        cx.notify();
    }

    pub fn paste_text(&mut self, raw: &str, plain: bool, cx: &mut Context<Self>) {
        let sanitized = raw.replace(['\r', '\n'], " ");
        if plain {
            self.modify(self.selection.range(), &sanitized, cx);
        } else {
            let text = self.text();
            let plan = pumice_core::plan_paste(&text, self.selection, &sanitized);
            self.apply_edit_plan(plan.range, &plan.replacement, plan.selection, cx);
        }
    }

    pub fn text(&self) -> String {
        self.text.snapshot().to_string()
    }

    /// 返回文本内容编辑版本号（仅在实际文本变更时递增，光标闪烁/选区变化不改变此值）。
    pub fn content_version(&self) -> u64 {
        self.content_version
    }

    pub fn set(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.text() != text {
            self.content_version = self.content_version.wrapping_add(1);
        }
        self.text = Document::new(text);
        self.selection = Selection::caret(text.len());
        self.marked = None;
        cx.notify();
    }

    pub fn set_text_color_override(&mut self, color: Option<Rgba>) {
        self.text_color_override = color;
    }

    fn font_size(&self) -> Pixels {
        if let Some(size) = self.font_size_override {
            size
        } else if self.compact || self.mono {
            px(12.5)
        } else {
            px(13.5)
        }
    }

    fn word_range_at(&self, index: usize) -> Range<usize> {
        let text = self.text();
        let index = index.min(text.len());
        let mut start = 0;
        let mut end = text.len();
        for (i, ch) in text.char_indices() {
            if i < index && ch.is_whitespace() {
                start = i + ch.len_utf8();
            } else if i >= index && ch.is_whitespace() {
                end = i;
                break;
            }
        }
        if start < end {
            start..end
        } else {
            0..text.len()
        }
    }

    fn font_family(&self) -> &'static str {
        if self.mono { MONO_FONT } else { UI_FONT }
    }

    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.blink.take();
        self.caret_on = true;
        self.blink = Some(spawn_caret_blink(cx, |this, _| {
            this.caret_on = !this.caret_on;
        }));
    }

    fn stop_blink(&mut self) {
        self.blink.take();
        self.caret_on = true;
    }

    fn sync_blink(&mut self, focused: bool, cx: &mut Context<Self>) {
        if focused && !self.blink_focused {
            self.blink_focused = true;
            self.restart_blink(cx);
        } else if !focused && self.blink_focused {
            self.blink_focused = false;
            self.stop_blink();
        }
    }

    fn modify(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        if !self.allows_edit(&range, text) {
            return;
        }
        let changed = !range.is_empty() || !text.is_empty();
        let after = Selection::caret(range.start + text.len());
        self.text.edit(range, text, self.selection, after);
        if changed {
            self.content_version = self.content_version.wrapping_add(1);
        }
        self.selection = after;
        if self.blink_focused {
            self.restart_blink(cx);
        } else {
            self.caret_on = true;
        }
        cx.notify();
    }

    /// 移动光标或选区；内联模式下在纯光标且已贴边时返回 `false` 以便交由外层容器处理跨格导航。
    fn move_by(&mut self, forward: bool, extend: bool, cx: &mut Context<Self>) -> bool {
        let range = self.selection.range();
        if self.inline
            && !extend
            && range.is_empty()
            && ((!forward && self.selection.head == 0)
                || (forward && self.selection.head >= self.text.len()))
        {
            return false;
        }
        let index = if !extend && !range.is_empty() {
            if forward { range.end } else { range.start }
        } else {
            self.text.grapheme(self.selection.head, forward)
        };
        self.selection.head = index;
        if !extend {
            self.selection.anchor = index;
        }
        if self.blink_focused {
            self.restart_blink(cx);
        } else {
            self.caret_on = true;
        }
        cx.notify();
        true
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
        let suffix = (!self.plain).then(|| self.suffix.clone()).flatten();
        let has_suffix = suffix.is_some();
        let mark = self.marked.clone();
        let theme = *cx.theme();
        let font_size = if self.large {
            px(14.)
        } else {
            self.font_size()
        };
        let focused = self.focus.is_focused(window);
        self.sync_blink(focused, cx);
        let caret_on = self.caret_on;
        let base_height = self.height_override.unwrap_or_else(|| {
            if self.large {
                px(44.)
            } else if self.compact {
                px(24.)
            } else {
                px(metrics::FIELD_H)
            }
        });
        let line_height = self.line_height_override.unwrap_or_else(|| {
            if self.large && self.height_override.is_none() {
                px(44.)
            } else if self.plain {
                base_height
            } else if focused || self.borderless_idle {
                base_height - px(3.)
            } else {
                base_height - px(2.)
            }
        });
        let height = if self.inline { line_height } else { base_height };
        let plain = self.plain;
        let borderless_idle = self.borderless_idle;
        let inline = self.inline;
        let compact = self.compact;
        let weight = self.weight;
        let alignment = self.alignment;
        let text_color = self.text_color_override.unwrap_or(theme.text.primary);
        let family = self.font_family();
        let line_color = if focused {
            theme.accent.primary
        } else {
            theme.borders.strong
        };
        div()
            .id("field")
            .key_context("Field")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .h(height)
            .w_full()
            .overflow_hidden()
            .text_color(text_color)
            .text_size(font_size)
            .font_family(family)
            .when(plain && !inline, |el| {
                el.px(px(8.)).bg(transparent_black()).rounded(px(0.))
            })
            .when(inline, |el| {
                el.px(px(0.)).py(px(0.)).bg(transparent_black()).rounded(px(0.))
            })
            .when(!plain, |el| {
                // 聚焦态加粗至 1.5px 并加大圆角以削弱边缘锯齿；水平内边距同步补偿 0.5px 防止文字跳动。
                let radius = px(if compact { 6. } else { 8. });
                let use_thick_border = focused || borderless_idle;
                let pad_x = if compact {
                    if has_suffix {
                        if use_thick_border { px(5.5) } else { px(6.) }
                    } else if use_thick_border {
                        px(7.5)
                    } else {
                        px(8.)
                    }
                } else if use_thick_border {
                    px(9.5)
                } else {
                    px(10.)
                };
                let bg_color = if borderless_idle && !focused {
                    transparent_black()
                } else {
                    theme.surfaces.panel_bg.into()
                };
                let border_color = if borderless_idle && !focused {
                    transparent_black()
                } else {
                    line_color.into()
                };
                let hover_bg = crate::ui::theme::fade(
                    theme.text.primary,
                    if theme.dark { 0.06 } else { 0.045 },
                );
                el.when(use_thick_border, |el| el.border(px(1.5)))
                    .when(!use_thick_border, |el| el.border_1())
                    .border_color(border_color)
                    .rounded(radius)
                    .px(pad_x)
                    .bg(bg_color)
                    .when(borderless_idle && !focused, |el| {
                        el.hover(move |s| s.bg(hover_bg))
                    })
                    .when(has_suffix, |el| el.flex().items_center().gap(px(2.)))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window);
                    this.blink_focused = true;
                    this.restart_blink(cx);
                    if let Some(index) = this.point_index(event.position) {
                        if event.click_count >= 3 {
                            this.selection = Selection {
                                anchor: 0,
                                head: this.text.len(),
                            };
                            this.dragging = false;
                        } else if event.click_count == 2 {
                            let range = this.word_range_at(index);
                            this.selection = Selection {
                                anchor: range.start,
                                head: range.end,
                            };
                            this.dragging = false;
                        } else {
                            if !event.modifiers.shift {
                                this.selection.anchor = index;
                            }
                            this.selection.head = index;
                            this.dragging = true;
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.dragging && event.pressed_button == Some(MouseButton::Left) {
                    if this.inline
                        && let Some((bounds, _)) = &this.layout
                        && (event.position.x < bounds.left()
                            || event.position.x > bounds.right()
                            || event.position.y < bounds.top()
                            || event.position.y > bounds.bottom())
                    {
                        // 内联模式拖出单元格边界时放行给父级，切换为跨格框选。
                        return;
                    }
                    this.drag_to(event.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = false),
            )
            .on_action(cx.listener(|this, _: &Left, _, cx| {
                if !this.move_by(false, false, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &Right, _, cx| {
                if !this.move_by(true, false, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| {
                let _ = this.move_by(false, true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| {
                let _ = this.move_by(true, true, cx);
            }))
            .on_action(cx.listener(|this, _: &Home, _, cx| {
                this.selection = Selection::caret(0);
                if this.blink_focused {
                    this.restart_blink(cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &End, _, cx| {
                this.selection = Selection::caret(this.text.len());
                if this.blink_focused {
                    this.restart_blink(cx);
                }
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
                        let mut font_desc = font(family);
                        font_desc.weight = weight;
                        let run = TextRun {
                            len: text.len(),
                            font: font_desc.clone(),
                            color: text_color.into(),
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
                                font: font_desc,
                                color: theme.text.muted.into(),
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
                        let align_offset = match alignment {
                            Alignment::Center => (bounds.size.width - line.width).max(px(0.)) * 0.5,
                            Alignment::Right => (bounds.size.width - line.width).max(px(0.)),
                            Alignment::None | Alignment::Left => px(0.),
                        };
                        let scroll = if focus.is_focused(window) {
                            (line.x_for_index(selection.head) + px(4.) - bounds.size.width)
                                .max(px(0.))
                        } else {
                            px(0.)
                        };
                        let shifted = Bounds::new(
                            point(bounds.origin.x + align_offset - scroll, bounds.origin.y),
                            bounds.size,
                        );
                        (line, shifted, focus, hint)
                    },
                    move |bounds, (line, shifted, focus, hint), window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, input), cx);
                        let active_selection = entity.update(cx, |this, _| {
                            if let Some(click) = this.pending_click.take() {
                                let index = line.closest_index_for_x(click.x - shifted.left());
                                this.selection = Selection::caret(index);
                                this.dragging = true;
                            }
                            this.selection
                        });
                        if focus.is_focused(window) {
                            let range = active_selection.range();
                            let left = shifted.left() + line.x_for_index(range.start);
                            let right = shifted.left() + line.x_for_index(range.end);
                            if range.is_empty() {
                                if caret_on {
                                    window.paint_quad(fill(
                                        caret_bounds(
                                            left,
                                            shifted.top(),
                                            font_size,
                                            line_height,
                                            window.scale_factor(),
                                        ),
                                        theme.accent.primary,
                                    ));
                                }
                            } else {
                                let (sel_top, sel_h) = if inline || compact {
                                    (shifted.top() + px(2.), (line_height - px(4.)).max(px(14.)))
                                } else {
                                    let h = (font_size * 1.55)
                                        .min(line_height - px(4.))
                                        .max(px(16.));
                                    (shifted.top() + (line_height - h) * 0.5, h)
                                };
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(left, sel_top),
                                        size((right - left).max(px(1.5)), sel_h),
                                    ),
                                    theme.states.sel,
                                ));
                            }
                        }
                        let _ = line.paint(shifted.origin, line_height, window, cx);
                        if let Some(hint) = hint {
                            let hint_origin = if focus.is_focused(window) {
                                point(shifted.origin.x + px(4.), shifted.origin.y)
                            } else {
                                shifted.origin
                            };
                            let _ = hint.paint(hint_origin, line_height, window, cx);
                        }
                        if let Some(mark) = mark {
                            let left = shifted.left() + line.x_for_index(mark.start);
                            let right = shifted.left() + line.x_for_index(mark.end);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(left, bounds.bottom() - px(3.)),
                                    size(right - left, px(1.)),
                                ),
                                theme.accent.primary,
                            ));
                        }
                        entity.update(cx, |this, _| this.layout = Some((shifted, line)));
                    },
                )
                .when(has_suffix, |el| el.flex_1().min_w(px(0.)).h_full())
                .when(!has_suffix, |el| el.size_full()),
            )
            .when_some(suffix, |el, unit| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(theme.text.muted)
                        .child(unit),
                )
            })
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
