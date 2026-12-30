//! 编辑器鼠标命中测试（跨正文/表格/HTML 块）与点击/拖选/修饰键指针交互状态机。

use gpui::{prelude::*, *};

use super::super::{
    EditorEvent, EditorView, code_block,
    geometry::{hit, nearest_prose_hit},
    reveal,
    state::{TextDrag, emoji_click_selection},
};
use crate::features::table;

impl EditorView {
    pub(in super::super) fn hit_revealed_picture_preview(&self, pos: Point<Pixels>) -> Option<usize> {
        let freeze = self.active_reveal_freeze()?;
        let syntax = self.editor.view_syntax()?;
        if !self.editor.list.viewport_bounds().contains(&pos) {
            return None;
        }
        let previews = self.picture.preview_bounds.borrow();
        freeze.pictures.iter().find_map(|start| {
            let preview = previews.get(start)?;
            let picture = reveal::picture_by_start(syntax, *start)?;
            preview.drag_endpoint(pos, self.editor.selection.anchor, &picture.range)
        })
    }

    /// 跨正文、GFM 表格与 HTML 块（含 HTML `<table>`）的统一文档坐标命中入口。
    ///
    /// 优先按当前可见帧的同行带精确命中（含表格左右页边距同行首/尾定位），
    /// 若落在块间垂直空隙且 `nearest = true`，则在三类可见块之间选择纵向距离真实最近的候选。
    pub(in super::super) fn hit_document_offset(
        &self,
        pos: Point<Pixels>,
        anchor: usize,
        nearest: bool,
    ) -> Option<usize> {
        if !self.editor.source {
            if let Some(hit) = table::hit_table_at(self, pos, anchor) {
                return Some(hit.offset);
            }
            if let Some(offset) = self.hit_html_offset(pos) {
                return Some(offset);
            }
        }
        let layouts = self.editor.layouts.borrow();
        if let Some(offset) = hit(&layouts, pos, false) {
            return Some(offset);
        }
        if !nearest {
            return None;
        }
        let mut best: Option<(Pixels, usize)> = nearest_prose_hit(&layouts, pos);
        if !self.editor.source {
            if let Some((dy, table_hit)) = table::nearest_table_hit(self, pos, anchor)
                && best.as_ref().is_none_or(|(d, _)| dy < *d)
            {
                best = Some((dy, table_hit.offset));
            }
            if let Some((dy, html_off)) = self.nearest_html_hit(pos)
                && best.as_ref().is_none_or(|(d, _)| dy < *d)
            {
                best = Some((dy, html_off));
            }
        }
        best.map(|(_, offset)| offset)
    }

    pub(super) fn bind_editor_mouse(&self, el: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        el.on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                this.handle_editor_right_click(event.position, None, window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                this.editor.cancel_scroll_animations();
                this.editor.keyboard_reveal = None;
                this.typewriter.focus_scroll_suspended = false;
                let readonly = this.readonly;
                let anchor = this.editor.selection.anchor;
                // 点击已展开块级图片预览行左右的空白留白区域时，直接原位平滑收起而不误命中顶部源码行。
                let margin_dismiss_pic = if !readonly && !this.editor.source {
                    this.active_picture_start(this.is_edit_focused(window))
                        .and_then(|active_pic| {
                            let preview = this
                                .picture
                                .preview_bounds
                                .borrow()
                                .get(&active_pic)
                                .copied()?;
                            (preview.dismiss_in_margin
                                && event.position.y >= preview.frame.top()
                                && event.position.y <= preview.frame.bottom()
                                && (event.position.x < preview.frame.left()
                                    || event.position.x > preview.frame.right()))
                                .then_some(active_pic)
                        })
                } else {
                    None
                };
                if let Some(active_pic) = margin_dismiss_pic {
                    this.editor.focus.focus(window);
                    this.dismiss_picture_edit(active_pic, cx);
                    return;
                }
                let prev_active_picture = (!readonly && !this.editor.source)
                    .then(|| this.active_picture_start(this.is_edit_focused(window)))
                    .flatten();
                let mut offset = this.hit_document_offset(event.position, anchor, true);
                // 页边距命中折叠 HTML 时，与卡片内按下一样，等松手后再判定是否打开源码。
                if !this.editor.source
                    && let Some(block) = offset.and_then(|at| {
                        this.html_block_at(at).filter(|block| block.range.contains(&at))
                    })
                    && !this.editing_html(block, this.is_edit_focused(window))
                {
                    this.begin_html_press(
                        block.range.start,
                        event.position,
                        event.click_count,
                        event.modifiers.shift,
                        false,
                        window,
                        cx,
                    );
                    return;
                }
                // 在修改选区或退出表格前捕获完整按下前展开快照，并在 `table::grid_leave` 之后安装，
                // 防止表格退出流程清空冻结态导致拖选期间行内语法动态展开闪烁。
                let pre_press_freeze = this.capture_reveal_snapshot(window);
                cx.emit(EditorEvent::Interacted);
                if !readonly {
                    this.editor.caret_on = true;
                }
                this.editor.expanded_inline = None;
                this.picture.selected = None;
                this.picture.dismissed = None;
                this.picture.pending_expand_reveal = None;
                this.picture.deferred_caret_reveal = None;
                this.html.press = None;
                if !readonly
                    && !this.editor.source
                    && !event.modifiers.shift
                    && !event.modifiers.control
                    && !event.modifiers.platform
                    && let Some(at) = offset
                    && let Some(range) = this
                        .editor
                        .layouts
                        .borrow()
                        .values()
                        .find_map(|layout| layout.replacement_at(event.position))
                {
                    offset = Some(at.clamp(range.start, range.end));
                }
                this.suggest.emoji_press = (!readonly
                    && !this.editor.source
                    && !event.modifiers.shift
                    && !event.modifiers.control
                    && !event.modifiers.platform)
                    .then(|| this.editor.layouts.borrow().values().find_map(|layout| layout.emoji_at(event.position)))
                    .flatten();
                if this.suggest.emoji_press.is_none()
                    && let Some(emoji_start) = this.suggest.emoji_edit
                {
                    let keep = offset.is_some_and(|at| {
                        this.editor
                            .view_syntax()
                            .and_then(|s| s.emojis.iter().find(|e| e.range.start == emoji_start))
                            .is_some_and(|e| e.range.start < at && at < e.range.end)
                    });
                    if !keep {
                        this.suggest.emoji_edit = None;
                    }
                }
                this.math.press = (!readonly
                    && !this.editor.source
                    && !event.modifiers.shift
                    && !event.modifiers.control
                    && !event.modifiers.platform)
                    .then(|| this.editor.layouts.borrow().values().find_map(|layout| layout.formula_at(event.position)))
                    .flatten();
                // 源码区内点击或拖选应保留公式编辑态；仅点击公式范围外才退出。
                let prev_math_edit = this.math.edit;
                let keep_math = if readonly || this.editor.source || this.math.press.is_some() {
                    None
                } else if let Some(current @ (kind, start)) = this.math.edit {
                    let inside = offset.is_some_and(|at| {
                        this.math_by_start(start).is_some_and(|formula| {
                            formula.kind == kind
                                && at >= formula.range.start
                                && at <= formula.range.end
                        })
                    });
                    inside.then_some(current)
                } else {
                    // 仅当该公式在按下前已处于源码展开态（例如键盘进入行内公式后点击内部）时，
                    // 才在按下阶段提升为显式 `math_edit`，避免点击折叠公式边缘误展开。
                    offset.and_then(|at| {
                        this.math_at(at).and_then(|formula| {
                            let was_open = formula.kind == pumice_core::MathKind::Inline
                                && pre_press_freeze
                                    .as_ref()
                                    .is_some_and(|snap| snap.inline_maths.contains(&formula.range.start));
                            (was_open && at >= formula.range.start && at <= formula.range.end)
                                .then_some((formula.kind, formula.range.start))
                        })
                    })
                };
                this.math.edit = keep_math;
                let prev_math = prev_math_edit
                    .filter(|prev| keep_math != Some(*prev))
                    .filter(|(kind, _)| *kind == pumice_core::MathKind::Display)
                    .map(|(_, start)| start);
                let prev_diagram = (!this.editor.source)
                    .then(|| {
                        this.diagram.edit.take().or_else(|| {
                            this.mermaid_block_at(this.editor.selection.head)
                                .map(|b| b.range.start)
                        })
                    })
                    .flatten();
                let prev_html = (!this.editor.source)
                    .then(|| {
                        this.html.edit.take().or_else(|| {
                            this.html_block_at(this.editor.selection.head)
                                .map(|b| b.range.start)
                        })
                    })
                    .flatten();
                table::grid_leave(this, window, cx);
                code_block::commit_lang_edit(this, None, window, cx);
                this.editor.preferred_x.set(None);

                if event.modifiers.platform || event.modifiers.control {
                    let eq_label = (!this.editor.source)
                        .then(|| {
                            this.editor
                                .layouts
                                .borrow()
                                .values()
                                .find_map(|layout| layout.eq_link_at(event.position))
                        })
                        .flatten();
                    if let Some(label) = eq_label {
                        if let Some(target) = this
                            .editor
                            .view_syntax()
                            .and_then(|syntax| syntax.math_index.label_entry(&label))
                            .map(|entry| entry.block_start)
                        {
                            this.jump_top(target, window, cx);
                        }
                        this.editor.focus.focus(window);
                        return;
                    }
                    if let Some(at) = offset
                        && let Some(fref) = this.editor.parsed.footnote_ref_at(at).cloned()
                    {
                        let anchor = this.footnote_ref_bounds(&fref.range);
                        this.jump_to_footnote_def(fref, anchor, window, cx);
                        return;
                    }
                    if let Some(target) = offset.and_then(|offset| {
                        let syntax = this.editor.view_syntax()?;
                        if let Some(link) = syntax.link_at(offset) {
                            return Some(link.target.clone());
                        }
                        let def = syntax.link_def_at(offset)?;
                        if def.dest.contains(&offset) {
                            let raw = this
                                .editor
                                .doc
                                .slice(def.dest.clone())
                                .trim_matches(|c| c == '<' || c == '>')
                                .to_string();
                            if !raw
                                .get(..5)
                                .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                            {
                                return Some(raw);
                            }
                        }
                        None
                    }) {
                        if let Some(fragment) = target.strip_prefix('#') {
                            if let Some(position) = this.editor.parsed.heading_anchor(fragment) {
                                this.jump_top(position, window, cx);
                            }
                        } else {
                            cx.open_url(&target);
                        }
                        this.editor.focus.focus(window);
                        return;
                    }
                }

                this.clear_footnote_tip(cx);

                this.clear_composition(cx);
                this.editor.reveal_freeze = pre_press_freeze;
                this.editor.text_drag = TextDrag::Pressed(event.position);
                if let Some(offset) = offset.filter(|offset| *offset <= this.editor.doc.len()) {
                    let offset = this.editor.doc.floor_boundary(offset);
                    if !event.modifiers.shift {
                        this.editor.selection.anchor = offset;
                    }
                    this.editor.selection.head = offset;
                    if readonly {
                        let r = this.editor.selection.range();
                        this.typewriter.preview_focus_range = Some(r);
                    } else {
                        if !this.editor.source {
                            table::sync_table_after_selection_change(this);
                        }
                        this.normalize_live_caret();
                        this.sync_editing_guard_on_cursor_move(cx);
                    }
                } else if readonly {
                    this.typewriter.preview_focus_range = None;
                }
                this.editor.focus.focus(window);
                if readonly {
                    cx.notify();
                    return;
                }
                if let Some(prev) = prev_math {
                    let active_math = this
                        .math.edit
                        .filter(|(kind, _)| *kind == pumice_core::MathKind::Display)
                        .map(|(_, start)| start);
                    let _ = prev;
                    this.sync_source_reveals_for(super::super::source_reveal::RevealKind::Math, active_math);
                }
                if let Some(prev) = prev_diagram {
                    let cur = (!this.editor.source)
                        .then(|| {
                            this.mermaid_block_at(this.editor.selection.head)
                                .map(|b| b.range.start)
                        })
                        .flatten();
                    if cur != Some(prev) {
                        this.sync_source_reveals_for(super::super::source_reveal::RevealKind::Mermaid, cur);
                    }
                }
                let cur_html = (!this.editor.source)
                    .then(|| {
                        this.html_block_at(this.editor.selection.head)
                            .map(|b| b.range.start)
                    })
                    .flatten();
                this.html.edit = cur_html;
                this.html.caret_in_preview = None;
                if prev_html != cur_html {
                    this.sync_source_reveals_for(super::super::source_reveal::RevealKind::Html, cur_html);
                }
                if let Some(prev_pic) = prev_active_picture {
                    let (pic_item, span_end_item) = this.picture_item_span(prev_pic);
                    let clicked_item = this.editor.item_at(this.editor.selection.head);
                    if clicked_item > span_end_item {
                        this.picture.collapse_anchor =
                            Some(super::super::source_reveal::RevealAnchorIntent::KeepBelowContentStable {
                                clicked_item,
                            });
                    } else if clicked_item < pic_item {
                        this.picture.collapse_anchor =
                            Some(super::super::source_reveal::RevealAnchorIntent::AnchorPicture {
                                picture_item: pic_item,
                                span_end_item,
                            });
                    } else {
                        this.picture.collapse_anchor = None;
                    }
                }
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
            if event.pressed_button != Some(MouseButton::Left)
                && !matches!(this.editor.text_drag, TextDrag::Idle)
            {
                this.html.press = None;
                this.math.press = None;
                this.suggest.emoji_press = None;
                this.finish_text_drag(None, window, cx);
            }
            if this
                .hover_tip.footnote_tip
                .as_ref()
                .is_some_and(|tip| tip.dragging)
            {
                if event.pressed_button.is_none() {
                    if let Some(tip) = this.hover_tip.footnote_tip.as_mut() {
                        tip.dragging = false;
                    }
                    cx.notify();
                } else if let Some(tip) = this.hover_tip.footnote_tip.as_mut()
                    && let Some(layout) = tip.layout.borrow().as_ref()
                {
                    let ix = layout.index_for_position(event.position);
                    let text = tip.text.borrow();
                    let ix = ix.min(text.len());
                    let (a, b) = if tip.drag_anchor <= ix {
                        (tip.drag_anchor, ix)
                    } else {
                        (ix, tip.drag_anchor)
                    };
                    if tip.selection != Some(a..b) {
                        tip.selection = Some(a..b);
                        cx.notify();
                    }
                }
                return;
            }
            if this.editor.text_drag.should_extend(event.position) {
                this.math.press = None;
                this.suggest.emoji_press = None;
                this.html.press = None;
                let scrolled = table::nudge_table_scroll_for_drag(this, event.position);
                let anchor = this.editor.selection.anchor;
                let offset = this
                    .hit_revealed_picture_preview(event.position)
                    .or_else(|| this.hit_document_offset(event.position, anchor, true));
                if let Some(offset) = offset {
                    let head = {
                        let (doc, _) = this.editor.view();
                        doc.floor_boundary(offset)
                    };
                    this.editor.selection.head = head;
                    if this.readonly {
                        this.typewriter.preview_focus_range = Some(this.editor.selection.range());
                    } else {
                        this.editor.caret_on = true;
                        if !this.editor.source {
                            table::sync_table_after_selection_change(this);
                        }
                    }
                    cx.notify();
                } else if scrolled {
                    cx.notify();
                }
            } else if event.pressed_button.is_none()
                && !this.editor.source
                && !this.overlay_blocked
            {
                let ctrl = event.modifiers.platform || event.modifiers.control;
                let hovered_url = this.is_hovering_link_def_url(event.position);
                let hovered_eq_link = this
                    .editor
                    .layouts
                    .borrow()
                    .values()
                    .any(|layout| layout.eq_link_at(event.position).is_some());
                if this.hover_tip.ctrl_down != ctrl
                    || this.hover_tip.hovered_def_url != hovered_url
                    || this.hover_tip.hovered_eq_link != hovered_eq_link
                {
                    this.hover_tip.ctrl_down = ctrl;
                    this.hover_tip.hovered_def_url = hovered_url;
                    this.hover_tip.hovered_eq_link = hovered_eq_link;
                    cx.notify();
                }
                this.update_footnote_hover(event.position, window, cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &MouseUpEvent, window, cx| {
                this.finish_text_drag(Some(event.position), window, cx);
                if this.html.press.is_some() {
                    this.finish_html_press(Some(event.position), window, cx);
                } else if let Some(start) = this.math.press.take() {
                    this.open_math(start, window, cx);
                } else if let Some(range) = this.suggest.emoji_press.take() {
                    this.suggest.emoji_edit = Some(range.start);
                    this.editor.selection = emoji_click_selection(&range);
                    this.editor.caret_on = true;
                    this.editor.focus.focus(window);
                    cx.notify();
                }
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, event: &MouseUpEvent, window, cx| {
                this.html.press = None;
                this.math.press = None;
                this.suggest.emoji_press = None;
                this.finish_text_drag(Some(event.position), window, cx);
            }),
        )
    }

}
