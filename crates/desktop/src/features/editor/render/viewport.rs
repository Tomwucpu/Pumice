//! 编辑器视口编排：虚拟列表装配、分帧测量、滚动条、动画步进与打字机居中。

use std::{ops::Range, time::Instant};

use gpui::{prelude::*, *};

use super::super::{
    EditorEvent, EditorView,
    state::{
        EditorState, MEASURE_FRAME_BUDGET, SCROLLBAR_HOLD, ScrollAnim, compute_scrollbar_metrics,
    },
};
use crate::ui::{
    anim, capture_scroll_wheel,
    theme::{ActiveTheme, Theme, fade},
};

impl EditorView {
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

        let width_bits = f32::from(width).to_bits();
        let text_scale_bits = self.scale.text_scale.to_bits();
        let zoom_bits = self.scale.zoom_scale.to_bits();
        let layout_changed = self.editor.measured_width_bits != Some(width_bits)
            || self.editor.measured_dark != Some(theme.dark)
            || self.editor.measured_source != Some(self.editor.source)
            || self.editor.measured_text_scale_bits != Some(text_scale_bits)
            || self.editor.measured_zoom_bits != Some(zoom_bits);
        if layout_changed {
            let had_prev = self.editor.measured_width_bits.is_some();
            let anchor = had_prev.then(|| self.capture_viewport_anchor());
            self.editor.measured_width_bits = Some(width_bits);
            self.editor.measured_dark = Some(theme.dark);
            self.editor.measured_source = Some(self.editor.source);
            self.editor.measured_text_scale_bits = Some(text_scale_bits);
            self.editor.measured_zoom_bits = Some(zoom_bits);
            self.rebuild_height_table(f32::from(width));
            if had_prev && self.editor.is_tier1_full_measure() {
                self.editor.list =
                    EditorState::build_list_mode(self.editor.list_len(), true, cx);
            }
            if let Some(anchor) = anchor {
                self.restore_viewport_anchor(anchor);
            }
        }

        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        if viewport_h > 0.0 {
            let prev_vp_h = self.typewriter.cached_viewport_h.get();
            self.typewriter.cached_viewport_h.set(viewport_h);
            if self.effective_typewriter_mode() && (viewport_h - prev_vp_h).abs() > 2.0 {
                self.rebuild_height_table(f32::from(width));
            }
        }
        let now = Instant::now();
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
        }
        if let Some(scroll_anim) = self.editor.scroll_anim.clone() {
            let max_scroll = self.editor.estimated_max_scroll(viewport_h);
            let live_target_y = scroll_anim
                .target_item
                .and_then(|item| self.editor.estimated_item_top(item))
                .map(|y| (y + scroll_anim.target_bias_y).clamp(0.0, max_scroll))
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
                    && scroll_anim.target_bias_y.abs() <= 0.5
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
                self.scroll_by_stable(step);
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
                        || (self.hover_tip.ctrl_down && self.hover_tip.hovered_def_url))
                {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::IBeam
                },
            );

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
                        let (is_tier1, unmeasured, dragging, center, avail_w) = {
                            let ed = entity.read(cx);
                            let vp_w = f32::from(ed.editor.list.viewport_bounds().size.width);
                            (
                                ed.editor.is_tier1_full_measure(),
                                ed.editor.heights.unmeasured_count(),
                                ed.editor.scrollbar_drag.is_some(),
                                ed.editor.list.logical_scroll_top().item_ix,
                                vp_w.max(f32::from(width)),
                            )
                        };
                        entity.update(cx, |this, _| {
                            this.sync_visible_heights();
                        });
                        if unmeasured == 0 || dragging {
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
                            if !is_tier1
                                && !measured.is_empty()
                                && started.elapsed() >= MEASURE_FRAME_BUDGET
                            {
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
                        if let Some(offset) = input.read(cx).editor.pending_reveal {
                            let adjusted = input.update(cx, |this, _| {
                                this.editor.pending_reveal = None;
                                this.editor.ensure_offset_visible(offset)
                            });
                            if adjusted {
                                let next_input = input.clone();
                                window.on_next_frame(move |_, cx| {
                                    let _ = next_input.update(cx, |_, cx| cx.notify());
                                });
                            }
                        }
                        if let Some(anchor) =
                            input.update(cx, |this, _| this.editor.pending_anchor.take())
                            && let Some(target_dy) = anchor.screen_dy
                        {
                            let cur_dy = {
                                let ed = input.read(cx);
                                let vp_top = f32::from(ed.editor.list.viewport_bounds().top());
                                ed.editor
                                    .layouts
                                    .borrow()
                                    .range(..=anchor.top_offset)
                                    .next_back()
                                    .and_then(|(_, g)| g.position(anchor.top_offset))
                                    .map(|pos| f32::from(pos.y) - vp_top)
                            };
                            if let Some(cur_dy) = cur_dy
                                && (cur_dy - target_dy).abs() > 0.5
                            {
                                let next_input = input.clone();
                                let delta = cur_dy - target_dy;
                                window.on_next_frame(move |_, cx| {
                                    let _ = next_input.update(cx, |this, cx| {
                                        this.scroll_by_stable(delta);
                                        cx.notify();
                                    });
                                });
                            }
                        }
                        // 打字机模式居中：直接使用 GPUI 实测行/块几何与 list.scroll_by，避免估算高度回退导致的跳跃闪烁。
                        let tw_plan = {
                            let ed = input.read(cx);
                            if !ed.effective_typewriter_mode()
                                || ed.editor.scrollbar_drag.is_some()
                                || ed.editor.scroll_anim.is_some()
                            {
                                None
                            } else {
                                let head = ed.editor.selection.head;
                                let caret_moved = ed.typewriter.last_caret != Some(head);
                                let should_center = ed.typewriter.pending_center
                                    || (ed.editor_settings.always_keep_caret_in_middle
                                        && caret_moved);
                                if should_center {
                                    let vp = ed.editor.list.viewport_bounds();
                                    let vp_top = f32::from(vp.top());
                                    let vp_h = f32::from(vp.size.height);
                                    if vp_h > 1.0 {
                                        let total_items = ed.editor.list_len();
                                        let item = ed.editor.item_for_caret(head);
                                        let max_up = ed
                                            .editor
                                            .list
                                            .bounds_for_item(0)
                                            .map(|b| (vp_top - f32::from(b.top())).max(0.0));
                                        let max_down = total_items
                                            .checked_sub(1)
                                            .and_then(|last| ed.editor.list.bounds_for_item(last))
                                            .map(|b| {
                                                (f32::from(b.bottom()) - (vp_top + vp_h)).max(0.0)
                                            });
                                        // 仅在源区间确实覆盖 `head` 时才信任 `layouts`，防止表格/代码块误取上一段坐标导致大幅跳跃。
                                        let from_layout = ed
                                            .editor
                                            .layouts
                                            .borrow()
                                            .range(..=head)
                                            .next_back()
                                            .and_then(|(_, g)| {
                                                let proj = g.projection();
                                                (proj.source_start <= head
                                                    && head <= proj.source_end)
                                                    .then(|| {
                                                        g.position(head).map(|p| {
                                                            f32::from(p.y)
                                                                + f32::from(g.line_height) * 0.5
                                                        })
                                                    })
                                                    .flatten()
                                            });
                                        let from_cell = if from_layout.is_none()
                                            && !ed.editor.source
                                            && let Some(sel) = ed.table.selected
                                        {
                                            ed.cell_layouts
                                                .borrow()
                                                .get(&(sel.start, sel.head))
                                                .map(|cl| {
                                                    f32::from(cl.bounds.top())
                                                        + f32::from(cl.bounds.size.height) * 0.5
                                                })
                                        } else {
                                            None
                                        };
                                        let from_item_bounds = if from_layout.is_none()
                                            && from_cell.is_none()
                                        {
                                            ed.editor.list.bounds_for_item(item).map(|b| {
                                                let bh = f32::from(b.size.height);
                                                let btop = f32::from(b.top());
                                                if !ed.editor.source && bh > vp_h * 0.5 {
                                                    let doc = &ed.editor.doc;
                                                    if let Some(block) =
                                                        ed.editor.tree().items.get(item)
                                                    {
                                                        let line =
                                                            doc.line_at(head.min(doc.len()));
                                                        let span_lines = block
                                                            .last_line
                                                            .saturating_sub(block.first_line)
                                                            .saturating_add(1)
                                                            as f32;
                                                        let rel = line
                                                            .saturating_sub(block.first_line)
                                                            as f32
                                                            + 0.5;
                                                        btop + (bh * (rel / span_lines))
                                                            .clamp(0.0, bh)
                                                    } else {
                                                        btop + bh * 0.5
                                                    }
                                                } else {
                                                    btop + bh * 0.5
                                                }
                                            })
                                        } else {
                                            None
                                        };
                                        let center_y =
                                            from_layout.or(from_cell).or(from_item_bounds);
                                        Some((
                                            head,
                                            caret_moved,
                                            center_y,
                                            vp_top + vp_h * 0.5,
                                            max_up,
                                            max_down,
                                        ))
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            }
                        };
                        if let Some((head, caret_moved, center_y, vp_mid, max_up, max_down)) =
                            tw_plan
                        {
                            let next_input = input.clone();
                            let can_retry = input.update(cx, |this, _| {
                                if caret_moved && this.typewriter.reveal_budget == 0 {
                                    this.typewriter.reveal_budget = 2;
                                }
                                this.typewriter.pending_center = false;
                                this.typewriter.last_caret = Some(head);
                                if center_y.is_some() {
                                    this.typewriter.reveal_budget = 0;
                                    false
                                } else if this.typewriter.reveal_budget > 0 {
                                    this.typewriter.reveal_budget -= 1;
                                    true
                                } else {
                                    false
                                }
                            });
                            if let Some(y) = center_y {
                                let mut delta = y - vp_mid;
                                if let Some(limit_up) = max_up {
                                    delta = delta.max(-limit_up);
                                }
                                if let Some(limit_down) = max_down {
                                    delta = delta.min(limit_down);
                                }
                                if delta.abs() > 2.0 {
                                    window.on_next_frame(move |_, cx| {
                                        let _ = next_input.update(cx, |this, cx| {
                                            this.editor.list.scroll_by(px(delta));
                                            cx.notify();
                                        });
                                    });
                                }
                            } else if can_retry {
                                // 目标项不在视口内时最多有限次揭示，杜绝无坐标情况下的无限重绘循环。
                                window.on_next_frame(move |_, cx| {
                                    let _ = next_input.update(cx, |this, cx| {
                                        this.editor.ensure_offset_visible(head);
                                        this.typewriter.pending_center = true;
                                        cx.notify();
                                    });
                                });
                            }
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
            let row_el = self.editor_row(row, width, 0, theme, entity, measure_only, window, cx);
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
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .when(row == 0, |el| el.pt(px(top_pad)))
            .when(row + 1 == tree.items.len(), |el| el.pb(px(bottom_pad)))
            .when(dimmed, |el| el.opacity(FOCUS_DIM_OPACITY))
            .child(self.render_block(block, width, theme, entity, measure_only, window, cx))
            .into_any_element()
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
