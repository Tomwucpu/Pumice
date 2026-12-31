//! 编辑器滚动条交互、缩放、高度表维护、视口锚点恢复与稳定滚屏。

use std::time::Instant;

use gpui::*;
use pumice_core::BlockTree;

use super::{
    EditorEvent, EditorView, layout, math_edit,
    state::{
        self, EditorState, HEIGHT_RECOMPUTE_BUDGET, RESIZE_SETTLE_DELAY, SCROLLBAR_HOLD,
        ScrollAnim, ScrollbarDrag, ViewportAnchor, compute_scrollbar_metrics, list_offset_for_y,
    },
};
use crate::features::table;
use crate::ui::{
    WheelOutcome, anim,
    smooth_scroll::PAGE_OMEGA,
    theme::{EditorScale, metrics},
};

impl EditorView {    pub fn set_scrollbar_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.editor.scrollbar_hovered == hovered {
            return;
        }
        self.editor.scrollbar_hovered = hovered;
        if hovered {
            let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
            let max_scroll = self.editor.estimated_max_scroll(viewport_h);
            if max_scroll > 1.0 {
                self.wake_scrollbar(cx);
                return;
            }
        } else {
            self.editor.scrollbar_hold_until = Some(Instant::now() + SCROLLBAR_HOLD);
        }
        cx.notify();
    }

    pub(super) fn handle_scrollbar_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(track_bounds) = self.editor.scrollbar_track_bounds.get() else {
            return;
        };
        self.sync_visible_heights();
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        let max_scroll = self.editor.estimated_max_scroll(viewport_h);
        let scroll_y = self.editor.estimated_scroll_y().clamp(0.0, max_scroll);
        let Some(m) = compute_scrollbar_metrics(
            viewport_h,
            max_scroll,
            scroll_y,
            f32::from(track_bounds.size.height),
        ) else {
            return;
        };
        cx.stop_propagation();
        self.editor.note_manual_scroll(Instant::now());
        self.editor.cancel_scroll_animations();
        self.cancel_caret_scroll();
        let local_y = f32::from(event.position.y - track_bounds.top());
        let start_scroll_y = if local_y >= m.thumb_top && local_y <= m.thumb_top + m.thumb_height {
            m.scroll_y
        } else {
            let travel = (m.track_height - m.thumb_height).max(1.0);
            let target_thumb_top = (local_y - m.thumb_height * 0.5).clamp(0.0, travel);
            let target_scroll_y = (target_thumb_top / travel) * m.max_scroll;
            if (target_scroll_y - m.scroll_y).abs() > 1.0 {
                self.editor.scroll_anim = Some(ScrollAnim {
                    start_y: m.scroll_y,
                    target_y: target_scroll_y,
                    target_item: None,
                    target_bias_y: 0.0,
                    target_center_offset: None,
                    started: Instant::now(),
                    duration: anim::SCROLL_TRACK,
                });
            } else {
                let offset = self.editor.list_offset_for_estimated_y(target_scroll_y);
                self.editor.list.scroll_to(offset);
            }
            self.wake_scrollbar(cx);
            return;
        };
        self.editor.list.scrollbar_drag_started();
        self.suspend_focus_on_scroll(cx);
        self.editor.scrollbar_drag = Some(ScrollbarDrag {
            start_mouse_y: event.position.y,
            start_scroll_y,
            track_height: m.track_height,
            thumb_height: m.thumb_height,
            locked_max_scroll: m.max_scroll,
            locked_offsets: self.editor.heights.snapshot_offsets(),
            current_scroll_y: m.scroll_y,
        });
        self.wake_scrollbar(cx);
    }

    /// 更新编辑区字号与缩放比例，重建块间距与缓存并通过视口锚点保持阅读位置稳定。
    pub fn set_scale(&mut self, scale: EditorScale, cx: &mut Context<Self>) {
        if self.scale == scale {
            return;
        }
        let anchor = self.capture_viewport_anchor();
        self.scale = scale;
        let block_metrics = scale.block_metrics();
        if !self.editor.source {
            let text = self.editor.doc.snapshot().to_string();
            if self.editor.is_large_plain_mode() || self.editor.parsed_revision != self.editor.doc.revision() {
                let prefix = (self.editor.parsed_generation == self.editor.generation).then(|| {
                    let cut = pumice_core::prefix_boundary(&text, state::SYNC_PARSE_LIMIT);
                    (&self.editor.parsed, cut)
                });
                self.editor.block_tree = BlockTree::build_fast_plain(
                    &text,
                    prefix,
                    &block_metrics,
                    &self.editor.open_details,
                );
            } else {
                self.editor.block_tree = BlockTree::build_with_active_blank(
                    &text,
                    &self.editor.parsed,
                    &block_metrics,
                    &self.editor.open_details,
                    self.editor.soft_break_line,
                );
            }
        }
        self.editor.clear_shape_cache();
        self.picture.boxes.borrow_mut().clear();
        self.html.layouts.borrow_mut().clear();
        self.table.clear_layout_caches();
        self.cell_layouts.borrow_mut().clear();
        self.cell_shapes.borrow_mut().clear();
        let width = self.fallback_content_width();
        self.editor.measured_text_scale_bits = Some(scale.text_scale.to_bits());
        self.editor.measured_zoom_bits = Some(scale.zoom_scale.to_bits());
        self.rebuild_height_table(width);
        self.editor.list = EditorState::build_list_mode(
            self.editor.list_len(),
            self.editor.is_tier1_full_measure(),
            cx,
        );
        self.restore_viewport_anchor(anchor);
        cx.notify();
    }

    pub fn set_zoom_by_mouse(&mut self, enabled: bool) {
        self.zoom_by_mouse = enabled;
    }

    pub fn set_bottom_inset(&mut self, inset: f32, cx: &mut Context<Self>) {
        if (self.bottom_inset - inset).abs() > 0.5 {
            self.bottom_inset = inset;
            cx.notify();
        }
    }

    pub(super) fn handle_wheel_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay_blocked {
            return false;
        }
        if self.zoom_by_mouse && event.modifiers.control {
            let dy = match event.delta {
                ScrollDelta::Lines(pt) => pt.y,
                ScrollDelta::Pixels(pt) => f32::from(pt.y),
            };
            if dy.abs() > 1e-4 {
                cx.emit(EditorEvent::ZoomWheelStep(if dy > 0.0 { 1 } else { -1 }));
            }
            return true;
        }
        let now = Instant::now();
        if self.editor.is_native_scroll_locked(now) {
            return true;
        }
        match self.editor.wheel_scroll.ingest_wheel(event.delta, now) {
            WheelOutcome::Ignore => false,
            WheelOutcome::Direct(px_delta) => {
                self.editor.note_manual_scroll(now);
                self.cancel_caret_scroll();
                if px_delta.abs() >= 4.0 {
                    self.suspend_focus_on_scroll(cx);
                }
                self.clear_footnote_tip(cx);
                self.editor.scroll_anim = None;
                self.editor.last_scroll_probe = None;
                self.scroll_by_stable(px_delta);
                self.wake_scrollbar(cx);
                true
            }
            WheelOutcome::Smooth => {
                self.editor.note_manual_scroll(now);
                self.cancel_caret_scroll();
                let dy = match event.delta {
                    ScrollDelta::Lines(pt) => f32::from(pt.y) * self.scale.body_line(),
                    ScrollDelta::Pixels(pt) => f32::from(pt.y),
                };
                if dy.abs() >= 4.0 {
                    self.suspend_focus_on_scroll(cx);
                }
                self.editor.scroll_anim = None;
                self.editor.last_scroll_probe = None;
                self.wake_scrollbar(cx);
                true
            }
        }
    }

    /// 触发编辑器整页平滑翻页（保持现有焦点与光标不变，支持文档未聚焦时阅读翻页）。
    pub fn page_scroll(&mut self, direction: f32, cx: &mut Context<Self>) {
        if self.overlay_blocked || direction.abs() <= 1e-4 {
            return;
        }
        self.editor.note_manual_scroll(Instant::now());
        self.cancel_caret_scroll();
        self.suspend_focus_on_scroll(cx);
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        let dist = direction.signum() * (viewport_h * 0.85).max(120.0);
        self.editor.scroll_anim = None;
        self.editor.last_scroll_probe = None;
        self.editor
            .wheel_scroll
            .push_smooth(dist, PAGE_OMEGA, Instant::now());
        self.wake_scrollbar(cx);
    }

    pub fn on_list_scrolled(&mut self, cx: &mut Context<Self>) {
        self.editor.note_manual_scroll(Instant::now());
        self.editor.cancel_scroll_animations();
        self.cancel_caret_scroll();
        self.wake_scrollbar(cx);
    }

    /// 手动滚动只调整视口，取消之前尚未执行的光标滚动。
    pub(super) fn cancel_caret_scroll(&mut self) {
        self.editor.caret_reveal = None;
        self.editor.pending_anchor = None;
        self.picture.deferred_caret_reveal = None;
        self.typewriter.pending_center = false;
        self.typewriter.last_caret = Some(self.editor.view().1.head);
        self.typewriter.reveal_budget = 0;
    }

    pub fn wake_scrollbar(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.editor.scrollbar_hold_until = Some(now + SCROLLBAR_HOLD);
        let needs_in = (self.editor.scrollbar_opacity.target() - 1.0).abs() > 1e-4;
        if needs_in {
            self.editor.scrollbar_opacity =
                anim::Tween::settled(self.editor.scrollbar_opacity.value(), anim::SCROLLBAR_IN);
            self.editor.scrollbar_opacity.set_target(1.0, now, false);
        }
        self.editor.scrollbar_fade_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(SCROLLBAR_HOLD + std::time::Duration::from_millis(40))
                .await;
            _ = weak.update(cx, |this, cx| {
                this.editor.scrollbar_fade_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.editor.scrollbar_drag.is_some() {
            if event.pressed_button != Some(MouseButton::Left) {
                self.end_scrollbar_drag(cx);
                return;
            }
            self.editor.note_manual_scroll(Instant::now());
            self.editor.cancel_scroll_animations();
            self.cancel_caret_scroll();
            let offset = {
                let drag = self.editor.scrollbar_drag.as_mut().unwrap();
                let travel = (drag.track_height - drag.thumb_height).max(1.0);
                let delta_y = f32::from(event.position.y - drag.start_mouse_y);
                let next_y = (drag.start_scroll_y + delta_y * (drag.locked_max_scroll / travel))
                    .clamp(0.0, drag.locked_max_scroll);
                drag.current_scroll_y = next_y;
                list_offset_for_y(&drag.locked_offsets, next_y)
            };
            self.editor.list.scroll_to(offset);
            self.editor.scrollbar_hold_until = Some(Instant::now() + SCROLLBAR_HOLD);
            cx.notify();
            return;
        }
        table::handle_grid_mouse_move(self, event, cx);
    }

    pub fn fallback_content_width(&self) -> f32 {
        if let Some(width) = self.pane_content_width() {
            return width;
        }
        self.editor
            .measured_width_bits
            .map(f32::from_bits)
            .unwrap_or_else(|| {
                let vp_w = f32::from(self.editor.list.viewport_bounds().size.width);
                if vp_w > 1.0 {
                    self.resolve_content_width_for_pane(vp_w)
                } else {
                    self.resolve_content_width_for_pane(1280.0)
                }
            })
    }

    /// 估算块级图片展开后的源码区域自然高度（用于首帧测量前的补间高度兜底与高度表同步）。
    pub(super) fn estimate_picture_source_height(
        &self,
        pic: &pumice_core::Picture,
        max_w: f32,
    ) -> f32 {
        let body_size = self.scale.body_size();
        let body_line = self.scale.body_line();
        let (doc, _) = self.editor.view();
        let line = doc.line_at(pic.range.start.min(doc.len()));
        let ls = doc.line_start(line);
        let le = doc.line_end(line);
        let chars_per_line = (max_w / (body_size * 0.56).max(1.0)).max(12.0);
        let lines = ((le.saturating_sub(ls) as f32) / chars_per_line)
            .ceil()
            .max(1.0);
        lines * body_line
    }

    /// 估算单个列表条目（Live 顶层块或 Source 显示行）的像素高度。
    pub(super) fn estimate_item_height(&self, ix: usize, content_width: f32) -> f32 {
        let (doc, _) = self.editor.view();
        let (tw_top, tw_bottom) = self.typewriter_padding(self.typewriter.cached_viewport_h.get());
        if self.editor.source {
            let rows = self.editor.view_rows();
            let total = rows.count(doc);
            if ix >= total {
                return 0.0;
            }
            let (_, span) = rows.range(doc, ix);
            let mut h = layout::estimate_source_row_height(
                ix,
                total,
                doc,
                &span,
                content_width,
                self.scale,
            );
            if ix == 0 {
                h += tw_top - metrics::DOC_PAD_TOP;
            }
            if ix + 1 == total {
                h += tw_bottom - layout::SOURCE_BOTTOM_PAD;
            }
            return h.max(1.0);
        }
        let tree = self.editor.tree();
        let Some(block) = tree.items.get(ix) else {
            return 0.0;
        };
        let total = tree.items.len();
        let syntax = self.editor.view_syntax();
        let dark = self.editor.measured_dark.unwrap_or(false);
        let mut h = layout::estimate_live_block_height(
            block,
            ix,
            total,
            doc,
            syntax,
            content_width,
            self.scale,
            &self.editor.open_details,
            &|pic, max_w| {
                let size = self.resolved_picture_size(&pic.target);
                let mut h = layout::picture_box_sized(
                    size,
                    pic.sizing,
                    max_w,
                    layout::PICTURE_MAX_H,
                    !pic.block,
                    self.scale.zoom_scale,
                )
                .1;
                if pic.block
                    && let Some(snap) = self
                        .source_reveals
                        .borrow()
                        .snapshot(super::source_reveal::RevealKind::Picture, pic.range.start)
                {
                    let src_h = snap
                        .measured_height
                        .unwrap_or_else(|| self.estimate_picture_source_height(pic, max_w));
                    h += src_h * snap.progress + 4.0 * snap.progress;
                }
                h
            },
            &|code, max_w| {
                if code.is_math_fence_with(self.markdown_options.code_block_math) {
                    let span = math_edit::math_span_from_fence(code);
                    self.estimate_math_block_height(&span, max_w, dark)
                } else if self.is_mermaid_code_block_enabled(code) {
                    self.estimate_mermaid_card_height(code, max_w, dark)
                } else {
                    None
                }
            },
            &|formula, max_w| self.estimate_math_block_height(formula, max_w, dark),
            &|html, max_w| Some(self.estimate_html_block_height(html, max_w)),
        );
        if ix == 0 {
            h += tw_top - metrics::DOC_PAD_TOP;
        }
        if ix + 1 == total {
            h += tw_bottom - layout::LIVE_BOTTOM_PAD;
        }
        h.max(1.0)
    }

    /// 结合给定正文列宽重建整篇高度表。
    pub(super) fn rebuild_height_table(&mut self, content_width: f32) {
        self.editor.clear_resize_state();
        let len = self.editor.list_len();
        let mut estimates = Vec::with_capacity(len);
        for ix in 0..len {
            estimates.push(self.estimate_item_height(ix, content_width));
        }
        self.editor.heights = state::HeightTable::from_estimates(estimates);
    }

    /// 窗口缩放过程中仅同步更新当前滚动点附近 `center ± radius` 局部窗口的高度估算（< 0.2ms）。
    pub(super) fn update_local_height_estimates(
        &mut self,
        center: usize,
        radius: usize,
        content_width: f32,
    ) {
        let len = self.editor.list_len();
        if len == 0 {
            return;
        }
        let center = center.min(len - 1);
        let lo = center.saturating_sub(radius);
        let hi = (center + radius).min(len - 1);
        let mut estimates = Vec::with_capacity(hi - lo + 1);
        for ix in lo..=hi {
            estimates.push(self.estimate_item_height(ix, content_width));
        }
        self.editor.heights.set_estimates_range(lo, &estimates, false);
    }

    /// 安排缩放稳定防抖定时唤醒（120ms 后若无新宽度变更，触发离屏高度表分片校准）。
    pub(super) fn schedule_resize_settle(&mut self, cx: &mut Context<Self>) {
        self.editor.resize_settle_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(RESIZE_SETTLE_DELAY + std::time::Duration::from_millis(12))
                .await;
            _ = weak.update(cx, |this, cx| {
                this.editor.resize_settle_task = None;
                cx.notify();
            });
        }));
    }

    /// 在 2.5ms 帧预算内分片推进离屏高度表重估，返回 `true` 表示尚有剩余片段需下一帧继续。
    pub(super) fn step_height_recompute(&mut self) -> bool {
        let Some(mut job) = self.editor.height_recompute else {
            return false;
        };
        let len = self.editor.list_len();
        let stale = job.generation != self.editor.generation
            || job.revision != self.editor.doc.revision()
            || job.source != self.editor.source
            || job.text_scale_bits != self.scale.text_scale.to_bits()
            || job.zoom_bits != self.scale.zoom_scale.to_bits()
            || len == 0;
        if stale {
            self.editor.height_recompute = None;
            self.editor.resize_anchor = None;
            return false;
        }
        const CHUNK: usize = 32;
        let started = Instant::now();
        let mut buf = Vec::with_capacity(CHUNK);
        while job.next_ix < len {
            let chunk_start = job.next_ix;
            let chunk_end = (chunk_start + CHUNK).min(len);
            buf.clear();
            for ix in chunk_start..chunk_end {
                buf.push(self.estimate_item_height(ix, job.width));
            }
            self.editor
                .heights
                .set_estimates_range(chunk_start, &buf, true);
            job.next_ix = chunk_end;
            if job.next_ix < len && started.elapsed() >= HEIGHT_RECOMPUTE_BUDGET {
                self.editor.height_recompute = Some(job);
                return true;
            }
        }
        self.editor.height_recompute = None;
        self.editor.resize_anchor = None;
        false
    }

    /// 将当前视口已由 GPUI 测量的条目实际像素高度回写到 `HeightTable`。
    pub(super) fn sync_visible_heights(&mut self) {
        let len = self.editor.list_len();
        if len == 0 {
            return;
        }
        let start = self.editor.list.logical_scroll_top().item_ix.min(len);
        let mut updates = Vec::new();
        for ix in start..len {
            let Some(bounds) = self.editor.list.bounds_for_item(ix) else {
                if !updates.is_empty() {
                    break;
                }
                continue;
            };
            updates.push((ix, f32::from(bounds.size.height)));
        }
        if !updates.is_empty() {
            self.editor.heights.set_measured_batch(&updates);
        }
    }

    /// 捕获当前视口顶部可见源文位置，用于重排/重测后无跳动锚定恢复。
    pub(super) fn capture_viewport_anchor(&self) -> ViewportAnchor {
        let fallback_scroll = self.editor.list.logical_scroll_top();
        let top_offset = self.editor.top_offset();
        let vp_top = f32::from(self.editor.list.viewport_bounds().top());
        let screen_dy = self
            .editor
            .layouts
            .borrow()
            .range(..=top_offset)
            .next_back()
            .and_then(|(_, g)| g.position(top_offset))
            .map(|pos| f32::from(pos.y) - vp_top);
        ViewportAnchor {
            top_offset,
            screen_dy,
            fallback_scroll,
        }
    }

    /// 根据预先捕获的视口锚点恢复滚动位置，并在下一帧通过精确行坐标微调亚行偏差。
    pub(super) fn restore_viewport_anchor(&mut self, anchor: ViewportAnchor) {
        let len = self.editor.list_len();
        if len == 0 {
            self.editor.pending_anchor = None;
            return;
        }
        let item_ix = self.editor.item_at(anchor.top_offset).min(len - 1);
        let max_in_item = self.editor.heights.height(item_ix).unwrap_or(0.0);
        let offset_in_item = if item_ix == anchor.fallback_scroll.item_ix {
            f32::from(anchor.fallback_scroll.offset_in_item).clamp(0.0, max_in_item)
        } else {
            0.0
        };
        self.editor.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(offset_in_item),
        });
        if anchor.screen_dy.is_some() {
            self.editor.pending_anchor = Some(anchor);
        }
    }

    /// 跨未测量块安全滚动：已测量相邻区直走 `ListState::scroll_by`，跨未测量区经 `HeightTable` 定位，防止向回跳回顶部。
    /// 返回是否实际改变了纵向滚动位置（到顶/到底被钳制无位移时返回 `false`，避免误加滚轮锁）。
    pub(super) fn scroll_by_stable(&mut self, delta: f32) -> bool {
        if delta.abs() <= 1e-4 || self.editor.list_len() == 0 {
            return false;
        }
        self.sync_visible_heights();
        let cur = self.editor.list.logical_scroll_top();
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        let max_scroll = self.editor.estimated_max_scroll(viewport_h);
        let cur_y = self.editor.heights.scroll_y_for(cur).clamp(0.0, max_scroll);
        let next_y = (cur_y + delta).clamp(0.0, max_scroll);
        if (next_y - cur_y).abs() <= 0.05 {
            return false;
        }
        let target = self.editor.heights.list_offset_for_y(next_y);
        let within_current_or_down_bounds = (delta >= 0.0
            && self.editor.list.bounds_for_item(target.item_ix).is_some())
            || (delta < 0.0
                && target.item_ix == cur.item_ix
                && f32::from(cur.offset_in_item) + delta >= 0.0);
        if within_current_or_down_bounds {
            self.editor.list.scroll_by(px(delta));
        } else {
            self.editor.list.scroll_to(target);
        }
        true
    }

    pub(super) fn end_scrollbar_drag(&mut self, cx: &mut Context<Self>) {
        if self.editor.scrollbar_drag.is_some() {
            let anchor = self.capture_viewport_anchor();
            self.editor.scrollbar_drag = None;
            self.editor.list.scrollbar_drag_ended();
            self.sync_visible_heights();
            self.restore_viewport_anchor(anchor);
            self.wake_scrollbar(cx);
        }
    }

    pub fn handle_mouse_up(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_scrollbar_drag(cx);
        table::handle_grid_mouse_up(self, window, cx);
        self.finish_text_drag(Some(position), window, cx);
    }
}
