//! 编辑器跳转与平滑定位：大纲、TOC、脚注引用悬停与定义跳转。

use std::{ops::Range, time::Instant};

use gpui::*;
use pumice_core::Selection;

use super::super::{EditorView, state::ScrollAnim};
use crate::features::table;
use crate::ui::anim;

impl EditorView {
    pub fn jump(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_footnote_tip(cx);
        self.jump_with(offset, false, true, window, cx);
    }

    pub(in super::super) fn clear_footnote_tip(&mut self, cx: &mut Context<Self>) {
        self.hover_tip.footnote_tip_timer.take();
        if self.hover_tip.footnote_tip.take().is_some() {
            cx.notify();
        }
    }

    pub(in super::super) fn schedule_footnote_tip_hide(&mut self, cx: &mut Context<Self>) {
        self.hover_tip.footnote_tip_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.hover_tip.footnote_tip.as_ref().is_some_and(|tip| {
                    !tip.hovered_ref
                        && !tip.hovered_card
                        && !tip.dragging
                        && tip.selection.as_ref().is_none_or(|r| r.is_empty())
                }) {
                    this.hover_tip.footnote_tip = None;
                    cx.notify();
                }
            });
        }));
    }

    pub(in super::super) fn footnote_ref_bounds(&self, ref_range: &Range<usize>) -> Option<Bounds<Pixels>> {
        let layouts = self.editor.layouts.borrow();
        let (_, row) = layouts.range(..=ref_range.start).next_back()?;
        row.source_span_bounds(ref_range)
    }

    pub(in super::super) fn jump_to_footnote_def(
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
            self.hover_tip.footnote_tip_timer.take();
            let raw_label = self.editor.doc.slice(fref.label.clone());
            self.hover_tip.footnote_tip = Some(super::super::FootnoteTipState {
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

    pub(in super::super) fn insert_missing_footnote_def(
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
        self.hover_tip.hovered_toc = None;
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
            self.typewriter.focus_scroll_suspended = false;
            let offset = self.editor.doc.floor_boundary(offset);
            self.typewriter.preview_focus_range = Some(offset..offset);
            cx.notify();
            return;
        }
        let offset = self.editor.doc.floor_boundary(offset);
        self.editor.cancel_scroll_animations();
        table::grid_leave(self, window, cx);
        self.clear_composition(cx);
        self.picture.selected = None;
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

    pub(in super::super) fn measured_in_item_center_y(
        &self,
        target_item: usize,
        offset: usize,
    ) -> Option<f32> {
        let item_bounds = self.editor.list.bounds_for_item(target_item)?;
        let layouts = self.editor.layouts.borrow();
        let (_, g) = layouts.range(..=offset).next_back()?;
        let proj = g.projection();
        if !(proj.source_start..=proj.source_end).contains(&offset) {
            return None;
        }
        let pos = g.position(offset)?;
        Some(f32::from(pos.y - item_bounds.top() + g.line_height * 0.5))
    }

    fn estimated_in_item_center_y(&self, target_item: usize, offset: usize) -> f32 {
        if let Some(measured) = self.measured_in_item_center_y(target_item, offset) {
            return measured;
        }
        if self.editor.source {
            return self
                .editor
                .heights
                .height(target_item)
                .unwrap_or(self.scale.code_line_height())
                * 0.5;
        }
        let item_h = self
            .editor
            .heights
            .height(target_item)
            .unwrap_or(self.scale.body_line());
        let Some(block) = self.editor.tree().items.get(target_item) else {
            return item_h * 0.5;
        };
        let gap = block.gap_before.min(item_h);
        let body_h = (item_h - gap).max(0.0);
        let span_lines = block.last_line.saturating_sub(block.first_line) + 1;
        if span_lines <= 1 {
            gap + body_h * 0.5
        } else {
            let line = self.editor.doc.line_at(offset);
            let rel = line.saturating_sub(block.first_line).min(span_lines - 1);
            gap + ((rel as f32 + 0.5) / span_lines as f32) * body_h
        }
    }

    /// 查找命中平滑滚动并垂直居中到视口中央（保持现有焦点与正文光标不动）。
    pub fn scroll_find_hit_to_center(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = self.editor.doc.floor_boundary(offset.min(self.editor.doc.len()));
        self.sync_visible_heights();
        let target_item = self.editor.item_at(offset);
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        if viewport_h <= 1.0 {
            self.editor.reveal(offset);
            cx.notify();
            return;
        }
        let max_scroll = self.editor.estimated_max_scroll(viewport_h);
        let start_y = self.editor.estimated_scroll_y().clamp(0.0, max_scroll);
        let in_item_center = self.estimated_in_item_center_y(target_item, offset);
        let target_bias_y = in_item_center - viewport_h * 0.5;
        let target_y = (max_scroll > 1.0)
            .then(|| self.editor.estimated_item_top(target_item))
            .flatten()
            .map(|y| (y + target_bias_y).clamp(0.0, max_scroll));
        if let Some(target_y) = target_y.filter(|&y| (y - start_y).abs() > 1.0) {
            self.editor.wheel_scroll.cancel();
            self.editor.last_scroll_probe = None;
            self.editor.pending_reveal = None;
            self.editor.pending_anchor = None;
            self.editor.scroll_anim = Some(ScrollAnim {
                start_y,
                target_y,
                target_item: Some(target_item),
                target_bias_y,
                target_center_offset: Some(offset),
                started: Instant::now(),
                duration: anim::SCROLL_JUMP,
            });
            self.wake_scrollbar(cx);
        } else {
            self.editor.cancel_scroll_animations();
            cx.notify();
        }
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
        self.typewriter.focus_scroll_suspended = false;
        if self.readonly {
            self.typewriter.preview_focus_range = Some(offset..offset);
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
                    target_center_offset: None,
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
                    target_center_offset: None,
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
}
