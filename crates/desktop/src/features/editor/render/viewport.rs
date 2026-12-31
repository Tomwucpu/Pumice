//! 编辑器视口编排：虚拟列表装配、分帧测量、滚动条、动画步进与打字机居中。

use std::{ops::Range, time::Instant};

use gpui::{prelude::*, *};

use super::super::{
    EditorEvent, EditorView,
    state::{
        HeightRecomputeState, MEASURE_FRAME_BUDGET, RESIZE_SETTLE_DELAY, SCROLL_ADJUST_MARGIN,
        SCROLLBAR_HOLD, ScrollAnim, compute_scrollbar_metrics,
    },
};
use crate::ui::{
    anim, capture_scroll_wheel,
    theme::{ActiveTheme, Theme, fade},
};
use crate::features::table::{self, TableHost};

impl EditorView {
    /// 只使用当帧覆盖活动端的文字或格内光标几何。
    fn measured_caret(
        &self,
        head: usize,
        cell: Option<(usize, table::Cell)>,
        scale_factor: f32,
    ) -> Option<Bounds<Pixels>> {
        if let Some((start, cell)) = cell {
            let measured = self.cell_layouts.borrow().get(&(start, cell))
                .is_some_and(|layout| layout.render_epoch == self.render_epoch);
            return measured.then(|| self.cell_caret_bounds(start, cell, head)).flatten();
        }
        let layouts = self.editor.layouts.borrow();
        let (_, geometry) = layouts.range(..=head).next_back()?;
        let projection = geometry.projection();
        if !(projection.source_start..=projection.source_end).contains(&head) {
            return None;
        }
        let caret = geometry.caret_geometry(head)?;
        Some(crate::ui::caret::caret_bounds(
            caret.x,
            caret.row_top,
            caret.font_size,
            geometry.line_height,
            scale_factor,
        ))
    }

    fn reveal_table_caret_x(&self, start: usize, caret: Bounds<Pixels>) -> bool {
        let Some(viewport) = self.table.metrics.borrow().get(&start)
            .filter(|entry| entry.render_epoch == self.render_epoch)
            .and_then(|entry| entry.viewport_bounds)
        else {
            return false;
        };
        let Some(max_scroll_w) = self.table.table_max_scroll_x(start) else {
            return false;
        };
        let delta = reveal_delta(caret.left(), caret.right(), viewport.left(), viewport.right());
        let cur_x = self.table.current_table_scroll_x(start);
        let x = (cur_x - delta).clamp(-max_scroll_w, px(0.));
        self.table.set_table_scroll_x(start, x)
    }

    /// 先让未绘制的目标项参与布局，实测后再相对原视口校正。
    fn prime_caret_item(&mut self, head: usize, item: usize, viewport: Bounds<Pixels>) -> bool {
        // 高条目即使与视口相交，光标所在行也可能已被裁掉，仍需按行估算落点。
        self.sync_visible_heights();
        let Some(top) = self.editor.heights.item_top(item) else {
            return false;
        };
        let height = self.editor.heights.height(item).unwrap_or(self.scale.body_line());
        let (doc, _) = self.editor.view();
        let fraction = if self.editor.source {
            let (_, span) = self.editor.view_rows().range(doc, item);
            head.saturating_sub(span.start) as f32 / span.len().max(1) as f32
        } else if let Some(block) = self.editor.tree().items.get(item) {
            let lines = block.last_line.saturating_sub(block.first_line);
            if lines == 0 {
                let start = doc.line_start(block.first_line);
                let len = doc.line_end(block.first_line).saturating_sub(start).max(1);
                head.saturating_sub(start) as f32 / len as f32
            } else {
                doc.line_at(head).saturating_sub(block.first_line) as f32 / lines as f32
            }
        } else {
            0.0
        };
        let line = self.scale.body_line().min(height);
        let caret_y = top + fraction.clamp(0.0, 1.0) * (height - line);
        let current_y = self.editor.estimated_scroll_y();
        let visible_h = (f32::from(viewport.size.height) - self.bottom_inset.max(0.0)).max(0.0);
        let max_scroll = self.editor.estimated_max_scroll(f32::from(viewport.size.height));
        let target_y =
            estimated_caret_viewport_top(current_y, visible_h, caret_y, line).clamp(0.0, max_scroll);
        let offset = self.editor.list_offset_for_estimated_y(target_y);
        self.editor.list.scroll_to(offset);
        (target_y - current_y).abs() > 0.05
    }

    /// 使用同一帧的坐标处理一次纵向滚动：合并顶部锚点补偿与 140px 光标安全区瞬跳，
    /// 并遵循 60ms 手动滚动保护与跳后 100ms 滚轮屏蔽（对标 Typora 1.14.18）。
    fn reconcile_viewport_scroll(&mut self, focused: bool, scale_factor: f32) -> bool {
        if (!focused || self.readonly) && self.editor.caret_reveal.is_some() {
            self.cancel_caret_scroll();
        }
        if self.editor.scrollbar_drag.is_some() || self.editor.scroll_anim.is_some() {
            return false;
        }
        let viewport = self.editor.list.viewport_bounds();
        if viewport.size.height <= px(0.) {
            return false;
        }

        let now = Instant::now();
        let request = self.editor.caret_reveal_for_current();
        self.editor.caret_reveal = request;
        let head = self.editor.view().1.head;
        let caret_moved = self.typewriter.last_caret != Some(head);
        let center = self.effective_typewriter_mode()
            && if request.is_some() {
                self.editor_settings.always_keep_caret_in_middle
            } else {
                self.typewriter.pending_center
                    || (self.editor_settings.always_keep_caret_in_middle && caret_moved)
            };

        let anchor = self.editor.pending_anchor.take();
        let anchor_delta = anchor
            .and_then(|anchor| {
                let target_dy = anchor.screen_dy?;
                self.editor
                    .layouts
                    .borrow()
                    .range(..=anchor.top_offset)
                    .next_back()
                    .and_then(|(_, geometry)| geometry.position(anchor.top_offset))
                    .map(|position| f32::from(position.y - viewport.top()) - target_dy)
            })
            .filter(|delta| delta.abs() > 0.5)
            .unwrap_or(0.0);

        if request.is_none() && !center {
            if anchor_delta.abs() > 0.5 {
                return self.scroll_by_stable(anchor_delta);
            }
            return false;
        }

        if !center && self.editor.is_manual_scrolling(now) && !self.editor.is_native_scroll_locked(now)
        {
            // 对标 Typora `isScrolling()`：刚手动滚动的 60ms 内跳过自动滚屏且不补跳。
            self.editor.caret_reveal = None;
            return anchor_delta.abs() > 0.5 && self.scroll_by_stable(anchor_delta);
        }

        let target_head = request.map_or(head, |r| r.head);
        if request.is_some() {
            use super::super::source_reveal::RevealKind;
            let reveals = self.source_reveals.borrow();
            let opening_target = (reveals.is_running_kind(RevealKind::Math)
                && self.active_display_math_start(focused).is_some())
                || (reveals.is_running_kind(RevealKind::Mermaid)
                    && self.active_mermaid_start(focused).is_some())
                || (reveals.is_running_kind(RevealKind::Html)
                    && self.active_html_start(focused).is_some())
                || (reveals.is_running_kind(RevealKind::Picture)
                    && self.active_picture_start(focused).is_some());
            if self.picture.deferred_caret_reveal == Some(target_head) || opening_target {
                self.editor.pending_anchor = anchor;
                return false;
            }
        }
        let cell = request.and_then(|req| req.cell).or_else(|| {
            (!self.editor.source)
                .then(|| self.table.selected.map(|grid| (grid.start, grid.head)))
                .flatten()
        });
        if let Some(caret) = self.measured_caret(target_head, cell, scale_factor) {
            self.editor.caret_reveal = None;
            self.typewriter.pending_center = false;
            self.typewriter.last_caret = Some(head);
            self.typewriter.reveal_budget = 0;
            let horizontal = request.is_some()
                && cell.is_some_and(|(start, _)| self.reveal_table_caret_x(start, caret));
            let (total_delta, caret_pushed) = if let Some(previous) = request.filter(|_| !center) {
                let orig_shift = px(self.editor.estimated_scroll_y()
                    - self.editor.heights.scroll_y_for(previous.original_top));
                let applied_anchor = if orig_shift.abs() > px(0.5) {
                    0.0
                } else {
                    anchor_delta
                };
                let delta = caret_reveal_delta(
                    caret,
                    viewport,
                    self.bottom_inset,
                    orig_shift - px(applied_anchor),
                );
                let pushed = (delta - px(applied_anchor)).abs() > px(0.5);
                (delta, pushed)
            } else {
                let delta = caret.center().y - viewport.center().y;
                (delta, false)
            };
            if total_delta.abs() > px(0.5) {
                let moved = self.scroll_by_stable(f32::from(total_delta));
                if moved && caret_pushed {
                    self.editor.lock_native_scroll(now);
                }
                return moved || horizontal;
            }
            return horizontal;
        }

        let item = self
            .editor
            .item_for_caret(cell.map_or(target_head, |(start, _)| start));
        if let Some(mut req) = request {
            if req.attempts >= 2 {
                self.editor.caret_reveal = None;
                self.typewriter.pending_center = false;
                self.typewriter.last_caret = Some(head);
                return anchor_delta.abs() > 0.5 && self.scroll_by_stable(anchor_delta);
            }
            req.attempts += 1;
            self.editor.caret_reveal = Some(req);
        } else {
            if caret_moved && self.typewriter.reveal_budget == 0 {
                self.typewriter.reveal_budget = 2;
            }
            self.typewriter.last_caret = Some(head);
            if self.typewriter.reveal_budget == 0 {
                self.typewriter.pending_center = false;
                return false;
            }
            self.typewriter.pending_center = true;
            self.typewriter.reveal_budget -= 1;
        }
        let moved = self.prime_caret_item(target_head, item, viewport);
        if moved && !center {
            self.editor.lock_native_scroll(now);
        }
        true
    }

    pub(in super::super) fn render_editor_viewport(
        &mut self,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = *cx.theme();
        let weak = cx.weak_entity();
        let input = cx.entity();
        let focus = self.editor.focus.clone();
        self.editor.layouts.borrow_mut().clear();
        self.editor.active_picture_wraps.borrow_mut().clear();
        self.picture.preview_bounds.borrow_mut().clear();
        // 保留上一帧测量供当前渲染参考，淘汰已滚出视口的旧坐标。
        self.table
            .metrics
            .borrow_mut()
            .retain(|_, metrics| metrics.render_epoch == self.render_epoch);
        self.cell_layouts
            .borrow_mut()
            .retain(|_, layout| layout.render_epoch == self.render_epoch);
        self.html.prune_layouts(self.render_epoch);
        self.render_epoch = self.render_epoch.wrapping_add(1).max(1);
        self.table.render_epoch = self.render_epoch;

        let now = Instant::now();
        let width_px = f32::from(width);
        let width_bits = width_px.to_bits();
        let text_scale_bits = self.scale.text_scale.to_bits();
        let zoom_bits = self.scale.zoom_scale.to_bits();
        let had_prev = self.editor.measured_width_bits.is_some();
        let width_changed = self
            .editor
            .measured_width_bits
            .map_or(true, |prev| (f32::from_bits(prev) - width_px).abs() >= 1.0);
        let mode_or_scale_changed = self.editor.measured_source != Some(self.editor.source)
            || self.editor.measured_text_scale_bits != Some(text_scale_bits)
            || self.editor.measured_zoom_bits != Some(zoom_bits);
        // 切换明暗主题不改变字体度量与块高度，不再触发全量 HeightTable 重建。
        self.editor.measured_dark = Some(theme.dark);
        if !had_prev || mode_or_scale_changed {
            let anchor = had_prev.then(|| self.capture_viewport_anchor());
            self.editor.measured_width_bits = Some(width_bits);
            self.editor.measured_source = Some(self.editor.source);
            self.editor.measured_text_scale_bits = Some(text_scale_bits);
            self.editor.measured_zoom_bits = Some(zoom_bits);
            self.rebuild_height_table(width_px);
            if let Some(anchor) = anchor {
                self.restore_viewport_anchor(anchor);
            }
        } else if width_changed {
            // 窗口拖拽缩放/最大化/向下还原快路径：可见区即刻按新宽度重排，仅同步重估视口附近 ±48 项；
            // 全篇离屏高度表延后至缩放稳定 120ms 后按 2.5ms 帧预算分片校准，避免大文本主线程卡顿。
            let anchor = self
                .editor
                .resize_anchor
                .unwrap_or_else(|| self.capture_viewport_anchor());
            self.editor.resize_anchor = Some(anchor);
            self.editor.measured_width_bits = Some(width_bits);
            self.editor.heights.mark_all_unmeasured();
            let center = self.editor.list.logical_scroll_top().item_ix;
            self.update_local_height_estimates(center, 48, width_px);
            self.editor.resize_settle_until = Some(now + RESIZE_SETTLE_DELAY);
            self.editor.height_recompute = Some(HeightRecomputeState {
                width: width_px,
                next_ix: 0,
                generation: self.editor.generation,
                revision: self.editor.doc.revision(),
                source: self.editor.source,
                text_scale_bits,
                zoom_bits,
            });
            self.schedule_resize_settle(cx);
            self.restore_viewport_anchor(anchor);
        }

        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        if viewport_h > 0.0 {
            let prev_vp_h = self.typewriter.cached_viewport_h.get();
            self.typewriter.cached_viewport_h.set(viewport_h);
            if self.effective_typewriter_mode() && (viewport_h - prev_vp_h).abs() > 2.0 {
                // 打字机模式仅首尾两项依赖视口高度留白，O(1) 局部更新即可，避免高度拖动时全篇重建。
                let len = self.editor.list_len();
                if len > 0 {
                    let first_h = self.estimate_item_height(0, width_px);
                    self.editor.heights.set_estimates_range(0, &[first_h], false);
                    if len > 1 {
                        let last_h = self.estimate_item_height(len - 1, width_px);
                        self.editor
                            .heights
                            .set_estimates_range(len - 1, &[last_h], false);
                    }
                }
            }
        }
        if let Some(until) = self.editor.resize_settle_until
            && now >= until
        {
            self.editor.resize_settle_until = None;
            self.editor.resize_settle_task = None;
        }
        if self.editor.resize_settle_until.is_none()
            && self.editor.height_recompute.is_some()
            && self.step_height_recompute()
        {
            window.request_animation_frame();
        }
        if !self.editor.source {
            let focused = self.is_edit_focused(window);
            self.sync_emoji_suggest(focused);
            self.sync_fence_suggest(focused);
            let editing_focus = !self.readonly && (focused || self.picture.lightbox.is_some());
            let active_math = self.active_display_math_start(editing_focus);
            let active_mermaid = self.active_mermaid_start(editing_focus);
            let active_html = self.active_html_start(editing_focus);
            let active_picture = self.active_picture_start(editing_focus);
            let (reveal_running, reveal_deltas) = {
                use super::super::source_reveal::{RevealDelta, RevealKind};
                let mut reveals = self.source_reveals.borrow_mut();
                let mut deltas: Vec<RevealDelta> = Vec::new();
                for (kind, active) in [
                    (RevealKind::Math, active_math),
                    (RevealKind::Mermaid, active_mermaid),
                    (RevealKind::Html, active_html),
                    (RevealKind::Picture, active_picture),
                ] {
                    for start in reveals.sync_active(kind, active, now) {
                        deltas.push(RevealDelta {
                            kind,
                            start,
                            delta_h: 0.0,
                            collapsing: active != Some(start),
                            finished: false,
                        });
                    }
                }
                let (running, stepped) = reveals.advance_with_deltas(now);
                deltas.extend(stepped);
                (running, deltas)
            };
            if !reveal_deltas.is_empty() {
                self.relayout_source_reveals(reveal_deltas);
            }
            // Q7：点击展开图片时，若源码顶部已滚出视口上方或源码底部超出视口下方，则平滑滚入可见区；
            // 若图片原本完整在视口内则原地平滑展开不乱滚。
            if let Some(pic_start) = self.picture.pending_expand_reveal
                && viewport_h > 0.0
            {
                let snap = self
                    .source_reveals
                    .borrow()
                    .snapshot(super::super::source_reveal::RevealKind::Picture, pic_start);
                let item_ix = self.editor.item_at(pic_start);
                let scroll_top = self.editor.list.logical_scroll_top();
                let clipped_above = scroll_top.item_ix > item_ix
                    || (scroll_top.item_ix == item_ix && f32::from(scroll_top.offset_in_item) > 2.0);
                if clipped_above || snap.is_some_and(|s| s.measured_height.is_some() || !s.running) {
                    self.picture.pending_expand_reveal = None;
                    let max_scroll = self.editor.estimated_max_scroll(viewport_h);
                    let cur_y = self.editor.estimated_scroll_y().clamp(0.0, max_scroll);
                    let item_top_y = self.editor.estimated_item_top(item_ix).unwrap_or(cur_y);
                    let source_h = snap
                        .and_then(|s| s.measured_height)
                        .unwrap_or_else(|| self.scale.body_line());
                    let target_y = if clipped_above {
                        Some((item_top_y - 12.0).clamp(0.0, max_scroll))
                    } else if item_top_y + source_h > cur_y + viewport_h - 16.0 {
                        Some((item_top_y + source_h - viewport_h + 24.0).clamp(0.0, max_scroll))
                    } else {
                        None
                    };
                    if let Some(goal_y) = target_y
                        && (goal_y - cur_y).abs() > 2.0
                    {
                        self.editor.scroll_anim = Some(ScrollAnim {
                            start_y: cur_y,
                            target_y: goal_y,
                            target_item: None,
                            target_bias_y: 0.0,
                            target_center_offset: None,
                            started: now,
                            duration: anim::FOLD,
                        });
                        window.request_animation_frame();
                    }
                }
            }
            if reveal_running {
                window.request_animation_frame();
            }
            if let Some(gap_anim) = self.editor.layout_gap_anim {
                let (_, running) = gap_anim.sample(now);
                let line = gap_anim.line;
                if !running {
                    self.editor.layout_gap_anim = None;
                }
                if !self.editor.source && line < self.editor.doc.line_count() {
                    let offset = self.editor.doc.line_start(line);
                    let item_ix = self.editor.item_at(offset);
                    if item_ix < self.editor.list_len() {
                        let width = self.fallback_content_width();
                        let estimate = self.estimate_item_height(item_ix, width);
                        let scroll_top = self.editor.list.logical_scroll_top();
                        self.editor.heights.splice(item_ix..item_ix + 1, vec![estimate]);
                        self.editor.list.splice(item_ix..item_ix + 1, 1);
                        // GPUI 替换视口首项时会清零项内偏移，动画重测应保留该偏移。
                        if scroll_top.item_ix == item_ix {
                            self.editor.list.scroll_to(scroll_top);
                        }
                    }
                }
                if running {
                    window.request_animation_frame();
                }
            }
        }
        if let Some(scroll_anim) = self.editor.scroll_anim.clone() {
            let max_scroll = self.editor.estimated_max_scroll(viewport_h);
            let live_bias_y = scroll_anim
                .target_item
                .zip(scroll_anim.target_center_offset)
                .and_then(|(item, off)| self.measured_in_item_center_y(item, off))
                .map(|center| center - viewport_h * 0.5)
                .unwrap_or(scroll_anim.target_bias_y);
            let live_target_y = scroll_anim
                .target_item
                .and_then(|item| self.editor.estimated_item_top(item))
                .map(|y| (y + live_bias_y).clamp(0.0, max_scroll))
                .unwrap_or(scroll_anim.target_y);
            let (cur_y, running) = scroll_anim.sample_to(now, live_target_y);
            let offset = self.editor.list_offset_for_estimated_y(cur_y);
            self.editor.list.scroll_to(offset);
            self.editor.scrollbar_hold_until = Some(now + SCROLLBAR_HOLD);
            if running {
                window.request_animation_frame();
            } else {
                self.editor.scroll_anim = None;
                if let Some(target_item) = scroll_anim.target_item
                    && scroll_anim.target_center_offset.is_none()
                    && live_bias_y.abs() <= 0.5
                {
                    let final_offset =
                        self.editor.clamped_top_scroll_offset(target_item, viewport_h);
                    self.editor.list.scroll_to(final_offset);
                } else {
                    let offset = self.editor.list_offset_for_estimated_y(live_target_y);
                    self.editor.list.scroll_to(offset);
                }
            }
        }
        if self.editor.wheel_scroll.is_active() {
            let cur_top = self.editor.list.logical_scroll_top();
            if let Some((prev_top, dir)) = self.editor.last_scroll_probe.take() {
                let same_pos = cur_top.item_ix == prev_top.item_ix
                    && (f32::from(cur_top.offset_in_item) - f32::from(prev_top.offset_in_item))
                        .abs()
                        < 0.05;
                if same_pos && self.editor.wheel_scroll.direction() * dir > 0.0 {
                    self.editor.wheel_scroll.cancel();
                }
            }
            if let Some(step) = self.editor.wheel_scroll.step(now) {
                self.editor.last_scroll_probe = Some((cur_top, step.signum()));
                if self.scroll_by_stable(step) {
                    self.editor.note_manual_scroll(now);
                }
                self.editor.scrollbar_hold_until = Some(now + SCROLLBAR_HOLD);
            }
            if self.editor.wheel_scroll.is_active() {
                window.request_animation_frame();
            } else {
                self.editor.last_scroll_probe = None;
            }
        }
        let top_offset = self.editor.top_offset();
        let heading_ix = if self.editor.outline.is_empty() {
            None
        } else {
            self.editor
                .outline
                .partition_point(|entry| entry.start <= top_offset)
                .checked_sub(1)
        };
        if self.last_outline_sync != Some(heading_ix) {
            self.last_outline_sync = Some(heading_ix);
            cx.emit(EditorEvent::TopOffsetChanged(top_offset));
        }
        let max_scroll = self.editor.estimated_max_scroll(viewport_h);
        let keep_sb_lit = self.editor.scrollbar_hovered
            || self.editor.scrollbar_drag.is_some()
            || self.editor.scroll_anim.is_some()
            || self.editor.wheel_scroll.is_active()
            || self
                .editor
                .scrollbar_hold_until
                .is_some_and(|until| now < until);
        let sb_target = if keep_sb_lit && max_scroll > 1.0 {
            1.0
        } else {
            0.0
        };
        if (self.editor.scrollbar_opacity.target() - sb_target).abs() > 1e-4 {
            let dur = if sb_target > 0.5 {
                anim::SCROLLBAR_IN
            } else {
                anim::SCROLLBAR_OUT
            };
            self.editor.scrollbar_opacity =
                anim::Tween::settled(self.editor.scrollbar_opacity.value(), dur);
            self.editor.scrollbar_opacity.set_target(sb_target, now, false);
        }
        if self.editor.scrollbar_opacity.advance(now) {
            window.request_animation_frame();
        }

        let root = div()
            .id("editor")
            .relative()
            .key_context("Editor")
            .track_focus(&self.editor.focus)
            .flex_1()
            .min_h_0()
            .size_full()
            .overflow_hidden()
            .bg(theme.surfaces.window_bg)
            .cursor(
                if !self.editor.source
                    && (self.hover_tip.footnote_tip.as_ref().is_some_and(|t| t.hovered_ref)
                        || (self.hover_tip.ctrl_down
                            && (self.hover_tip.hovered_def_url || self.hover_tip.hovered_eq_link)))
                {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::IBeam
                },
            )
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                let ctrl = event.modifiers.platform || event.modifiers.control;
                if this.hover_tip.ctrl_down != ctrl {
                    this.hover_tip.ctrl_down = ctrl;
                    if !this.editor.source
                        && (this.hover_tip.hovered_def_url || this.hover_tip.hovered_eq_link)
                    {
                        cx.notify();
                    }
                }
            }));

        let track_bounds_cell = self.editor.scrollbar_track_bounds.clone();
        let sb_opacity = self.editor.scrollbar_opacity.value();
        let sb_hovered = self.editor.scrollbar_hovered || self.editor.scrollbar_drag.is_some();
        let sb_weak = cx.weak_entity();
        let sb_hover_weak = cx.weak_entity();
        let scrollbar = div()
            .id("editor-scrollbar")
            .absolute()
            .top(px(6.))
            .bottom(px(self.bottom_inset))
            .right(px(4.))
            .w(px(12.))
            .cursor(CursorStyle::Arrow)
            .on_hover(move |&hovered, _, cx| {
                let _ = sb_hover_weak.update(cx, |this, cx| {
                    this.set_scrollbar_hovered(hovered, cx);
                });
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.handle_scrollbar_mouse_down(event, cx);
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        track_bounds_cell.set(Some(bounds));
                        bounds
                    },
                    move |bounds, _, window, cx| {
                        let Some(entity) = sb_weak.upgrade() else {
                            return;
                        };
                        let ed = entity.read(cx);
                        let viewport_h = f32::from(ed.editor.list.viewport_bounds().size.height);
                        let (max_scroll, scroll_y) = if let Some(drag) = ed.editor.scrollbar_drag.as_ref() {
                            (drag.locked_max_scroll, drag.current_scroll_y)
                        } else {
                            let max_scroll = ed.editor.estimated_max_scroll(viewport_h);
                            let scroll_y = ed.editor.estimated_scroll_y().clamp(0.0, max_scroll);
                            (max_scroll, scroll_y)
                        };
                        let Some(m) = compute_scrollbar_metrics(
                            viewport_h,
                            max_scroll,
                            scroll_y,
                            f32::from(bounds.size.height),
                        ) else {
                            return;
                        };
                        if sb_opacity <= 0.01 {
                            return;
                        }
                        let bar_w = if sb_hovered { 7.0 } else { 5.0 };
                        let x = bounds.right() - px(bar_w + 1.0);
                        let y = bounds.top() + px(m.thumb_top);
                        let base_alpha = if sb_hovered { 0.56 } else { 0.34 };
                        let color = fade(theme.text.muted, base_alpha * sb_opacity);
                        window.paint_quad(quad(
                            Bounds::new(point(x, y), size(px(bar_w), px(m.thumb_height))),
                            Corners::all(px(bar_w * 0.5)),
                            color,
                            Edges::default(),
                            transparent_black(),
                            BorderStyle::default(),
                        ));
                    },
                )
                .size_full(),
            );

        let wheel_weak = cx.weak_entity();
        let wheel_capture = capture_scroll_wheel(move |event, _, cx| {
            wheel_weak
                .update(cx, |this, cx| this.handle_wheel_scroll(event, cx))
                .unwrap_or(false)
        })
        .absolute()
        .inset_0();

        let measure_weak = cx.weak_entity();
        let list_weak = weak.clone();
        let entity = cx.entity();
        // 每帧绘制列表前清空光标槽位，仅由实际聚焦且绘制到屏幕的行/代码行/表格格重新写入，
        // 再交由位于列表之上的独立 `CaretOverlay` 脱离整树单独闪烁绘制。
        *self.caret_slot.borrow_mut() = None;
        let root = self.bind_editor_actions(root, cx);
        self.bind_editor_mouse(root, cx)
            .child(
                list(self.editor.list.clone(), move |row, window, cx| {
                    let Some(entity) = list_weak.upgrade() else {
                        return div().into_any_element();
                    };
                    let ed = entity.read(cx);
                    let el = ed.build_list_item_element(row, width, theme, &entity, false, window, cx);
                    let watch_math = ed.math.renderer.pending() && ed.math.watch.is_none();
                    let watch_diagrams = ed.diagram.renderer.pending() && ed.diagram.watch.is_none();
                    let watch_html_svgs = ed.html.svg_renderer.pending() && ed.html.svg_watch.is_none();
                    let wake_math_errors = ed.take_math_error_wake();
                    let wake_diagram_errors = ed.take_diagram_error_wake();
                    let wake_html_errors = ed.take_html_error_wake();
                    let probe_pictures = ed.take_picture_probe_trigger();
                    if watch_math {
                        let renderer_weak = list_weak.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = renderer_weak.update(cx, |this, cx| this.watch_math(cx));
                        });
                    }
                    if watch_diagrams {
                        let diagram_weak = list_weak.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = diagram_weak.update(cx, |this, cx| this.watch_diagrams(cx));
                        });
                    }
                    if watch_html_svgs {
                        let svg_weak = list_weak.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = svg_weak.update(cx, |this, cx| this.watch_html_svgs(cx));
                        });
                    }
                    if wake_math_errors {
                        let error_weak = list_weak.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = error_weak
                                .update(cx, |this, cx| this.schedule_math_error_wake(cx));
                        });
                    }
                    if wake_diagram_errors {
                        let error_weak = list_weak.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = error_weak
                                .update(cx, |this, cx| this.schedule_diagram_error_wake(cx));
                        });
                    }
                    if wake_html_errors {
                        let error_weak = list_weak.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = error_weak
                                .update(cx, |this, cx| this.schedule_html_error_wake(cx));
                        });
                    }
                    if probe_pictures {
                        let probe_weak = list_weak.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = probe_weak.update(cx, |this, cx| {
                                this.flush_picture_probes(cx);
                            });
                        });
                    }
                    el
                })
                .size_full(),
            )
            .child(
                canvas(
                    move |_, window, cx| {
                        let Some(entity) = measure_weak.upgrade() else {
                            return;
                        };
                        let (is_tier1, unmeasured, paused, center, avail_w) = {
                            let ed = entity.read(cx);
                            let vp_w = f32::from(ed.editor.list.viewport_bounds().size.width);
                            let resizing = ed.editor.resize_settle_until.is_some()
                                || ed.editor.height_recompute.is_some();
                            (
                                ed.editor.is_tier1_full_measure(),
                                ed.editor.heights.unmeasured_count(),
                                ed.editor.scrollbar_drag.is_some() || resizing,
                                ed.editor.list.logical_scroll_top().item_ix,
                                vp_w.max(f32::from(width)),
                            )
                        };
                        entity.update(cx, |this, _| {
                            this.sync_visible_heights();
                        });
                        if unmeasured == 0 || paused {
                            return;
                        }
                        let batch_cap = if is_tier1 { unmeasured } else { 64 };
                        let batch = entity.update(cx, |this, _| {
                            this.editor
                                .heights
                                .next_unmeasured_batch_with_scope(center, batch_cap, is_tier1)
                        });
                        if batch.is_empty() {
                            return;
                        }
                        let avail = size(
                            AvailableSpace::Definite(px(avail_w)),
                            AvailableSpace::MinContent,
                        );
                        let started = Instant::now();
                        let mut measured = Vec::with_capacity(batch.len());
                        for ix in batch {
                            // Tier 1 同样遵守 4ms 帧预算，避免 200 KiB 含多表格文档首帧同步卡顿。
                            if !measured.is_empty() && started.elapsed() >= MEASURE_FRAME_BUDGET {
                                break;
                            }
                            let mut item_el = {
                                let ed = entity.read(cx);
                                ed.build_list_item_element(
                                    ix,
                                    width,
                                    theme,
                                    &entity,
                                    true,
                                    window,
                                    cx,
                                )
                            };
                            let sz = item_el.layout_as_root(avail, window, cx);
                            measured.push((ix, f32::from(sz.height)));
                        }
                        if !measured.is_empty() {
                            entity.update(cx, |this, _| {
                                this.editor.heights.set_measured_batch(&measured);
                            });
                        }
                        let need_more = {
                            let ed = entity.read(cx);
                            if is_tier1 {
                                ed.editor.heights.unmeasured_count() > 0
                            } else {
                                ed.editor.heights.has_unmeasured_near(center, 48)
                            }
                        };
                        if need_more {
                            window.request_animation_frame();
                        }
                    },
                    |_, (), _, _| (),
                )
                .absolute()
                .size_0(),
            )
            .child(self.caret_overlay.clone())
            .when_some(self.picture.drop_caret, |el, drop_offset| {
                let drop_weak = weak.clone();
                let drop_color = theme.accent.primary;
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |_, (), window, cx| {
                            let Some(entity) = drop_weak.upgrade() else {
                                return;
                            };
                            let ed = entity.read(cx);
                            let layouts = ed.editor.layouts.borrow();
                            let Some((_, row)) = layouts.range(..=drop_offset).next_back() else {
                                return;
                            };
                            let proj = row.projection();
                            if !(proj.source_start..=proj.source_end).contains(&drop_offset) {
                                return;
                            }
                            let Some(geom) = row.caret_geometry(drop_offset) else {
                                return;
                            };
                            let rect = crate::ui::caret::caret_bounds(
                                geom.x,
                                geom.row_top,
                                geom.font_size,
                                row.line_height,
                                window.scale_factor(),
                            );
                            let bar = Bounds::new(
                                point(rect.origin.x, rect.origin.y),
                                size(px(2.), rect.size.height),
                            );
                            window.paint_quad(quad(
                                bar,
                                Corners::all(px(1.)),
                                drop_color,
                                Edges::default(),
                                transparent_black(),
                                BorderStyle::default(),
                            ));
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .child(wheel_capture)
            .when(max_scroll > 1.0, |el| el.child(scrollbar))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, input.clone()),
                            cx,
                        );
                        let focused = focus.is_focused(window);
                        let scale_factor = window.scale_factor();
                        if input.update(cx, |this, _| this.reconcile_viewport_scroll(focused, scale_factor)) {
                            let next_input = input.clone();
                            window.on_next_frame(move |_, cx| {
                                let _ = next_input.update(cx, |_, cx| cx.notify());
                            });
                        }
                    },
                )
                .absolute()
                .size_0(),
            )
            .when_some(self.render_footnote_tooltip(theme, &entity), |el, card| {
                el.child(card)
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_list_item_element(
        &self,
        row: usize,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        const FOCUS_DIM_OPACITY: f32 = 0.32;
        // 使用缓存视口高度，避免在 GPUI `List` 布局回调持有 RefMut 时重入借用 `list.viewport_bounds()`。
        let (top_pad, bottom_pad) = self.typewriter_padding(self.typewriter.cached_viewport_h.get());
        if self.editor.source {
            let (doc, selection) = self.editor.view();
            let rows = self.editor.view_rows();
            let is_last = row + 1 == rows.count(doc);
            let focus_range = if self.readonly {
                self.typewriter.preview_focus_range.clone()
            } else {
                Some(selection.range())
            };
            let dimmed = self.editor_settings.focus_mode
                && !self.typewriter.focus_scroll_suspended
                && is_dimmed_in_source(doc, rows, row, focus_range.as_ref());
            let row_el = self.editor_row(row, width, 0, 0.0, theme, entity, measure_only, window, cx);
            if is_last || dimmed {
                return div()
                    .w_full()
                    .when(is_last, |el| el.pb(px(bottom_pad)))
                    .when(dimmed, |el| el.opacity(FOCUS_DIM_OPACITY))
                    .child(row_el)
                    .into_any_element();
            }
            return row_el;
        }
        let tree = self.editor.tree();
        let Some(block) = tree.items.get(row) else {
            return div().into_any_element();
        };
        let (doc, selection) = self.editor.view();
        let focus_range = if self.readonly {
            self.typewriter.preview_focus_range.clone()
        } else {
            Some(selection.range())
        };
        let dimmed = self.editor_settings.focus_mode
            && !self.typewriter.focus_scroll_suspended
            && is_dimmed_in_live(doc, tree, row, focus_range.as_ref());
        let live_gutter_w = self.live_gutter_width_px();
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .when(row == 0, |el| el.pt(px(top_pad)))
            .when(row + 1 == tree.items.len(), |el| el.pb(px(bottom_pad)))
            .when(dimmed, |el| el.opacity(FOCUS_DIM_OPACITY))
            .child(
                div()
                    .w(width + px(live_gutter_w))
                    .pl(px(live_gutter_w))
                    .child(self.render_block(block, width, theme, entity, measure_only, window, cx)),
            )
            .into_any_element()
    }
}

fn reveal_delta(start: Pixels, end: Pixels, visible_start: Pixels, visible_end: Pixels) -> Pixels {
    if start < visible_start {
        start - visible_start
    } else if end > visible_end {
        end - visible_end
    } else {
        px(0.)
    }
}

fn scroll_adjust_margin(visible_h: f32, line_h: f32) -> f32 {
    if visible_h <= line_h {
        0.0
    } else {
        SCROLL_ADJUST_MARGIN
            .min((visible_h - line_h) * 0.35)
            .max(0.0)
    }
}

fn caret_safe_bounds(viewport: Bounds<Pixels>, bottom_inset: f32, line_h: Pixels) -> (Pixels, Pixels) {
    let visible_top = viewport.top();
    let visible_bottom = (viewport.bottom() - px(bottom_inset.max(0.0))).max(visible_top);
    let margin = px(scroll_adjust_margin(
        f32::from(visible_bottom - visible_top),
        f32::from(line_h),
    ));
    (visible_top + margin, visible_bottom - margin)
}

fn caret_reveal_delta(
    caret: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    bottom_inset: f32,
    shift: Pixels,
) -> Pixels {
    // 临时定位或锚点合并换了测量原点，目标仍取原视口 140px 安全区能完整露出光标的最近位置。
    let (safe_top, safe_bottom) = caret_safe_bounds(viewport, bottom_inset, caret.size.height);
    reveal_delta(
        caret.top() + shift,
        caret.bottom() + shift,
        safe_top,
        safe_bottom,
    ) - shift
}

fn estimated_caret_viewport_top(current: f32, visible_h: f32, caret: f32, line: f32) -> f32 {
    let margin = scroll_adjust_margin(visible_h, line);
    if caret < current + margin {
        (caret - margin).max(0.0)
    } else if caret + line > current + visible_h - margin {
        (caret + line + margin - visible_h).max(0.0)
    } else {
        current
    }
}

/// 源码模式下按空行分隔的段落判定某视觉行是否应在专注模式下淡化。
/// `focus_range` 为 `None`（例如预览模式尚未指定焦点目标）时不淡化任何行。
pub(in super::super) fn is_dimmed_in_source(
    doc: &pumice_core::Document,
    rows: &pumice_core::Rows,
    row: usize,
    focus_range: Option<&Range<usize>>,
) -> bool {
    let Some(r) = focus_range else {
        return false;
    };
    let doc_len = doc.len();
    let sel_start_line = doc.line_at(r.start.min(doc_len));
    let end_probe = if r.end > r.start { r.end - 1 } else { r.end };
    let sel_end_line = doc.line_at(end_probe.min(doc_len));
    let total = doc.line_count().max(1);
    let mut para_start = sel_start_line;
    while para_start > 0 && !doc.is_blank_line(para_start - 1) {
        para_start -= 1;
    }
    let mut para_end = sel_end_line;
    while para_end + 1 < total && !doc.is_blank_line(para_end + 1) {
        para_end += 1;
    }
    let (row_line, _) = rows.range(doc, row);
    row_line < para_start || row_line > para_end
}

/// 实时模式下按顶层块判定某个块项是否应在专注模式下淡化。
/// `focus_range` 为 `None`（例如预览模式尚未指定焦点目标）时不淡化任何块。
pub(in super::super) fn is_dimmed_in_live(
    doc: &pumice_core::Document,
    tree: &pumice_core::BlockTree,
    row: usize,
    focus_range: Option<&Range<usize>>,
) -> bool {
    let Some(r) = focus_range else {
        return false;
    };
    let doc_len = doc.len();
    let active_start = tree.item_for_offset(r.start.min(doc_len));
    let end_probe = if r.end > r.start { r.end - 1 } else { r.end };
    let active_end = tree.item_for_offset(end_probe.min(doc_len));
    row < active_start || row > active_end
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, Pixels, point, px, size};

    #[test]
    fn keyboard_caret_reveal_scrolls_only_by_the_clipped_distance() {
        assert_eq!(super::reveal_delta(px(18.), px(19.), px(20.), px(160.)), px(-2.));
        assert_eq!(super::reveal_delta(px(45.), px(46.), px(20.), px(160.)), px(0.));
        assert_eq!(super::reveal_delta(px(155.), px(175.), px(20.), px(160.)), px(15.));
    }

    #[test]
    fn scroll_adjust_margin_clamps_short_viewports_without_oscillation() {
        // 标准视口采用 Typora 140px 上下缓冲。
        assert_eq!(super::scroll_adjust_margin(800., 24.), 140.);
        // 矮分屏视口（300px）自动钳制，保证安全区宽度 >= 30% 视口高。
        let short_m = super::scroll_adjust_margin(300., 20.);
        assert!((short_m - 98.).abs() < 0.01);
        assert!(300. - short_m * 2. >= 90.);
        // 极矮视口（<= 单行高）退化为 0，不反转上下界。
        assert_eq!(super::scroll_adjust_margin(20., 20.), 0.);
        assert_eq!(super::scroll_adjust_margin(12., 20.), 0.);
    }

    #[test]
    fn keyboard_caret_reveal_keeps_visible_rows_inside_a_tall_item_still() {
        // 视口 [80, 680]，扣除 bottom_inset = 0 后 140px 安全区为 [220, 540]。
        let viewport = Bounds::new(point(px(0.), px(80.)), size(px(900.), px(600.)));
        let caret = |y| Bounds::new(point(px(300.), px(y)), size(px(2.), px(20.)));
        assert_eq!(super::caret_reveal_delta(caret(230.), viewport, 0., px(0.)), px(0.));
        assert_eq!(super::caret_reveal_delta(caret(527.), viewport, 0., px(0.)), px(7.));
        assert_eq!(super::caret_reveal_delta(caret(213.), viewport, 0., px(0.)), px(-7.));
        // 扣除底部状态栏 40px 后可见区为 [80, 640]，安全区为 [220, 500]。
        assert_eq!(super::caret_reveal_delta(caret(490.), viewport, 40., px(0.)), px(10.));
    }

    #[test]
    fn keyboard_caret_reveal_corrects_a_provisional_scroll_from_either_edge() {
        // 安全区为 [220, 540]。
        let viewport = Bounds::new(point(px(0.), px(80.)), size(px(900.), px(600.)));
        let caret = Bounds::new(point(px(300.), px(300.)), size(px(2.), px(20.)));
        // orig = [750, 770] -> 需下移 230px -> 相对当前位置 -220px（落于 safe_bottom = 540）。
        assert_eq!(super::caret_reveal_delta(caret, viewport, 0., px(450.)), px(-220.));
        // orig = [-100, -80] -> 需上移 -320px -> 相对当前位置 +80px（落于 safe_top = 220）。
        assert_eq!(super::caret_reveal_delta(caret, viewport, 0., px(-400.)), px(80.));
        // 合并锚点补偿 anchor_delta = +30（shift = -30）：原 caret [250, 270] 偏移后变 [220, 240] 仍安全。
        assert_eq!(
            super::caret_reveal_delta(caret_at(250.), viewport, 0., px(-30.)),
            px(30.)
        );
        // 若锚点补偿后顶入缓冲区（240 - 30 = 210 < 220），单帧合并总位移为 +20px（落于 220）。
        assert_eq!(
            super::caret_reveal_delta(caret_at(240.), viewport, 0., px(-30.)),
            px(20.)
        );
    }

    #[test]
    fn keyboard_caret_reveal_primes_a_clipped_row_inside_the_current_item() {
        // visible_h = 600, line = 20 -> margin = 140，安全区相对 current 为 [140, 460]。
        assert_eq!(super::estimated_caret_viewport_top(1500., 600., 480., 20.), 340.);
        assert_eq!(super::estimated_caret_viewport_top(400., 600., 1050., 20.), 610.);
        assert_eq!(super::estimated_caret_viewport_top(400., 600., 600., 20.), 400.);
        // 靠近文档顶部时钳制到 0。
        assert_eq!(super::estimated_caret_viewport_top(200., 600., 80., 20.), 0.);
    }

    fn caret_at(y: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(300.), px(y)), size(px(2.), px(20.)))
    }

    #[test]
    fn focus_dimming_in_source_handles_none_and_paragraph_boundaries() {
        let doc = pumice_core::Document::new("first line\nsecond line\n\nthird line\n");
        let rows = pumice_core::Rows::new(&doc);
        // 预览模式尚未指定焦点目标时，不淡化任何行
        assert!(!super::is_dimmed_in_source(&doc, &rows, 0, None));
        assert!(!super::is_dimmed_in_source(&doc, &rows, 3, None));

        // 焦点在第一段内：第一段两行保持高亮，空行与第二段淡化
        let r1 = 2..2;
        assert!(!super::is_dimmed_in_source(&doc, &rows, 0, Some(&r1)));
        assert!(!super::is_dimmed_in_source(&doc, &rows, 1, Some(&r1)));
        assert!(super::is_dimmed_in_source(&doc, &rows, 2, Some(&r1)));
        assert!(super::is_dimmed_in_source(&doc, &rows, 3, Some(&r1)));

        // 跨段选区覆盖两段（结束偏移恰好在第三段内）
        let r_span = 0..doc.len();
        assert!(!super::is_dimmed_in_source(&doc, &rows, 0, Some(&r_span)));
        assert!(!super::is_dimmed_in_source(&doc, &rows, 3, Some(&r_span)));
    }

    #[test]
    fn focus_dimming_in_live_handles_none_and_block_ranges() {
        let text = "# Title\n\nParagraph one\n\nParagraph two\n";
        let doc = pumice_core::Document::new(text);
        let parsed = pumice_core::Markdown::parse(text);
        let tree = pumice_core::BlockTree::build(text, &parsed);
        assert!(tree.items.len() >= 3);

        // 无目标时不淡化任何块
        for i in 0..tree.items.len() {
            assert!(!super::is_dimmed_in_live(&doc, &tree, i, None));
        }

        // 聚焦第二块（Paragraph one）时仅该块高亮
        let p1_start = text.find("Paragraph one").unwrap();
        let focus = p1_start..p1_start;
        let active = tree.item_for_offset(p1_start);
        for i in 0..tree.items.len() {
            assert_eq!(
                super::is_dimmed_in_live(&doc, &tree, i, Some(&focus)),
                i != active
            );
        }
    }

}
