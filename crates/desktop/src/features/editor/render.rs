//! 编辑器视图渲染：虚拟列表装配、行分片调度、代码块卡片与任务列表交互。

use std::{
    cell::Cell,
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    ops::Range,
    rc::Rc,
    time::Instant,
};

use gpui::{prelude::*, *};
use pumice_core::{HighlightToken, Markdown, Selection, Style as MarkdownStyle, hits_in_row};

use super::{
    EditorEvent, EditorView, alert_meta,
    code_block, emoji_suggest,
    geometry::{Geometry, hit},
    layout, picture,
    projection::{
        Projection, ProjectionOptions, RichSubline, RowLayout, extract_bg_spans, shape_rich_row,
        shape_unwrapped_line, should_draw_heading_underline,
    },
    state::{
        CodeRowInfo, EditorState, MEASURE_FRAME_BUDGET, SCROLLBAR_HOLD, ShapeEntry, ShapeKey,
        SourceLabel, TextDrag, code_block_body_lines, code_block_copy_range, compute_scrollbar_metrics,
        drag_frozen, emoji_click_selection, frozen_at_press, inline_owner_revealed,
        revealed_emojis_at, revealed_inline_at, revealed_replacements_at, revealed_rule_spans,
    },
};
use crate::features::table;
use crate::ui::{
    actions::{
        Backspace, BackTab, Bold, ClearFormat, Copy, CopyPlain, Cut, Delete, DemoteHeading, Down,
        End, Enter, ExitCodeBlock, Finish, Heading1, Heading2, Heading3, Heading4, Heading5,
        Heading6, Home, InlineCode, InsertCodeFence, InsertLink, InsertMathBlock, InsertTable, Italic, Left,
        OrderedList, Paragraph, Paste, PromoteHeading, Quote, Right, SelectAll, SelectDown,
        SelectEnd, SelectHome, SelectLeft, SelectRight, SelectUp, SoftBreak, Start, Strike, Tab,
        TableDeleteRow, TableMoveColLeft, TableMoveColRight, TableMoveRowDown, TableMoveRowUp,
        Underline, Undo, Redo, UnorderedList, Up,
    },
    anim, capture_scroll_wheel, icons,
    inline_code::{self, CodeText, CodeTextStyle},
    theme::{ActiveTheme, Theme, fade, metrics, mix},
    tooltip_text,
};

/// 行内公式的浮动预览内容（实时渲染图像、错误文字或空块提示）。
struct InlineMathPreview {
    offset: usize,
    image: Option<super::math_render::FormulaImage>,
    error: Option<String>,
    hint: Option<&'static str>,
}

impl EditorView {
    pub(super) fn render_editor_viewport(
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
            let prev_vp_h = self.cached_viewport_h.get();
            self.cached_viewport_h.set(viewport_h);
            if self.effective_typewriter_mode() && (viewport_h - prev_vp_h).abs() > 2.0 {
                self.rebuild_height_table(f32::from(width));
            }
        }
        let now = Instant::now();
        if !self.editor.source {
            let focused = self.is_edit_focused(window);
            self.sync_emoji_suggest(focused);
            self.sync_fence_suggest(focused);
            let editing_focus = !self.readonly && (focused || self.lightbox.is_some());
            let active_math = self.active_display_math_start(editing_focus);
            let active_mermaid = self.active_mermaid_start(editing_focus);
            let active_html = self.active_html_start(editing_focus);
            let (reveal_running, reveal_dirty) = {
                let mut reveals = self.source_reveals.borrow_mut();
                let mut dirty =
                    reveals.sync_active(super::source_reveal::RevealKind::Math, active_math, now);
                dirty.extend(reveals.sync_active(
                    super::source_reveal::RevealKind::Mermaid,
                    active_mermaid,
                    now,
                ));
                dirty.extend(reveals.sync_active(
                    super::source_reveal::RevealKind::Html,
                    active_html,
                    now,
                ));
                let (running, stepped) = reveals.advance(now);
                dirty.extend(stepped);
                (running, dirty)
            };
            if !reveal_dirty.is_empty() {
                self.relayout_source_reveals(reveal_dirty);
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
                    && (self.footnote_tip.as_ref().is_some_and(|t| t.hovered_ref)
                        || (self.ctrl_down && self.hovered_def_url))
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
                    let watch_math = ed.math_renderer.pending() && ed.math_watch.is_none();
                    let watch_diagrams = ed.diagram_renderer.pending() && ed.diagram_watch.is_none();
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
                                let caret_moved = ed.last_typewriter_caret != Some(head);
                                let should_center = ed.pending_typewriter_center
                                    || (ed.editor_settings.always_keep_caret_in_middle
                                        && caret_moved);
                                if should_center {
                                    let vp = ed.editor.list.viewport_bounds();
                                    let vp_top = f32::from(vp.top());
                                    let vp_h = f32::from(vp.size.height);
                                    if vp_h > 1.0 {
                                        let total_items = ed.editor.list_len();
                                        let item = ed.editor.item_at(head);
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
                                if caret_moved && this.typewriter_reveal_budget == 0 {
                                    this.typewriter_reveal_budget = 2;
                                }
                                this.pending_typewriter_center = false;
                                this.last_typewriter_caret = Some(head);
                                if center_y.is_some() {
                                    this.typewriter_reveal_budget = 0;
                                    false
                                } else if this.typewriter_reveal_budget > 0 {
                                    this.typewriter_reveal_budget -= 1;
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
                                        this.pending_typewriter_center = true;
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
    pub(crate) fn build_list_item_element(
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
        let (top_pad, bottom_pad) = self.typewriter_padding(self.cached_viewport_h.get());
        if self.editor.source {
            let (doc, selection) = self.editor.view();
            let rows = self.editor.view_rows();
            let is_last = row + 1 == rows.count(doc);
            let focus_range = if self.readonly {
                self.preview_focus_range.clone()
            } else {
                Some(selection.range())
            };
            let dimmed = self.editor_settings.focus_mode
                && !self.focus_scroll_suspended
                && is_dimmed_in_source(doc, rows, row, focus_range.as_ref());
            let row_el = self.editor_row(row, width, theme, entity, measure_only, window, cx);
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
        let line = doc.line_at(selection.head);
        let editing_gap = !self.readonly
            && selection.range().is_empty()
            && row == tree.item_for_offset(selection.head)
            && doc.is_blank_line(line);
        let focus_range = if self.readonly {
            self.preview_focus_range.clone()
        } else {
            Some(selection.range())
        };
        let dimmed = self.editor_settings.focus_mode
            && !self.focus_scroll_suspended
            && is_dimmed_in_live(doc, tree, row, focus_range.as_ref());
        let gap_row = |window: &mut Window| {
            self.editor_row(
                self.editor.view_rows().first(line),
                width,
                theme,
                entity,
                measure_only,
                window,
                cx,
            )
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .when(row == 0, |el| el.pt(px(top_pad)))
            .when(editing_gap && line < block.first_line, |el| {
                el.child(gap_row(window))
            })
            .when(row + 1 == tree.items.len(), |el| el.pb(px(bottom_pad)))
            .when(dimmed, |el| el.opacity(FOCUS_DIM_OPACITY))
            .child(self.render_block(block, width, theme, entity, measure_only, window, cx))
            .when(editing_gap && line > block.last_line, |el| {
                el.child(gap_row(window))
            })
            .into_any_element()
    }

    fn bind_editor_actions(&self, el: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        el.on_action(cx.listener(|this, _: &Left, window, cx| {
            if !this.editor.source
                && this.table.is_active()
                && table::grid_step_horizontal(this, false, false, window, cx)
            {
                return;
            }
            this.navigate("left", false, cx);
        }))
            .on_action(cx.listener(|this, _: &Right, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_horizontal(this, true, false, window, cx)
                {
                    return;
                }
                this.navigate("right", false, cx);
            }))
            .on_action(cx.listener(|this, _: &Up, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, -1, window, cx)
                {
                    return;
                }
                this.navigate("up", false, cx);
            }))
            .on_action(cx.listener(|this, _: &Down, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, 1, window, cx)
                {
                    return;
                }
                this.navigate("down", false, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_horizontal(this, false, true, window, cx)
                {
                    return;
                }
                this.navigate("left", true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectRight, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_horizontal(this, true, true, window, cx)
                {
                    return;
                }
                this.navigate("right", true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.navigate("up", true, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.navigate("down", true, cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.navigate("home", false, cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| this.navigate("end", false, cx)))
            .on_action(cx.listener(|this, _: &SelectHome, _, cx| this.navigate("home", true, cx)))
            .on_action(cx.listener(|this, _: &SelectEnd, _, cx| this.navigate("end", true, cx)))
            .on_action(cx.listener(|this, _: &Start, _, cx| this.navigate("start", false, cx)))
            .on_action(cx.listener(|this, _: &Finish, _, cx| this.navigate("finish", false, cx)))
            .on_action(cx.listener(|this, _: &Backspace, window, cx| {
                if !this.editor.source && this.table.is_multi_selection() {
                    table::grid_clear_selected(this, window, cx);
                    return;
                }
                this.erase(false, cx);
            }))
            .on_action(cx.listener(|this, _: &Delete, window, cx| {
                if !this.editor.source && this.table.is_multi_selection() {
                    table::grid_clear_selected(this, window, cx);
                    return;
                }
                this.erase(true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all_smart(cx)))
            .on_action(cx.listener(|this, _: &Enter, window, cx| {
                if !this.editor.source && this.table.is_active() {
                    table::grid_enter_down(this, window, cx);
                    return;
                }
                this.handle_enter(cx);
            }))
            .on_action(cx.listener(|this, _: &SoftBreak, _, cx| {
                if !this.editor.source && table::grid_insert_line_break(this, cx) {
                    return;
                }
                this.handle_soft_break(cx);
            }))
            .on_action(cx.listener(|this, _: &ExitCodeBlock, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_insert_row_below(this, window, cx);
                } else {
                    this.exit_code_block(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableDeleteRow, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_remove_row_shortcut(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableMoveRowUp, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_move_row_up(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableMoveRowDown, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_move_row_down(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableMoveColLeft, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_move_column_left(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableMoveColRight, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_move_column_right(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Tab, window, cx| {
                if !this.editor.source && this.table.is_active() {
                    table::grid_tab(this, false, window, cx);
                    return;
                }
                this.indent_list(false, cx);
            }))
            .on_action(cx.listener(|this, _: &BackTab, window, cx| {
                if !this.editor.source && this.table.is_active() {
                    table::grid_tab(this, true, window, cx);
                    return;
                }
                if !this.indent_code_block(true, cx) && !this.navigate_def_field(true, cx) {
                    this.indent_list(true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Bold, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Bold, cx)
            }))
            .on_action(cx.listener(|this, _: &Italic, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Italic, cx)
            }))
            .on_action(cx.listener(|this, _: &Underline, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Underline, cx)
            }))
            .on_action(cx.listener(|this, _: &InlineCode, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Code, cx)
            }))
            .on_action(cx.listener(|this, _: &Strike, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Strike, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertLink, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Link, cx)
            }))
            .on_action(cx.listener(|this, _: &ClearFormat, _, cx| {
                this.apply_format(pumice_core::FormatCmd::ClearFormat, cx)
            }))
            .on_action(cx.listener(|this, _: &Paragraph, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Paragraph, cx)
            }))
            .on_action(cx.listener(|this, _: &PromoteHeading, _, cx| {
                this.apply_format(pumice_core::FormatCmd::PromoteHeading, cx)
            }))
            .on_action(cx.listener(|this, _: &DemoteHeading, _, cx| {
                this.apply_format(pumice_core::FormatCmd::DemoteHeading, cx)
            }))
            .on_action(cx.listener(|this, _: &Quote, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Quote, cx)
            }))
            .on_action(cx.listener(|this, _: &OrderedList, _, cx| {
                this.apply_format(pumice_core::FormatCmd::OrderedList, cx)
            }))
            .on_action(cx.listener(|this, _: &UnorderedList, _, cx| {
                this.apply_format(pumice_core::FormatCmd::UnorderedList, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertTable, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Table, cx)
            }))
            .on_action(cx.listener(|this, _: &Heading1, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(1), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading2, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(2), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading3, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(3), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading4, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(4), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading5, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(5), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading6, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(6), cx)
            }))
            .on_action(cx.listener(|this, _: &CopyPlain, _, cx| this.copy_plain(cx)))
            .on_action(cx.listener(|this, _: &InsertMathBlock, _, cx| this.insert_math_block(None, cx)))
            .on_action(cx.listener(|this, _: &InsertCodeFence, window, cx| {
                this.insert_code_block(window, cx)
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.clipboard_copy(false, cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.clipboard_copy(true, cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.clipboard_paste(cx)))
            .on_action(
                cx.listener(|this, _: &Undo, window, cx| this.edit_history(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Redo, window, cx| this.edit_history(true, window, cx)),
            )
    }

    fn bind_editor_mouse(&self, el: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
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
                this.focus_scroll_suspended = false;
                let readonly = this.readonly;
                let focused = this.is_edit_focused(window);
                let frozen = if readonly || this.editor.composition.is_some() {
                    None
                } else {
                    let (doc, selection) = this.editor.view();
                    this.editor
                        .view_syntax()
                        .map(|syntax| {
                            frozen_at_press(
                                syntax,
                                doc,
                                selection,
                                focused,
                                this.effective_expand_simple_block(),
                            )
                        })
                };
                this.editor.frozen_inline = frozen;
                cx.emit(EditorEvent::Interacted);
                if !readonly {
                    this.editor.caret_on = true;
                }
                this.editor.expanded_inline = None;
                this.selected_picture = None;
                let mut offset = hit(&this.editor.layouts.borrow(), event.position, true);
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
                this.emoji_press = (!readonly
                    && !this.editor.source
                    && !event.modifiers.shift
                    && !event.modifiers.control
                    && !event.modifiers.platform)
                    .then(|| this.editor.layouts.borrow().values().find_map(|layout| layout.emoji_at(event.position)))
                    .flatten();
                if this.emoji_press.is_none()
                    && let Some(emoji_start) = this.emoji_edit
                {
                    let keep = offset.is_some_and(|at| {
                        this.editor
                            .view_syntax()
                            .and_then(|s| s.emojis.iter().find(|e| e.range.start == emoji_start))
                            .is_some_and(|e| e.range.start < at && at < e.range.end)
                    });
                    if !keep {
                        this.emoji_edit = None;
                    }
                }
                this.math_press = (!readonly
                    && !this.editor.source
                    && !event.modifiers.shift
                    && !event.modifiers.control
                    && !event.modifiers.platform)
                    .then(|| this.editor.layouts.borrow().values().find_map(|layout| layout.formula_at(event.position)))
                    .flatten();
                // 源码区内点击或拖选应保留公式编辑态；仅点击公式范围外才退出。
                let prev_math_edit = this.math_edit;
                let keep_math = if readonly || this.editor.source || this.math_press.is_some() {
                    None
                } else if let Some(current @ (kind, start)) = this.math_edit {
                    let inside = offset.is_some_and(|at| {
                        this.math_by_start(start).is_some_and(|formula| {
                            formula.kind == kind
                                && at >= formula.range.start
                                && at <= formula.range.end
                        })
                    });
                    inside.then_some(current)
                } else {
                    offset.and_then(|at| {
                        this.math_at(at).and_then(|formula| {
                            (at >= formula.range.start && at <= formula.range.end)
                                .then_some((formula.kind, formula.range.start))
                        })
                    })
                };
                this.math_edit = keep_math;
                let prev_math = prev_math_edit
                    .filter(|prev| keep_math != Some(*prev))
                    .filter(|(kind, _)| *kind == pumice_core::MathKind::Display)
                    .map(|(_, start)| start);
                let prev_diagram = (!this.editor.source)
                    .then(|| {
                        this.diagram_edit.take().or_else(|| {
                            this.mermaid_block_at(this.editor.selection.head)
                                .map(|b| b.range.start)
                        })
                    })
                    .flatten();
                let prev_html = (!this.editor.source)
                    .then(|| {
                        this.html_edit.take().or_else(|| {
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

                if let Some(offset) = offset.filter(|offset| *offset <= this.editor.doc.len()) {
                    let offset = this.editor.doc.floor_boundary(offset);
                    if !event.modifiers.shift {
                        this.editor.selection.anchor = offset;
                    }
                    this.editor.selection.head = offset;
                    if readonly {
                        let r = this.editor.selection.range();
                        this.preview_focus_range = Some(r);
                    } else {
                        this.normalize_live_caret();
                        this.sync_editing_guard_on_cursor_move(cx);
                    }
                } else if readonly {
                    this.preview_focus_range = None;
                }
                this.clear_composition(cx);
                this.editor.text_drag = TextDrag::Pressed(event.position);
                this.editor.focus.focus(window);
                if readonly {
                    cx.notify();
                    return;
                }
                if let Some(prev) = prev_math {
                    let active_math = this
                        .math_edit
                        .filter(|(kind, _)| *kind == pumice_core::MathKind::Display)
                        .map(|(_, start)| start);
                    let _ = prev;
                    this.sync_source_reveals_for(super::source_reveal::RevealKind::Math, active_math);
                }
                if let Some(prev) = prev_diagram {
                    let cur = (!this.editor.source)
                        .then(|| {
                            this.mermaid_block_at(this.editor.selection.head)
                                .map(|b| b.range.start)
                        })
                        .flatten();
                    if cur != Some(prev) {
                        this.sync_source_reveals_for(super::source_reveal::RevealKind::Mermaid, cur);
                    }
                }
                let cur_html = (!this.editor.source)
                    .then(|| {
                        this.html_block_at(this.editor.selection.head)
                            .map(|b| b.range.start)
                    })
                    .flatten();
                this.html_edit = cur_html;
                if prev_html != cur_html {
                    this.sync_source_reveals_for(super::source_reveal::RevealKind::Html, cur_html);
                }
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
            if this.html_drag.is_some() {
                if event.pressed_button.is_none() {
                    this.finish_html_drag(Some(event.position), window, cx);
                } else {
                    this.update_html_drag(event.position, cx);
                }
                return;
            }
            if event.pressed_button.is_none()
                && !matches!(this.editor.text_drag, TextDrag::Idle)
            {
                this.editor.text_drag = TextDrag::Idle;
                if this.editor.frozen_inline.take().is_some() {
                    cx.notify();
                }
            }
            if this
                .footnote_tip
                .as_ref()
                .is_some_and(|tip| tip.dragging)
            {
                if event.pressed_button.is_none() {
                    if let Some(tip) = this.footnote_tip.as_mut() {
                        tip.dragging = false;
                    }
                    cx.notify();
                } else if let Some(tip) = this.footnote_tip.as_mut()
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
                this.math_press = None;
                this.emoji_press = None;
                if !this.editor.source
                    && let Some(selected) = this.table.selected
                    && !this.table.is_multi_selection()
                    && let Some(span) = this.table.active_span.clone()
                {
                    if let Some(offset) = table::TableHost::cell_hit_offset(
                        this,
                        selected.start,
                        selected.head,
                        event.position,
                    ) {
                        let clamped = offset.clamp(span.start, span.end);
                        let (doc, _) = this.editor.view();
                        this.editor.selection.head = doc.floor_boundary(clamped);
                        this.editor.caret_on = true;
                        cx.notify();
                    }
                    return;
                }
                let anchor = this.editor.selection.anchor;
                let offset = table::hit_table_offset(this, event.position, anchor)
                    .or_else(|| hit(&this.editor.layouts.borrow(), event.position, true));
                if let Some(offset) = offset {
                    let (doc, _) = this.editor.view();
                    this.editor.selection.head = doc.floor_boundary(offset);
                    if this.readonly {
                        this.preview_focus_range = Some(this.editor.selection.range());
                    } else {
                        this.editor.caret_on = true;
                    }
                    cx.notify();
                }
            } else if event.pressed_button.is_none()
                && !this.editor.source
                && !this.overlay_blocked
            {
                let ctrl = event.modifiers.platform || event.modifiers.control;
                let hovered_url = this.is_hovering_link_def_url(event.position);
                if this.ctrl_down != ctrl || this.hovered_def_url != hovered_url {
                    this.ctrl_down = ctrl;
                    this.hovered_def_url = hovered_url;
                    cx.notify();
                }
                this.update_footnote_hover(event.position, window, cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &MouseUpEvent, window, cx| {
                this.finish_html_drag(Some(event.position), window, cx);
                this.editor.text_drag = TextDrag::Idle;
                this.table.dragging = false;
                if let Some(start) = this.math_press.take() {
                    this.open_math(start, window, cx);
                } else if let Some(range) = this.emoji_press.take() {
                    this.emoji_edit = Some(range.start);
                    this.editor.selection = emoji_click_selection(&range);
                    this.editor.caret_on = true;
                    this.editor.focus.focus(window);
                    cx.notify();
                }
                if this.editor.frozen_inline.take().is_some() {
                    cx.notify();
                }
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                this.finish_html_drag(None, window, cx);
                this.editor.text_drag = TextDrag::Idle;
                this.table.dragging = false;
                this.math_press = None;
                this.emoji_press = None;
                if this.editor.frozen_inline.take().is_some() {
                    cx.notify();
                }
            }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn editor_row(
        &self,
        row: usize,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let (doc, selection) = self.editor.view();
        if !self.editor.source
            && let Some(md) = self.editor.view_syntax()
        {
            let (_, r) = self.editor.view_rows().range(doc, row);
            let mut cursor = r.start;
            let mut flow = div().flex().flex_wrap().items_center().w(width);
            let mut mixed = false;
            let sel_range = selection.range();
            for pic in md.pictures[md.pictures.partition_point(|p| p.range.start < r.start)..]
                .iter()
                .take_while(|p| p.range.start < r.end)
                .filter(|p| !p.block && p.range.end <= r.end)
            {
                let editing_inline = (sel_range.is_empty()
                    && pic.range.start <= selection.head
                    && selection.head <= pic.range.end)
                    || (self.selected_picture == Some(pic.range.start)
                        && sel_range.start >= pic.range.start
                        && sel_range.end <= pic.range.end);
                if editing_inline {
                    continue;
                }
                mixed = true;
                if cursor < pic.range.start {
                    flow = flow.child(self.render_segment(
                        row,
                        width,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(cursor..pic.range.start),
                    ));
                }
                let frame = picture::append_picture_decorations(
                    self,
                    div().flex_shrink_0(),
                    pic.range.clone(),
                    &[],
                    width,
                    theme,
                    md,
                    entity,
                    true,
                    measure_only,
                    cx,
                );
                flow = flow.child(frame);
                cursor = pic.range.end;
            }
            if mixed {
                if cursor < r.end {
                    flow = flow.child(self.render_segment(
                        row,
                        width,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(cursor..r.end),
                    ));
                }
                return flow.into_any_element();
            }
        }
        self.render_segment(row, width, theme, entity, measure_only, window, cx, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_segment(
        &self,
        row: usize,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
        segment: Option<Range<usize>>,
    ) -> AnyElement {
        let (doc, selection) = self.editor.view();
        let rows = self.editor.view_rows();
        if row >= rows.count(doc) {
            return div().into_any_element();
        }
        let (line, mut span) = rows.range(doc, row);
        let segmented = segment.is_some();
        if let Some(range) = segment {
            span = range;
        }
        let start = span.start;
        let grid_end = if row == rows.first(line) {
            doc.line_start(line + 1)
        } else {
            span.end
        };
        if !measure_only {
            self.math_renderer.set_scale_factor(window.scale_factor());
        }
        if let Some(table_el) =
            table::grid_for_row(self, row, start..grid_end, width, entity, measure_only, window, cx)
        {
            return table_el;
        }

        let active = rows.row(doc, selection.head) == row
            && (!segmented || (span.start <= selection.head && selection.head <= span.end));
        let caret_on = !self.readonly && self.editor.caret_on;
        let mode = self.editor.mode();
        let syntax = self.editor.view_syntax();
        let syntax_live = (!mode.is_source()).then_some(syntax).flatten();
        let line_start = doc.line_start(line);

        if syntax_live.is_some()
            && layout::is_live_hidden_line(syntax_live, doc, line)
            && !(!self.readonly
                && active
                && selection.range().is_empty()
                && doc.is_blank_line(line))
            && !(!self.readonly && self.editing_empty_math_line(line))
        {
            return div().h_0().into_any_element();
        }

        let editor_focused = self.is_edit_focused(window);
        let line_end = doc.line_end(line);
        let code_meta = syntax.and_then(|s| {
            s.code_block_at(line_start)
                .or_else(|| s.code_block_at(line_end.saturating_sub(1).max(line_start)))
        });
        let (code_info, mut empty_placeholder) =
            self.build_code_row_info(row, line, line_start, syntax_live, editor_focused);
        if !empty_placeholder
            && let Some(md) = syntax_live
            && md.front_matter_body().is_some_and(|b| b.is_empty())
            && line > 0
            && md.front_matter_fence(line_start)
        {
            empty_placeholder = true;
        }
        if empty_placeholder {
            span = start..start;
        }

        let mut revealed = self.resolve_revealed_spans(
            line,
            start,
            line_start,
            &span,
            empty_placeholder,
            syntax_live,
            editor_focused,
        );
        let picture_edit = syntax_live.and_then(|m| {
            let selection_range = selection.range();
            let idx = m.pictures.partition_point(|p| p.range.start < start);
            m.pictures[idx..]
                .iter()
                .take_while(|p| p.range.start < span.end)
                .find(|p| {
                    p.block
                        && ((editor_focused && active && selection_range.is_empty())
                            || (self.selected_picture == Some(p.range.start)
                                && selection_range.start >= p.range.start
                                && selection_range.end <= p.range.end))
                })
        });
        if let Some(p) = picture_edit {
            revealed.push(p.range.clone());
        }
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);

        let mut heading = None;
        let mut rule = false;
        if let Some(syntax) = syntax_live {
            for style in syntax.styles_in(span.clone()) {
                match style.style {
                    MarkdownStyle::Heading(level) => heading = Some(level),
                    MarkdownStyle::Rule if !revealed.contains(&style.range) => rule = true,
                    _ => {}
                }
            }
        }

        let line_text = doc.slice(line_start..line_end);
        let item_depth = syntax_live.map_or(0, |s| s.item_depth_on_line(line_start, &line_text));
        let line_task = syntax_live.and_then(|s| {
            let index = s.tasks.partition_point(|task| task.range.end <= line_start);
            s.tasks.get(index).filter(|task| task.range.start < line_end)
        });
        let task = line_task.filter(|t| t.range.start >= start && t.range.start < span.end);
        let task_info = task.map(|task| {
            let bullet_start = syntax
                .into_iter()
                .flat_map(|s| s.styles_in(start..task.range.start))
                .find_map(|s| matches!(s.style, MarkdownStyle::Bullet).then_some(s.range.start));
            let prefix_start = bullet_start.unwrap_or(task.range.start);
            let trailing_space = !empty_placeholder
                && task.range.end < span.end
                && doc
                    .slice(task.range.end..(task.range.end + 1).min(span.end))
                    .chars()
                    .next()
                    .is_some_and(|ch| ch == ' ' || ch == '\t');
            let content_start = task.range.end + usize::from(trailing_space);
            (
                bullet_start,
                prefix_start,
                content_start,
                task.range.clone(),
                task.checked,
            )
        });

        let checkbox = task_info.is_some();
        let task_hide = if checkbox {
            task_info
                .as_ref()
                .map(|(_, prefix_start, content_start, _, _)| *prefix_start..*content_start)
        } else {
            None
        };
        let task_strike_from = line_task.filter(|t| t.checked).map(|_| {
            task_info
                .as_ref()
                .map_or(start, |(_, _, content_start, _, _)| *content_start)
        });

        let item_mark = syntax_live
            .and_then(|s| s.item_mark_on_line(line_start, &line_text))
            .filter(|mark| mark.marker.start >= start && mark.marker.start < span.end);
        let alert_line = (!segmented)
            .then(|| {
                syntax_live
                    .and_then(|s| s.alert_on_line(line_start, line_end))
                    .filter(|a| a.tag.start >= start && a.tag.end <= span.end)
            })
            .flatten();
        let slot = if checkbox || item_mark.is_none() {
            0.
        } else {
            self.scale.list_slot_w()
        };
        let indent = px(item_depth as f32 * self.scale.list_indent())
            .min((width - px(80.)).max(px(0.)));
        let gutter_w = if mode.is_source() {
            px(layout::source_gutter_width(doc.line_count()))
        } else {
            code_info.as_ref().map_or(px(0.), |info| info.gutter_w)
        };
        let code_pad_l = if code_info.is_some() && gutter_w == px(0.) {
            px(14.)
        } else {
            px(0.)
        };
        let no_wrap_code = code_info.is_some() && !self.markdown_settings.code_line_wrapping;
        let text_width = (width - indent - gutter_w - code_pad_l).max(px(1.));
        let mut shape_width = if no_wrap_code {
            px(100_000.)
        } else if alert_line.is_some() {
            (text_width - px(96. * self.scale.text_scale)).max(px(40.))
        } else {
            text_width
        };

        let last_row_of_line = row == rows.first(line + 1).saturating_sub(1);
        let first_row_of_line = row == rows.first(line);
        let gap_before = if mode.is_source() && first_row_of_line {
            let block_metrics = self.scale.block_metrics();
            layout::collapsed_gap_before_with(syntax_live, doc, line, &block_metrics)
        } else {
            0.
        };
        let (pad_top, pad_bottom) = code_row_padding(code_info.as_ref());

        let current = self.editor.current_hit();
        let in_code = code_info.is_some() || (mode.is_source() && code_meta.is_some());
        let list_indent_hide = (!in_code && !empty_placeholder)
            .then(|| syntax_live.and_then(|s| s.list_indent_hide_range(line_start, &line_text)))
            .flatten()
            .filter(|hide| hide.start >= start && hide.end <= span.end);
        let first_line_indent = if !mode.is_source()
            && self.markdown_settings.indent_first_line
            && !in_code
            && !segmented
            && heading.is_none()
            && item_depth == 0
            && item_mark.is_none()
            && !checkbox
            && alert_line.is_none()
            && !rule
            && !empty_placeholder
            && first_row_of_line
            && !line_text.trim().is_empty()
            && !line_text.trim().eq_ignore_ascii_case("[toc]")
            && syntax_live.is_some_and(|s| {
                s.quote_depth(line_start) == 0
                    && !s.is_block_picture_line(line_start, line_end)
                    && s.link_def_on_line(line_start, line_end).is_none()
                    && s.footnote_def_at(line_start).is_none()
                    && !s.in_footnote_def_block(line_start)
                    && s.blocks_at_line(line)
                        .next()
                        .is_some_and(|b| b.kind == pumice_core::BlockKind::Paragraph && b.first_line == line)
            }) {
            px(2.0 * self.scale.body_size())
        } else {
            px(0.)
        };
        let collapse_ws = !mode.is_source() && !in_code && self.markdown_settings.ignore_line_break;
        let show_br = !mode.is_source() && self.markdown_settings.show_br_tags;
        let active_caret = (editor_focused
            && selection.range().is_empty()
            && span.start <= selection.head
            && selection.head <= span.end)
            .then_some(selection.head);
        let proj_opts = ProjectionOptions {
            show_br_tags: show_br,
            collapse_whitespace: collapse_ws,
            merge_soft_breaks: false,
            first_line_indent,
            active_caret,
        };
        let mut math_images = Vec::new();
        let mut math_previews: Vec<InlineMathPreview> = Vec::new();
        if syntax_live.is_some()
            && (self.markdown_options.inline_math || self.markdown_options.latex_delimiters)
            && editor_focused
            && let Some(empty) = self.empty_inline_math()
            && span.start <= empty.start && empty.end <= span.end
        {
            math_previews.push(InlineMathPreview {
                offset: empty.start,
                image: None,
                error: None,
                hint: Some("空行内公式"),
            });
        }
        if let Some(md) = syntax_live {
            let em = heading.map_or(px(self.scale.body_size()), |level| {
                px(self.scale.heading(level).0)
            });
            let start_ix = md.math.partition_point(|formula| formula.range.start < span.start);
            for formula in md.math[start_ix..].iter()
                .take_while(|formula| formula.range.start < span.end)
                .filter(|formula| formula.kind == pumice_core::MathKind::Inline && formula.range.end <= span.end)
            {
                let editing = self.editing_math(formula, editor_focused);
                let (key, result) = self.fetch_inline_math(formula, em, theme.dark, !measure_only, editing);
                let offset = formula.range.start;
                if !editing {
                    match result {
                        Some(Ok(image)) => math_images.push((formula.range.clone(), image)),
                        Some(Err(message)) => math_previews.push(InlineMathPreview {
                            offset,
                            image: None,
                            error: Some(message),
                            hint: None,
                        }),
                        None => {}
                    }
                    continue;
                }
                if math_previews.iter().any(|preview| preview.offset == offset) {
                    continue;
                }
                if key.tex.trim().is_empty() {
                    if !measure_only {
                        self.math_previews.borrow_mut().remove(&offset);
                    }
                    math_previews.push(InlineMathPreview {
                        offset,
                        image: None,
                        error: None,
                        hint: Some("空行内公式"),
                    });
                    continue;
                }
                let (mut last_good, mut error) =
                    self.math_preview_state(offset, &key, result.as_ref(), measure_only);
                if let Some(Ok(image)) = &result {
                    last_good = Some(image.clone());
                    error = None;
                }
                if last_good.is_some() || error.is_some() {
                    math_previews.push(InlineMathPreview {
                        offset,
                        image: last_good,
                        error,
                        hint: None,
                    });
                }
            }
        }
        let row_hash = {
            let mut hasher = DefaultHasher::new();
            for span_r in revealed
                .iter()
                .filter(|r| r.start < span.end && r.end > span.start)
            {
                span_r.start.hash(&mut hasher);
                span_r.end.hash(&mut hasher);
            }
            0xffu8.hash(&mut hasher);
            for hit in hits_in_row(&self.editor.hits, span.clone()) {
                hit.start.hash(&mut hasher);
                hit.end.hash(&mut hasher);
                (current.as_ref() == Some(hit)).hash(&mut hasher);
            }
            for (range, image) in &math_images {
                range.hash(&mut hasher);
                image.image.id.hash(&mut hasher);
            }
            empty_placeholder.hash(&mut hasher);
            task_hide.as_ref().map(|r| (r.start, r.end)).hash(&mut hasher);
            list_indent_hide
                .as_ref()
                .map(|r| (r.start, r.end))
                .hash(&mut hasher);
            task_strike_from.hash(&mut hasher);
            show_br.hash(&mut hasher);
            collapse_ws.hash(&mut hasher);
            f32::from(first_line_indent).to_bits().hash(&mut hasher);
            no_wrap_code.hash(&mut hasher);
            if collapse_ws {
                active_caret.hash(&mut hasher);
            }
            hasher.finish()
        };

        let mut shape_key = ShapeKey {
            revision: doc.revision(),
            generation: self.editor.generation,
            parsed_revision: self.editor.parsed_revision,
            parsed_generation: self.editor.parsed_generation,
            width: f32::from(shape_width).to_bits(),
            text_scale_bits: self.scale.text_scale.to_bits(),
            end: span.end,
            row_hash,
            source: mode.is_source(),
            in_code,
            segmented,
            composing: self.editor.composition.is_some(),
            dark: theme.dark,
        };

        let cached = (!segmented && !shape_key.composing)
            .then(|| {
                self.editor
                    .shapes
                    .borrow()
                    .get(&start)
                    .filter(|entry| entry.key == shape_key)
                    .cloned()
            })
            .flatten();

        let (shape_entry, width) = if let Some(entry) = cached {
            (entry, width)
        } else {
            let raw = if empty_placeholder {
                String::new()
            } else {
                doc.slice(span.clone())
            };
            let row_hits: Vec<Range<usize>> = hits_in_row(&self.editor.hits, span.clone())
                .cloned()
                .collect();
            let code_tokens = if in_code && !raw.is_empty() {
                self.extract_code_tokens(
                    code_meta,
                    syntax_live.and_then(|_| self.html_source_at_line(line, editor_focused)),
                    line,
                    line_start,
                    start,
                    raw.len(),
                )
            } else {
                Vec::new()
            };
            let mut projection = Projection::new_with_options(
                raw.as_str(),
                start,
                syntax,
                &revealed,
                marked,
                mode,
                in_code,
                &code_tokens,
                task_hide.as_ref(),
                list_indent_hide.as_ref(),
                task_strike_from,
                &theme,
                self.scale,
                &row_hits,
                current.as_ref(),
                proj_opts,
            );
            for (range, image) in math_images {
                let display = projection.display_index(range.start)..projection.display_index(range.end);
                if !display.is_empty() {
                    projection.attach_formula(display, image);
                }
            }
            let final_width = if segmented {
                let mut natural = if projection.needs_rich_layout() {
                    shape_rich_row(&projection, px(100_000.), window)
                        .iter()
                        .flat_map(|sub| sub.chunks.iter())
                        .map(|c| c.x_end)
                        .max()
                        .unwrap_or(px(0.))
                } else {
                    shape_unwrapped_line(
                        window.text_system(),
                        projection.display.clone(),
                        projection.font_size,
                        &projection.runs,
                    )
                    .width()
                };
                if !projection.code_spans().is_empty()
                    || !projection.key_spans.is_empty()
                    || !projection.footnote_spans.is_empty()
                    || !projection.bg_pill_spans().is_empty()
                {
                    natural += px(8.);
                }
                shape_width = shape_width.min(natural.ceil().max(px(1.)));
                shape_key.width = f32::from(shape_width).to_bits();
                shape_width + indent + gutter_w
            } else {
                width
            };
            let entry = self.shape_or_cached_row(start, shape_key, shape_width, projection, window);
            (entry, final_width)
        };

        let block_picture_line = syntax_live
            .is_some_and(|s| s.is_block_picture_line(line_start, doc.line_end(line)))
            && picture_edit.is_none();
        let line_height = shape_entry.projection.line_height;
        let font_size = shape_entry.projection.font_size;
        let height = if block_picture_line {
            px(0.)
        } else {
            shape_entry.layout.height(line_height)
        };

        let (code_scroll_x, code_inner_w, code_max_scroll) = if no_wrap_code
            && let Some(info) = &code_info
        {
            let vp_w = f32::from(text_width).max(1.0);
            let row_natural = f32::from(shape_entry.layout.max_line_width()) + 20.0;
            let block_start = info.block_start;
            let content_w = {
                let mut map = self.code_content_w.borrow_mut();
                let cur = map.entry(block_start).or_insert(vp_w);
                if row_natural > *cur {
                    *cur = row_natural;
                }
                (*cur).max(vp_w)
            };
            self.code_viewport_w.borrow_mut().insert(block_start, vp_w);
            let max_scroll = (content_w - vp_w).max(0.0);
            let mut sx = self
                .code_scroll_x
                .borrow()
                .get(&block_start)
                .copied()
                .unwrap_or(0.0)
                .clamp(0.0, max_scroll);
            if !self.readonly
                && editor_focused
                && active
                && selection.range().is_empty()
                && !measure_only
            {
                let probe = Geometry {
                    bounds: Bounds::new(point(px(0.), px(0.)), size(px(content_w), height)),
                    shape: shape_entry.clone(),
                    line_height,
                    selection: theme.states.sel,
                };
                if let Some(caret_pt) = probe.position(selection.head) {
                    let cx_pos = f32::from(caret_pt.x);
                    if cx_pos < sx + 12.0 {
                        sx = (cx_pos - 24.0).clamp(0.0, max_scroll);
                    } else if cx_pos > sx + vp_w - 24.0 {
                        sx = (cx_pos - vp_w + 36.0).clamp(0.0, max_scroll);
                    }
                    self.code_scroll_x.borrow_mut().insert(block_start, sx);
                }
            }
            (sx, px(content_w), max_scroll)
        } else {
            (0.0, text_width, 0.0)
        };

        let bullet_top_offset = match &shape_entry.layout {
            RowLayout::Rich(sublines) => sublines.first().map_or(px(0.), |sub| sub.extra_top),
            RowLayout::Wrapped(_) => px(0.),
        };
        let text_el = render_text_layer(&shape_entry, line_height);
        let preview_shape = shape_entry.clone();
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let readonly = self.readonly;
        let setext_line = syntax_live.is_some_and(|s| s.setext_underline(line_start));
        let heading_underline =
            should_draw_heading_underline(heading, last_row_of_line, setext_line);
        let caret_pos = Rc::new(Cell::new(None));
        let caret_pos_writer = caret_pos.clone();

        let bg_canvas = canvas(
            move |bounds, _, _| Geometry {
                bounds,
                shape: shape_entry,
                line_height,
                selection: theme.states.sel,
            },
            move |bounds, geometry, window, _| {
                if !readonly && mode.is_source() && active && focus.is_focused(window) {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() - gutter_w, bounds.top()),
                            size(bounds.size.width + gutter_w, bounds.size.height),
                        ),
                        theme.states.hover,
                    ));
                }
                geometry.paint_code_pills(&theme, window);
                geometry.paint_bg_spans(window);
                if focus.is_focused(window) {
                    geometry.paint_selection(selection, window);
                }
                if rule {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.top() + line_height * 0.5),
                            size(bounds.size.width, px(2.)),
                        ),
                        theme.borders.rule,
                    ));
                }
                if heading_underline {
                    let color = if heading == Some(1) {
                        theme.borders.heading_rule
                    } else {
                        theme.borders.rule
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.bottom() - px(1.)),
                            size(bounds.size.width, px(1.)),
                        ),
                        color,
                    ));
                }
                if !readonly
                    && active
                    && !block_picture_line
                    && caret_on
                    && selection.range().is_empty()
                    && focus.is_focused(window)
                {
                    caret_pos_writer.set(geometry.position(selection.head));
                }
                layouts
                    .borrow_mut()
                    .insert(geometry.projection().source_start, geometry);
            },
        )
        .absolute()
        .inset_0();

        let caret_canvas = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                if let Some(caret) = caret_pos.get() {
                    window.paint_quad(fill(
                        crate::ui::caret::caret_bounds(
                            caret.x,
                            caret.y,
                            font_size,
                            line_height,
                            window.scale_factor(),
                        ),
                        theme.accent.primary,
                    ));
                }
            },
        )
        .absolute()
        .inset_0();

        let bullet = (slot > 0.).then(|| {
            render_list_bullet(
                item_mark,
                item_depth,
                slot,
                line_height,
                font_size,
                bullet_top_offset,
                theme,
            )
        });

        let alert_badge = alert_line.map(|alert| {
            let expanded = revealed.contains(&alert.tag);
            let (label, icon_path, color_ix) = alert_meta(alert.kind);
            let alert_color = theme.markdown.alerts[color_ix];
            let badge_font = px(self.scale.body_size() * 0.9);
            let icon_size = 14.4 * self.scale.text_scale;
            let owner = entity.clone();
            let tag_end = alert.tag.end;
            div()
                .id(("alert-badge", alert.tag.start))
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(6. * self.scale.text_scale))
                .pr(px(if expanded { 7. * self.scale.text_scale } else { 0. }))
                .h(line_height)
                .cursor_text()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    owner.update(cx, |this, cx| {
                        this.focus_scroll_suspended = false;
                        if this.readonly {
                            this.preview_focus_range = Some(tag_end..tag_end);
                            cx.notify();
                            return;
                        }
                        this.clear_composition(cx);
                        this.editor.selection = pumice_core::Selection::caret(tag_end);
                        this.editor.caret_on = true;
                        this.editor.focus.focus(window);
                        cx.notify();
                    });
                })
                .child(icons::icon(icon_path, icon_size, alert_color))
                .child(
                    div()
                        .text_size(badge_font)
                        .line_height(line_height)
                        .font_weight(FontWeight::BOLD)
                        .text_color(alert_color)
                        .child(label),
                )
        });

        let mut footnote_placeholder: Option<(Point<Pixels>, SharedString)> = None;
        let mut footnote_returns: Option<(Point<Pixels>, Vec<usize>)> = None;
        let mut extra_footnote_h = px(0.);
        if !mode.is_source()
            && !empty_placeholder
            && let Some(def) = syntax_live.and_then(|s| s.footnote_def_at(start))
        {
            let fn_geo = Geometry {
                bounds: Bounds::new(point(px(0.), px(0.)), size(text_width, height)),
                shape: preview_shape.clone(),
                line_height,
                selection: theme.states.sel,
            };
            if def.content.is_empty()
                && self.editor.composition.is_none()
                && span.start <= def.content.start
                && def.content.start <= span.end
            {
                let pos = fn_geo
                    .position(def.content.start)
                    .unwrap_or_else(|| point(px(0.), (height - line_height).max(px(0.))));
                footnote_placeholder = Some((pos, "输入脚注描述".into()));
            }
            if span.start <= def.range.end
                && def.range.end <= span.end
                && let Some(syntax) = syntax_live
                && !syntax.footnote_def_has_continuation(&def.range)
            {
                let refs: Vec<usize> = syntax
                    .footnote_refs_for(&def.key)
                    .map(|r| r.range.start)
                    .collect();
                if !refs.is_empty() {
                    let end_pt = fn_geo
                        .position(span.end)
                        .unwrap_or_else(|| point(px(0.), (height - line_height).max(px(0.))));
                    let placeholder_reserve = if footnote_placeholder.is_some() {
                        92.0 * self.scale.text_scale
                    } else {
                        6.0 * self.scale.text_scale
                    };
                    let returns_w = refs.len() as f32 * 18.0 * self.scale.text_scale;
                    let same_line_x = f32::from(end_pt.x) + placeholder_reserve;
                    let pos = if same_line_x + returns_w <= f32::from(text_width) {
                        point(px(same_line_x), end_pt.y)
                    } else {
                        extra_footnote_h = line_height;
                        point(px(0.), end_pt.y + line_height)
                    };
                    footnote_returns = Some((pos, refs));
                }
            }
        }

        let inner = div()
            .id(("row", span.start))
            .relative()
            .when(alert_badge.is_none() && !no_wrap_code, |el| el.w(text_width))
            .when(no_wrap_code, |el| {
                el.w(code_inner_w).ml(px(-code_scroll_x))
            })
            .when(alert_badge.is_some(), |el| el.flex_1().min_w(px(1.)))
            .h(height + extra_footnote_h)
            .text_size(font_size)
            .line_height(line_height)
            .child(bg_canvas)
            .child(text_el)
            .when_some(bullet, |el, b| el.child(b))
            .when_some(footnote_placeholder, |el, (pos, label)| {
                el.child(
                    div()
                        .absolute()
                        .left(pos.x + px(4. * self.scale.text_scale))
                        .top(pos.y)
                        .h(line_height)
                        .flex()
                        .items_center()
                        .text_size(font_size)
                        .line_height(line_height)
                        .text_color(theme.text.muted)
                        .child(label),
                )
            })
            .when_some(footnote_returns, |el, (pos, refs)| {
                let mut row_el = div()
                    .absolute()
                    .left(pos.x)
                    .top(pos.y)
                    .h(line_height)
                    .flex()
                    .items_center()
                    .gap(px(4. * self.scale.text_scale));
                for (idx, target) in refs.into_iter().enumerate() {
                    let owner = entity.clone();
                    row_el = row_el.child(
                        div()
                            .id(SharedString::from(format!("fn-ret-{}-{idx}", span.start)))
                            .font_family(theme.mono())
                            .text_size(font_size)
                            .line_height(line_height)
                            .text_color(theme.accent.primary)
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, win, cx| {
                                owner.update(cx, |ed, cx| ed.jump(target, win, cx));
                            })
                            .child("↩"),
                    );
                }
                el.child(row_el)
            })
            .child(caret_canvas);

        let stack = if let Some(info) = code_info {
            self.render_code_card_row(
                row,
                info,
                inner,
                gutter_w,
                code_pad_l,
                text_width,
                no_wrap_code,
                code_scroll_x,
                code_max_scroll,
                f32::from(code_inner_w),
                line_height,
                pad_top,
                pad_bottom,
                theme,
                entity,
                cx,
            )
        } else if mode.is_source() {
            let number = (row == rows.first(line)).then_some(line + 1);
            render_source_row(number, gutter_w, line_height, pad_top, pad_bottom, inner, theme)
        } else {
            let task_box = task_info.and_then(|(_, _, _, task_range, checked)| {
                self.render_task_checkbox(task_range, checked, pad_top, line_height, theme, entity)
            });
            let row_body = if let Some(badge) = alert_badge {
                div()
                    .flex()
                    .items_center()
                    .w(text_width)
                    .child(badge)
                    .child(inner)
                    .into_any_element()
            } else {
                inner.into_any_element()
            };
            div()
                .relative()
                .w(text_width)
                .pt(pad_top)
                .pb(pad_bottom)
                .when_some(task_box, |el, bx| el.child(bx))
                .child(row_body)
                .into_any_element()
        };

        let line_row = div()
            .flex()
            .w(width)
            .child(div().w(indent).flex_shrink_0())
            .child(stack);
        let top_pad = if mode.is_source() && row == 0 && !segmented {
            self.typewriter_padding(self.cached_viewport_h.get()).0 + gap_before
        } else {
            gap_before
        };
        let mut content = div()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .when(top_pad > 0., |el| el.pt(px(top_pad)))
            .child(line_row);
        if !segmented && let Some(syntax) = syntax_live {
            content = picture::append_picture_decorations(
                self,
                content,
                span.clone(),
                &revealed,
                width,
                theme,
                syntax,
                entity,
                false,
                measure_only,
                cx,
            );
        }

        if !math_previews.is_empty()
            || (self.emoji_suggest.is_open()
                && self
                    .emoji_suggest
                    .active_colon
                    .is_some_and(|c| span.start <= c && c <= span.end))
            || (self.fence_suggest.is_open()
                && span.start <= self.fence_suggest.anchor_offset
                && self.fence_suggest.anchor_offset <= span.end)
            || syntax_live.is_some_and(|s| {
                !self.emoji_suggest.is_open()
                    && editor_focused
                    && {
                        let idx = s.emojis.partition_point(|e| e.range.start < span.start);
                        s.emojis[idx..]
                            .iter()
                            .take_while(|e| e.range.start < span.end)
                            .any(|e| e.range.end <= span.end && revealed.contains(&e.range))
                    }
            })
        {
            let preview_geometry = Geometry {
                bounds: Bounds::new(point(px(0.), px(0.)), size(text_width, height)),
                shape: preview_shape,
                line_height,
                selection: theme.states.sel,
            };
            let content_w = f32::from(width);
            let fit_w = (width - px(18.)).max(px(1.));
            for preview_item in math_previews {
                use super::math_edit::{math_message, preview_image};
                let InlineMathPreview {
                    offset,
                    image,
                    error,
                    hint,
                } = preview_item;
                let mut inner = div().flex().flex_col().items_center().gap(px(4.));
                let mut image_box_w = None;
                if let Some(image) = image {
                    let img_w = f32::from(image.width)
                        * (f32::from(fit_w) / f32::from(image.width)).min(1.0);
                    image_box_w = Some(img_w + 18.0);
                    inner = inner.child(preview_image(image, fit_w, true));
                }
                if let Some(error) = error {
                    inner = inner.child(math_message(error, theme, true));
                }
                if let Some(hint) = hint {
                    inner = inner.child(math_message(hint, theme, false));
                }
                // 浮层位于对应行内公式正下方：左边缘对齐公式起点，超出内容右边界时向左收拢。
                let formula_x = preview_geometry
                    .local_x_for_source(offset)
                    .unwrap_or(px(0.));
                let base_left = f32::from(indent) + f32::from(formula_x);
                let left = match image_box_w {
                    Some(box_w) => base_left.min((content_w - box_w).max(0.0)).max(0.0),
                    None => base_left.min((content_w - 120.0).max(0.0)).max(0.0),
                };
                let max_w = (content_w - left).max(80.0);
                let preview = div().id(("inline-math-preview", offset)).occlude()
                    .bg(theme.surfaces.panel_bg).border_1().border_color(theme.borders.strong)
                    .rounded(px(4.)).px(px(8.)).py(px(4.)).max_w(px(max_w)).child(inner);
                content = content.relative().child(div().absolute().top(height + pad_top)
                    .left(px(left)).child(deferred(preview).with_priority(1)));
            }
            if self.emoji_suggest.is_open()
                && let Some(colon) = self.emoji_suggest.active_colon
                && span.start <= colon
                && colon <= span.end
            {
                let colon_x = preview_geometry
                    .local_x_for_source(colon)
                    .unwrap_or(px(0.));
                let popover_w = emoji_suggest::emoji_popover_width(&self.emoji_suggest.items);
                let base_left = f32::from(indent) + f32::from(colon_x);
                let left = base_left.min((content_w - popover_w).max(0.0)).max(0.0);
                content = content.relative().child(self.render_emoji_suggest_popover(
                    colon,
                    &self.emoji_suggest.items,
                    self.emoji_suggest.selected,
                    left,
                    pad_top,
                    height,
                    theme,
                    entity,
                ));
            } else if self.fence_suggest.is_open()
                && span.start <= self.fence_suggest.anchor_offset
                && self.fence_suggest.anchor_offset <= span.end
            {
                let anchor = self.fence_suggest.anchor_offset;
                let anchor_x = preview_geometry
                    .local_x_for_source(anchor)
                    .unwrap_or(px(0.));
                let base_left = f32::from(indent) + f32::from(anchor_x);
                let left = base_left.min((content_w - 200.0).max(0.0)).max(0.0);
                content = content.relative().child(self.render_fence_suggest_popover(
                    anchor,
                    &self.fence_suggest.items,
                    self.fence_suggest.selected,
                    left,
                    height + pad_top + px(2.0),
                    theme,
                    entity,
                ));
            } else if editor_focused
                && let Some(syntax) = syntax_live
            {
                let doc_ref = &self.editor.doc;
                for emoji in syntax
                    .emojis
                    .iter()
                    .filter(|e| e.range.start >= span.start && e.range.end <= span.end && revealed.contains(&e.range))
                {
                    let emoji_x = preview_geometry
                        .local_x_for_source(emoji.range.start)
                        .unwrap_or(px(0.));
                    let base_left = f32::from(indent) + f32::from(emoji_x);
                    let left = base_left.min((content_w - 140.0).max(0.0)).max(0.0);
                    let code = doc_ref.slice(emoji.range.clone());
                    content = content.relative().child(Self::render_inline_emoji_preview(
                        emoji.range.start,
                        emoji.glyph,
                        &code,
                        left,
                        height + pad_top + px(2.0),
                        content_w,
                        theme,
                    ));
                }
            }
        }
        self.attach_link_tooltip(content, start, span, syntax_live, entity)
    }

    /// 实时模式「忽略连续空格与单个换行」：将多行普通正文段落合并为单一流式 `Projection` 排版，
    /// 保留硬换行与 `<br/>` 折行、首行缩进、行内公式、选区与光标定位。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn editor_merged_paragraph(
        &self,
        first_line: usize,
        last_line: usize,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let _ = cx;
        let (doc, selection) = self.editor.view();
        let start = doc.line_start(first_line);
        let end = doc.line_end(last_line);
        let span = start..end;
        let editor_focused = self.is_edit_focused(window);
        let active = selection.head >= start && selection.head <= end;
        let caret_on = self.editor.caret_on;
        let syntax_live = self.editor.view_syntax();
        let revealed = self.resolve_revealed_spans(
            first_line,
            start,
            start,
            &span,
            false,
            syntax_live,
            editor_focused,
        );
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        let first_line_text = doc.slice(start..doc.line_end(first_line));
        let first_line_indent = if self.markdown_settings.indent_first_line
            && !first_line_text.trim().is_empty()
            && !first_line_text.trim().eq_ignore_ascii_case("[toc]")
            && syntax_live.is_some_and(|s| {
                s.quote_depth(start) == 0
                    && s.item_depth_on_line(start, &first_line_text) == 0
                    && s.link_def_on_line(start, end).is_none()
                    && s.footnote_def_at(start).is_none()
                    && !s.in_footnote_def_block(start)
            }) {
            px(2.0 * self.scale.body_size())
        } else {
            px(0.)
        };
        let show_br = self.markdown_settings.show_br_tags;
        let active_caret = (editor_focused
            && selection.range().is_empty()
            && start <= selection.head
            && selection.head <= end)
            .then_some(selection.head);
        let proj_opts = ProjectionOptions {
            show_br_tags: show_br,
            collapse_whitespace: true,
            merge_soft_breaks: true,
            first_line_indent,
            active_caret,
        };
        let current = self.editor.current_hit();
        let mut math_images = Vec::new();
        if let Some(md) = syntax_live {
            let em = px(self.scale.body_size());
            let start_ix = md.math.partition_point(|f| f.range.start < span.start);
            for formula in md.math[start_ix..]
                .iter()
                .take_while(|f| f.range.start < span.end)
                .filter(|f| f.kind == pumice_core::MathKind::Inline && f.range.end <= span.end)
            {
                let editing = self.editing_math(formula, editor_focused);
                let (_, result) =
                    self.fetch_inline_math(formula, em, theme.dark, !measure_only, editing);
                if !editing
                    && let Some(Ok(image)) = result
                {
                    math_images.push((formula.range.clone(), image));
                }
            }
        }
        let row_hash = {
            let mut hasher = DefaultHasher::new();
            0x7fu8.hash(&mut hasher);
            for span_r in revealed
                .iter()
                .filter(|r| r.start < span.end && r.end > span.start)
            {
                span_r.start.hash(&mut hasher);
                span_r.end.hash(&mut hasher);
            }
            for hit in hits_in_row(&self.editor.hits, span.clone()) {
                hit.start.hash(&mut hasher);
                hit.end.hash(&mut hasher);
                (current.as_ref() == Some(hit)).hash(&mut hasher);
            }
            for (range, image) in &math_images {
                range.hash(&mut hasher);
                image.image.id.hash(&mut hasher);
            }
            show_br.hash(&mut hasher);
            f32::from(first_line_indent).to_bits().hash(&mut hasher);
            active_caret.hash(&mut hasher);
            hasher.finish()
        };
        let shape_key = ShapeKey {
            revision: doc.revision(),
            generation: self.editor.generation,
            parsed_revision: self.editor.parsed_revision,
            parsed_generation: self.editor.parsed_generation,
            width: f32::from(width).to_bits(),
            text_scale_bits: self.scale.text_scale.to_bits(),
            end: span.end,
            row_hash,
            source: false,
            in_code: false,
            segmented: false,
            composing: self.editor.composition.is_some(),
            dark: theme.dark,
        };
        let cached = (!shape_key.composing)
            .then(|| {
                self.editor
                    .shapes
                    .borrow()
                    .get(&start)
                    .filter(|entry| entry.key == shape_key)
                    .cloned()
            })
            .flatten();
        let shape_entry = if let Some(entry) = cached {
            entry
        } else {
            let raw = doc.slice(span.clone());
            let row_hits: Vec<Range<usize>> = hits_in_row(&self.editor.hits, span.clone())
                .cloned()
                .collect();
            let mut projection = Projection::new_with_options(
                raw.as_str(),
                start,
                syntax_live,
                &revealed,
                marked,
                super::layout::RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                self.scale,
                &row_hits,
                current.as_ref(),
                proj_opts,
            );
            for (range, image) in math_images {
                let display =
                    projection.display_index(range.start)..projection.display_index(range.end);
                if !display.is_empty() {
                    projection.attach_formula(display, image);
                }
            }
            self.shape_or_cached_row(start, shape_key, width, projection, window)
        };
        let line_height = shape_entry.projection.line_height;
        let font_size = shape_entry.projection.font_size;
        let height = shape_entry.layout.height(line_height);
        let text_el = render_text_layer(&shape_entry, line_height);
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let readonly = self.readonly;
        let caret_pos = Rc::new(Cell::new(None));
        let caret_pos_writer = caret_pos.clone();

        let bg_canvas = canvas(
            move |bounds, _, _| Geometry {
                bounds,
                shape: shape_entry,
                line_height,
                selection: theme.states.sel,
            },
            move |_, geometry, window, _| {
                geometry.paint_code_pills(&theme, window);
                geometry.paint_bg_spans(window);
                if focus.is_focused(window) {
                    geometry.paint_selection(selection, window);
                }
                if !readonly
                    && active
                    && caret_on
                    && selection.range().is_empty()
                    && focus.is_focused(window)
                {
                    caret_pos_writer.set(geometry.position(selection.head));
                }
                layouts
                    .borrow_mut()
                    .insert(geometry.projection().source_start, geometry);
            },
        )
        .absolute()
        .inset_0();

        let caret_canvas = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                if let Some(caret) = caret_pos.get() {
                    window.paint_quad(fill(
                        crate::ui::caret::caret_bounds(
                            caret.x,
                            caret.y,
                            font_size,
                            line_height,
                            window.scale_factor(),
                        ),
                        theme.accent.primary,
                    ));
                }
            },
        )
        .absolute()
        .inset_0();

        let inner = div()
            .id(("merged-para", span.start))
            .relative()
            .w(width)
            .h(height)
            .text_size(font_size)
            .line_height(line_height)
            .child(bg_canvas)
            .child(text_el)
            .child(caret_canvas);

        let content = div().flex().flex_col().items_center().w_full().child(inner);
        self.attach_link_tooltip(content, start, span, syntax_live, entity)
    }

    /// 块级公式空正文时，在隐藏的闭合围栏行渲染一行可输入的空白源码行（含收起动画期间）。
    fn editing_empty_math_line(&self, line: usize) -> bool {
        let doc = &self.editor.doc;
        self.display_math_source_at_line(line)
            .is_some_and(|formula| formula.content.is_empty() && line == doc.line_at(formula.close.start))
    }

    fn build_code_row_info(
        &self,
        row: usize,
        line: usize,
        line_start: usize,
        syntax_live: Option<&Markdown>,
        editor_focused: bool,
    ) -> (Option<CodeRowInfo>, bool) {
        let (doc, _) = self.editor.view();
        let rows = self.editor.view_rows();
        let line_end = doc.line_end(line);
        let raw_code_block = syntax_live
            .and_then(|syntax| {
                syntax
                    .code_block_at(line_start)
                    .or_else(|| syntax.code_block_at(line_end.saturating_sub(1).max(line_start)))
            })
            .filter(|block| {
                !block.fenced || !block.content.is_empty() || block.close_line.is_some()
            });
        let mut empty_placeholder = false;
        let info = raw_code_block
            .map(|block| {
                let (first_body, last_body) = code_block_body_lines(doc, block);
                if block.fenced && block.content.is_empty() && block.close_line.is_some() {
                    empty_placeholder = true;
                }
                let first_body_row = rows.first(first_body);
                let last_body_row = rows.first(last_body + 1).saturating_sub(1);
                let total_lines = last_body.saturating_sub(first_body) + 1;
                let show_nums = self.markdown_settings.show_code_line_numbers;
                let gutter_w = if show_nums {
                    px(layout::code_gutter_width(total_lines))
                } else {
                    px(0.)
                };
                let line_number = (show_nums && row == rows.first(line))
                    .then(|| line.saturating_sub(first_body) + 1);
                let label = if !block.fenced {
                    None
                } else if self.is_mermaid_code_block_enabled(block) {
                    Some(SourceLabel::ReadOnly("mermaid"))
                } else if block.is_math_fence_with(self.markdown_options.code_block_math) {
                    Some(SourceLabel::ReadOnly("LaTeX"))
                } else {
                    Some(SourceLabel::Editable {
                        language: block.language.clone(),
                        info_span: block.info_span.clone(),
                    })
                };
                CodeRowInfo {
                    block_start: block.range.start,
                    fenced: block.fenced,
                    label,
                    copy_range: code_block_copy_range(doc, block),
                    first_of_code: row == first_body_row,
                    last_of_code: row == last_body_row,
                    gutter_w,
                    line_number,
                }
            })
            .or_else(|| {
                let formula = self.display_math_source_at_line(line)?;
                let open_line = doc.line_at(formula.open.start);
                let close_line = doc.line_at(formula.close.start);
                if open_line == close_line {
                    let first_body_row = rows.first(open_line);
                    let last_body_row = rows.first(open_line + 1).saturating_sub(1);
                    return Some(CodeRowInfo {
                        block_start: formula.range.start,
                        fenced: true,
                        label: Some(SourceLabel::ReadOnly("LaTeX")),
                        copy_range: super::math_edit::math_copy_range(doc, &formula),
                        first_of_code: row == first_body_row,
                        last_of_code: row == last_body_row,
                        gutter_w: px(layout::code_gutter_width(1)),
                        line_number: (row == rows.first(line)).then_some(1),
                    });
                }
                if formula.content.is_empty() {
                    if line != close_line {
                        return None;
                    }
                    empty_placeholder = true;
                    let first_body_row = rows.first(close_line);
                    return Some(CodeRowInfo {
                        block_start: formula.range.start,
                        fenced: true,
                        label: Some(SourceLabel::ReadOnly("LaTeX")),
                        copy_range: formula.content.start..formula.content.start,
                        first_of_code: row == first_body_row,
                        last_of_code: row == first_body_row,
                        gutter_w: px(layout::code_gutter_width(1)),
                        line_number: (row == rows.first(line)).then_some(1),
                    });
                }
                let first_body = doc.line_at(formula.content.start);
                let last_body = close_line.saturating_sub(1).max(first_body);
                if line < first_body || line > last_body {
                    return None;
                }
                let first_body_row = rows.first(first_body);
                let last_body_row = rows.first(last_body + 1).saturating_sub(1);
                let total_lines = last_body.saturating_sub(first_body) + 1;
                let line_number =
                    (row == rows.first(line)).then(|| line.saturating_sub(first_body) + 1);
                Some(CodeRowInfo {
                    block_start: formula.range.start,
                    fenced: true,
                    label: Some(SourceLabel::ReadOnly("LaTeX")),
                    copy_range: super::math_edit::math_copy_range(doc, &formula),
                    first_of_code: row == first_body_row,
                    last_of_code: row == last_body_row,
                    gutter_w: px(layout::code_gutter_width(total_lines)),
                    line_number,
                })
            })
            .or_else(|| {
                let html = self.html_source_at_line(line, editor_focused)?;
                let first_line = doc.line_at(html.range.start);
                let last_line =
                    doc.line_at(html.range.end.saturating_sub(1).max(html.range.start));
                let first_row = rows.first(first_line);
                let last_row = rows.first(last_line + 1).saturating_sub(1);
                let total_lines = last_line.saturating_sub(first_line) + 1;
                let line_number =
                    (row == rows.first(line)).then(|| line.saturating_sub(first_line) + 1);
                Some(CodeRowInfo {
                    block_start: html.range.start,
                    fenced: true,
                    label: Some(SourceLabel::ReadOnly("HTML")),
                    copy_range: html.range.clone(),
                    first_of_code: row == first_row,
                    last_of_code: row == last_row,
                    gutter_w: px(layout::code_gutter_width(total_lines)),
                    line_number,
                })
            });
        (info, empty_placeholder)
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_revealed_spans(
        &self,
        line: usize,
        start: usize,
        line_start: usize,
        span: &Range<usize>,
        empty_placeholder: bool,
        syntax_live: Option<&Markdown>,
        editor_focused: bool,
    ) -> Vec<Range<usize>> {
        let (doc, selection) = self.editor.view();
        let selection_range = selection.range();
        let reveal_head = match self.editor.composition.as_ref() {
            Some(ime) => ime.original.start,
            None => selection.head,
        };
        let frozen = if self.editor.composition.is_some() || !editor_focused {
            None
        } else {
            drag_frozen(&self.editor.text_drag, self.editor.frozen_inline.as_deref())
        };
        let mut revealed = if self.editor.composition.is_some() {
            syntax_live.map_or_else(Vec::new, |s| s.inline_owners_at(reveal_head))
        } else {
            syntax_live.map_or_else(Vec::new, |s| revealed_inline_at(s, doc, selection, frozen))
        };
        if editor_focused
            && !empty_placeholder
            && let Some(md) = syntax_live
        {
            // 分割线 `---`/`***`/`___` 不受按下冻结快照或选区非空限制，只要光标/选区仍在该行就保持原文，
            // 防止点击按下与抬起之间闪烁回横线；光标离开该行或失焦后才重新渲染为横线。
            for range in revealed_rule_spans(
                md,
                doc,
                line,
                span,
                selection,
                reveal_head,
                editor_focused,
            ) {
                if !revealed.contains(&range) {
                    revealed.push(range);
                }
            }
        }
        if editor_focused
            && frozen.is_none()
            && selection_range.is_empty()
            && !empty_placeholder
            && doc.line_at(reveal_head) == line
        {
            if self.effective_expand_simple_block() && start == line_start {
                let raw = doc.slice(span.clone());
                if let Some(prefix) = syntax_live.and_then(|md| md.heading_prefix_range(start, &raw))
                {
                    revealed.push(prefix);
                }
            }
            if let Some(md) = syntax_live {
                let line_end = doc.line_end(line);
                if let Some(alert) = md.alert_on_line(line_start, line_end)
                    && !revealed.contains(&alert.tag)
                {
                    revealed.push(alert.tag.clone());
                }
                // `[TOC]` 编辑期间保留原文可见，按 Enter 或移开光标后渲染目录卡片。
                if doc
                    .slice(line_start..line_end)
                    .trim()
                    .eq_ignore_ascii_case("[toc]")
                {
                    for mark in md.markers_in(line_start..line_end) {
                        if mark.block && !revealed.contains(&mark.owner) {
                            revealed.push(mark.owner.clone());
                        }
                    }
                }
            }
        }
        if let Some(owner) = &self.editor.expanded_inline
            && inline_owner_revealed(owner, doc, selection)
            && !revealed.contains(owner)
        {
            revealed.push(owner.clone());
        }
        if editor_focused
            && let Some(syntax) = syntax_live
        {
            if frozen.is_none() {
                let replacement_selection = if self.editor.composition.is_some() {
                    Selection::caret(reveal_head)
                } else {
                    selection
                };
                for range in revealed_replacements_at(syntax, doc, replacement_selection) {
                    if !revealed.contains(&range) {
                        revealed.push(range);
                    }
                }
            }
            if self.editor.composition.is_some() || selection_range.is_empty() {
                if let Some(emoji) = syntax.emoji_at(reveal_head)
                    && !revealed.contains(&emoji.range)
                {
                    revealed.push(emoji.range.clone());
                }
            } else if frozen.is_none() {
                for range in revealed_emojis_at(syntax, doc, selection) {
                    if !revealed.contains(&range) {
                        revealed.push(range);
                    }
                }
            }
            // `<ruby>` 注音标签在光标或选区命中时原地展开原始 HTML 源码。
            let r_sel = selection.range();
            let ruby_idx = syntax.rubies.partition_point(|r| r.range.end < span.start);
            for ruby in &syntax.rubies[ruby_idx..] {
                if ruby.range.start >= span.end {
                    break;
                }
                let hit = if r_sel.is_empty() {
                    ruby.range.start <= reveal_head && reveal_head <= ruby.range.end
                } else {
                    r_sel.start < ruby.range.end && ruby.range.start < r_sel.end
                };
                if hit && !revealed.contains(&ruby.range) {
                    revealed.push(ruby.range.clone());
                }
            }
            // 引用链接定义与脚注定义在光标或选区进入时整体展开为纯净可编辑原文（受即时渲染开关控制）。
            if self.effective_expand_simple_block() {
                let line_end = doc.line_end(line);
                if let Some(def) = syntax.link_def_on_line(line_start, line_end) {
                    let hit = if r_sel.is_empty() {
                        def.range.start <= reveal_head && reveal_head <= def.range.end
                    } else {
                        r_sel.start < def.range.end && def.range.start < r_sel.end
                    };
                    if hit && !revealed.contains(&def.range) {
                        revealed.push(def.range.clone());
                    }
                }
                if let Some(def) = syntax.footnote_def_at(span.start) {
                    let hit = if r_sel.is_empty() {
                        def.range.start <= reveal_head && reveal_head <= def.range.end
                    } else {
                        r_sel.start < def.range.end && def.range.start < r_sel.end
                    };
                    if hit && !revealed.contains(&def.range) {
                        revealed.push(def.range.clone());
                    }
                }
            }
        }
        revealed
    }

    fn extract_code_tokens(
        &self,
        code_meta: Option<&pumice_core::CodeBlock>,
        html_meta: Option<&pumice_core::HtmlBlock>,
        line: usize,
        line_start: usize,
        start: usize,
        raw_len: usize,
    ) -> Vec<HighlightToken> {
        let (doc, _) = self.editor.view();
        if let Some(block) = code_meta {
            let lines = self.editor.code_highlight(block);
            let first = doc.line_at(block.content.start);
            let shift = line_start as isize - start as isize;
            return lines
                .get(line.saturating_sub(first))
                .map(|tokens| {
                    tokens
                        .iter()
                        .filter_map(|token| {
                            let from =
                                (token.range.start as isize + shift).clamp(0, raw_len as isize) as usize;
                            let to =
                                (token.range.end as isize + shift).clamp(0, raw_len as isize) as usize;
                            (to > from).then(|| HighlightToken {
                                range: from..to,
                                kind: token.kind,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        if let Some(html) = html_meta {
            let lines = pumice_core::highlight_block(Some("html"), &doc.slice(html.range.clone()));
            let first = doc.line_at(html.range.start);
            let shift = line_start as isize - start as isize;
            return lines
                .get(line.saturating_sub(first))
                .map(|tokens| {
                    tokens
                        .iter()
                        .filter_map(|token| {
                            let from =
                                (token.range.start as isize + shift).clamp(0, raw_len as isize) as usize;
                            let to =
                                (token.range.end as isize + shift).clamp(0, raw_len as isize) as usize;
                            (to > from).then(|| HighlightToken {
                                range: from..to,
                                kind: token.kind,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        Vec::new()
    }

    fn shape_or_cached_row(
        &self,
        start: usize,
        shape_key: ShapeKey,
        text_width: Pixels,
        mut projection: Projection,
        window: &Window,
    ) -> Rc<ShapeEntry> {
        let bg_spans = extract_bg_spans(&mut projection);
        let layout = if projection.needs_rich_layout() {
            RowLayout::Rich(shape_rich_row(&projection, text_width, window))
        } else {
            let lines = window
                .text_system()
                .shape_text(
                    projection.display.clone(),
                    projection.font_size,
                    &projection.runs,
                    Some(text_width),
                    None,
                )
                .map(|lines| lines.into_iter().collect::<Vec<_>>())
                .unwrap_or_default();
            RowLayout::Wrapped(lines)
        };
        let entry = Rc::new(ShapeEntry {
            key: shape_key,
            layout,
            projection,
            bg_spans,
        });
        if !shape_key.composing {
            let max_shapes = self.editor.view_rows().count(self.editor.view().0).clamp(2048, 8192);
            let mut shapes = self.editor.shapes.borrow_mut();
            if shapes.len() > max_shapes {
                let rev = shape_key.revision;
                let gen_id = shape_key.generation;
                shapes.retain(|_, e| e.key.revision == rev && e.key.generation == gen_id);
                if shapes.len() > max_shapes {
                    shapes.clear();
                }
            }
            shapes.insert(start, entry.clone());
        }
        entry
    }

    pub(super) fn fetch_inline_math(
        &self,
        formula: &pumice_core::MathSpan,
        em: Pixels,
        dark: bool,
        enqueue: bool,
        editing: bool,
    ) -> (super::math_render::Key, Option<Result<super::math_render::FormulaImage, String>>) {
        let key = self.math_key(formula, em * metrics::MATH_INLINE_SCALE, dark);
        let result = self.math_renderer.get(&key, enqueue, editing);
        (key, result)
    }

    pub(super) fn attach_inline_math_images(
        &self,
        projection: &mut Projection,
        syntax: Option<&Markdown>,
        span: &Range<usize>,
        em: Pixels,
        dark: bool,
        measure_only: bool,
    ) {
        if !self.markdown_options.inline_math && !self.markdown_options.latex_delimiters {
            return;
        }
        let Some(md) = syntax else {
            return;
        };
        let start_ix = md.math.partition_point(|formula| formula.range.start < span.start);
        for formula in md.math[start_ix..]
            .iter()
            .take_while(|formula| formula.range.start < span.end)
            .filter(|formula| {
                formula.kind == pumice_core::MathKind::Inline && formula.range.end <= span.end
            })
        {
            let (_, result) = self.fetch_inline_math(formula, em, dark, !measure_only, false);
            if let Some(Ok(image)) = result {
                let display = projection.display_index(formula.range.start)
                    ..projection.display_index(formula.range.end);
                if !display.is_empty() {
                    projection.attach_formula(display, image);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_code_card_row(
        &self,
        row: usize,
        info: CodeRowInfo,
        inner: Stateful<Div>,
        gutter_w: Pixels,
        code_pad_l: Pixels,
        text_width: Pixels,
        no_wrap_code: bool,
        scroll_x: f32,
        max_scroll: f32,
        content_w: f32,
        line_height: Pixels,
        pad_top: Pixels,
        pad_bottom: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let hover_key: SharedString = format!("code:{}", info.block_start).into();
        let hovered = self.hover.is_hovered(&hover_key);
        let is_copied = self.code_block.is_copied(info.block_start);
        let first_of_code = info.first_of_code;
        let last_of_code = info.last_of_code;
        let toolbar_visible = hovered || is_copied || self.code_block.is_editing_block(info.block_start);
        let pad_outer = px(metrics::CODE_PAD_OUTER);
        let show_divider = gutter_w > px(0.);
        let show_h_thumb = no_wrap_code && last_of_code && max_scroll > 0.5;
        let vp_w = f32::from(text_width).max(1.0);
        let thumb_left_off = f32::from(gutter_w + code_pad_l);

        let card_bg = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let mut radii = Corners::<Pixels>::default();
                if first_of_code {
                    radii.top_left = px(8.);
                    radii.top_right = px(8.);
                }
                if last_of_code {
                    radii.bottom_left = px(8.);
                    radii.bottom_right = px(8.);
                }
                let card = Bounds::new(
                    point(bounds.left() - pad_outer, bounds.top()),
                    size(bounds.size.width + pad_outer * 2., bounds.size.height),
                );
                window.paint_quad(quad(
                    card,
                    radii,
                    theme.surfaces.code_bg,
                    Edges {
                        top: if first_of_code { px(1.) } else { px(0.) },
                        right: px(1.),
                        bottom: if last_of_code { px(1.) } else { px(0.) },
                        left: px(1.),
                    },
                    theme.borders.subtle,
                    BorderStyle::default(),
                ));
                if show_divider {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() + gutter_w - px(8.), bounds.top()),
                            size(px(1.), bounds.size.height),
                        ),
                        theme.borders.subtle,
                    ));
                }
                if show_h_thumb && content_w > vp_w {
                    let ratio = (vp_w / content_w).clamp(0.08, 1.0);
                    let thumb_w = (vp_w * ratio).max(24.0).min(vp_w);
                    let track = (vp_w - thumb_w).max(0.0);
                    let thumb_x = if max_scroll > 0.0 {
                        (scroll_x / max_scroll).clamp(0.0, 1.0) * track
                    } else {
                        0.0
                    };
                    window.paint_quad(quad(
                        Bounds::new(
                            point(
                                bounds.left() + px(thumb_left_off + thumb_x),
                                bounds.bottom() - px(4.),
                            ),
                            size(px(thumb_w), px(3.)),
                        ),
                        Corners::all(px(1.5)),
                        fade(theme.text.muted, 0.35),
                        Edges::default(),
                        transparent_black(),
                        BorderStyle::default(),
                    ));
                }
            },
        )
        .absolute()
        .inset_0();

        let gutter = if show_divider {
            div()
                .w(info.gutter_w)
                .h(line_height)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_end()
                .pr(px(16.))
                .text_size(px(11.5))
                .font_family(theme.mono())
                .text_color(fade(theme.text.muted, 0.7))
                .when_some(info.line_number, |el, num| el.child(num.to_string()))
        } else {
            div().w(code_pad_l).h(line_height).flex_shrink_0()
        };

        let code_body: AnyElement = if no_wrap_code {
            let wheel_owner = entity.clone();
            let block_start = info.block_start;
            div()
                .id(("code-vp", row))
                .w(text_width)
                .overflow_hidden()
                .on_scroll_wheel(move |event: &ScrollWheelEvent, _, cx| {
                    let delta_px = event.delta.pixel_delta(px(24.));
                    let dx = f32::from(delta_px.x);
                    let dy = f32::from(delta_px.y);
                    let horiz = if dx.abs() > 0.01 {
                        -dx
                    } else if event.modifiers.shift && dy.abs() > 0.01 {
                        -dy
                    } else {
                        0.0
                    };
                    if horiz.abs() > 0.01 {
                        cx.stop_propagation();
                        wheel_owner.update(cx, |this, cx| {
                            let cw = this
                                .code_content_w
                                .borrow()
                                .get(&block_start)
                                .copied()
                                .unwrap_or(0.0);
                            let vw = this
                                .code_viewport_w
                                .borrow()
                                .get(&block_start)
                                .copied()
                                .unwrap_or(0.0);
                            let limit = (cw - vw).max(0.0);
                            if limit > 0.5 {
                                let mut map = this.code_scroll_x.borrow_mut();
                                let cur = map.get(&block_start).copied().unwrap_or(0.0);
                                let next = (cur + horiz).clamp(0.0, limit);
                                if (next - cur).abs() > 0.1 {
                                    map.insert(block_start, next);
                                    cx.notify();
                                }
                            }
                        });
                    }
                })
                .child(inner)
                .into_any_element()
        } else {
            inner.into_any_element()
        };

        let hover_owner = entity.clone();
        let hover_key_evt = hover_key.clone();
        let hover_hit = div()
            .id(("code-hit", row))
            .absolute()
            .top_0()
            .bottom_0()
            .left(-pad_outer)
            .right(-pad_outer)
            .on_hover(move |&is_hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.set_hover_member(hover_key_evt.clone(), row, is_hovered, cx);
                });
            });
        let mut card_row = div()
            .id(("code-row", row))
            .relative()
            .w(gutter_w + code_pad_l + text_width)
            .pt(pad_top)
            .pb(pad_bottom)
            .child(card_bg)
            .child(hover_hit)
            .child(
                div()
                    .flex()
                    .items_start()
                    .w_full()
                    .child(gutter)
                    .child(code_body),
            );

        if info.first_of_code {
            let label = match &info.label {
                Some(SourceLabel::Editable {
                    language,
                    info_span,
                }) => Some(code_block::render_lang_control(
                    self,
                    info.block_start,
                    info_span.clone(),
                    language.as_deref(),
                    toolbar_visible,
                    entity,
                    cx,
                )),
                Some(SourceLabel::ReadOnly(name)) => Some(
                    code_block::render_readonly_lang_label(
                        name,
                        toolbar_visible,
                        code_block::ToolbarSurface::InlineCard,
                        theme,
                    ),
                ),
                None => None,
            };
            let owner = entity.clone();
            let copy_range = info.copy_range.clone();
            let block_start = info.block_start;
            let toolbar = code_block::render_block_toolbar(
                block_start,
                code_block::ToolbarScope::Card,
                label,
                is_copied,
                toolbar_visible,
                code_block::ToolbarSurface::InlineCard,
                None,
                move |_, _, cx| {
                    let text = copy_range.clone();
                    owner.update(cx, |this, cx| {
                        if this
                            .math_by_start(block_start)
                            .is_some_and(|formula| formula.kind == pumice_core::MathKind::Display)
                        {
                            this.copy_math_source(block_start, cx);
                        } else {
                            code_block::copy_code_block(this, block_start, text, cx);
                        }
                    });
                },
            );
            card_row = card_row.child(
                div()
                    .absolute()
                    .right(px(0.))
                    .top(px(5.))
                    .child(toolbar),
            );
        }
        card_row.into_any_element()
    }

    fn render_task_checkbox(
        &self,
        task_range: Range<usize>,
        checked: bool,
        pad_top: Pixels,
        line_height: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> Option<AnyElement> {
        let hover_key: SharedString = format!("task:{}", task_range.start).into();
        let hovered = self.hover.is_hovered(&hover_key);
        let anim_seq = self
            .editor
            .task_anim
            .and_then(|(start, _, seq)| (start == task_range.start).then_some(seq));
        let anim_t = Rc::new(Cell::new(if anim_seq.is_some() { 0.0_f32 } else { 1.0_f32 }));
        let anim_t_paint = anim_t.clone();

        let box_canvas = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let t = anim_t_paint.get();
                let (fill_t, check_opacity, check_scale, box_scale) = if checked {
                    (t, t, 0.6 + 0.4 * t, 0.92 + 0.08 * t)
                } else if anim_seq.is_some() {
                    (1.0 - t, 1.0 - t, 1.0 - 0.35 * t, 0.96 + 0.04 * t)
                } else {
                    (0.0, 0.0, 0.6, 1.0)
                };
                let center = bounds.center();
                let box_size = px(15.) * box_scale;
                let square = Bounds::new(
                    point(center.x - box_size * 0.5, center.y - box_size * 0.5),
                    size(box_size, box_size),
                );
                let rest_border = if hovered {
                    theme.accent.primary
                } else {
                    theme.borders.strong
                };
                if fill_t < 0.999 {
                    let border_color = mix(rest_border, theme.accent.primary, fill_t);
                    window.paint_quad(quad(
                        square,
                        Corners::all(px(4.)),
                        transparent_black(),
                        px(1.4),
                        border_color,
                        BorderStyle::default(),
                    ));
                }
                if fill_t > 0.001 {
                    window.paint_quad(
                        fill(square, fade(theme.accent.primary, fill_t))
                            .corner_radii(Corners::all(px(4.))),
                    );
                }
                if check_opacity > 0.01 {
                    let icon = px(9.) * check_scale;
                    _ = window.paint_svg(
                        Bounds::new(
                            point(center.x - icon * 0.5, center.y - icon * 0.5),
                            size(icon, icon),
                        ),
                        icons::CHECK.into(),
                        TransformationMatrix::default(),
                        fade(theme.text.on_accent, check_opacity),
                        cx,
                    );
                }
            },
        )
        .size_full();

        let owner = entity.clone();
        let hover_owner = entity.clone();
        let click_range = task_range.clone();
        let readonly = self.readonly;
        let box_el = div()
            .id(("task-box", task_range.start))
            .absolute()
            .left(px(-28.5))
            .top(pad_top + (line_height - px(22.)) * 0.5)
            .w(px(22.))
            .h(px(22.))
            .when(!readonly, |el| {
                el.cursor_pointer()
                    .on_hover(move |&is_hovered, _, cx| {
                        hover_owner.update(cx, |this, cx| {
                            this.set_hover(hover_key.clone(), is_hovered, cx);
                        });
                    })
                    .active(|el| el.opacity(0.82))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        owner.update(cx, |this, cx| {
                            if this.readonly {
                                return;
                            }
                            this.editor.caret_on = true;
                            table::grid_leave(this, window, cx);
                            this.toggle_task(click_range.clone(), cx);
                            this.editor.focus.focus(window);
                        });
                    })
            })
            .child(box_canvas);

        if let Some(seq) = anim_seq {
            let anim_writer = anim_t;
            Some(
                box_el
                    .with_animation(
                        ("task-check", seq),
                        anim::eased(anim::CHECK),
                        move |element, delta| {
                            anim_writer.set(delta);
                            element
                        },
                    )
                    .into_any_element(),
            )
        } else {
            Some(box_el.into_any_element())
        }
    }

    fn attach_link_tooltip(
        &self,
        content: Div,
        start: usize,
        span: Range<usize>,
        syntax_live: Option<&Markdown>,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let mut row_tips: Vec<(Range<usize>, SharedString)> = syntax_live.map_or_else(Vec::new, |s| {
            s.links
                .iter()
                .filter(|link| link.range.start < span.end && span.start < link.range.end)
                .map(|link| (link.range.clone(), SharedString::from(link.target.clone())))
                .collect()
        });
        if let Some(s) = syntax_live {
            for abbr in &s.abbrs {
                if abbr.range.start < span.end && span.start < abbr.range.end {
                    row_tips.push((abbr.range.clone(), SharedString::from(abbr.title.clone())));
                }
            }
        }
        let mut content = content.id(("row-wrap", start));
        if !row_tips.is_empty() {
            let layouts = self.editor.layouts.clone();
            let owner = entity.clone();
            content = content.on_mouse_move(move |event, _, cx| {
                let offset = hit(&layouts.borrow(), event.position, false);
                let target = offset.and_then(|offset| {
                    row_tips
                        .iter()
                        .find(|(range, _)| range.contains(&offset))
                        .map(|(_, target)| target.clone())
                });
                owner.update(cx, |this, cx| {
                    if this.link_tip != target {
                        this.link_tip = target;
                        cx.notify();
                    }
                });
            });
            if let Some(tip) = self.link_tip.clone() {
                content = content.tooltip(tooltip_text(tip));
            }
        }
        content.into_any_element()
    }

    fn is_hovering_link_def_url(&self, pos: Point<Pixels>) -> bool {
        if self.editor.source || self.overlay_blocked {
            return false;
        }
        let layouts = self.editor.layouts.borrow();
        let Some(row) = layouts.values().find(|g| g.bounds.contains(&pos)) else {
            return false;
        };
        let offset = row.byte_at(pos);
        let Some(syntax) = self.editor.view_syntax() else {
            return false;
        };
        let Some(def) = syntax.link_def_at(offset) else {
            return false;
        };
        if !def.dest.contains(&offset) {
            return false;
        }
        let raw = self.editor.doc.slice(def.dest.clone());
        let trimmed = raw.trim_matches(|c| c == '<' || c == '>');
        !trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    }

    fn update_footnote_hover(
        &mut self,
        pos: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let hovered = (!self.editor.source && !self.overlay_blocked)
            .then(|| {
                let layouts = self.editor.layouts.borrow();
                let row = layouts.values().find(|g| g.bounds.contains(&pos))?;
                let offset = row.byte_at(pos);
                let syntax = self.editor.view_syntax()?;
                let fref = syntax.footnote_ref_at(offset)?.clone();
                let anchor = row.source_span_bounds(&fref.range)?;
                anchor.contains(&pos).then_some((fref, anchor))
            })
            .flatten();

        if let Some((fref, anchor)) = hovered {
            let sel = self.editor.selection.range();
            let caret_inside = self.is_edit_focused(window)
                && ((sel.is_empty() && fref.range.start <= sel.start && sel.start <= fref.range.end)
                    || (!sel.is_empty() && sel.start < fref.range.end && fref.range.start < sel.end));
            if caret_inside {
                self.clear_footnote_tip(cx);
                return;
            }
            self.footnote_tip_timer.take();
            let raw_label = self.editor.doc.slice(fref.label.clone());
            let unchanged = self.footnote_tip.as_ref().is_some_and(|tip| {
                tip.ref_range == fref.range
                    && tip.raw_label == raw_label
                    && tip.hovered_ref
                    && (f32::from(tip.anchor.origin.x) - f32::from(anchor.origin.x)).abs() < 0.5
                    && (f32::from(tip.anchor.origin.y) - f32::from(anchor.origin.y)).abs() < 0.5
            });
            if !unchanged {
                let prev = self
                    .footnote_tip
                    .as_ref()
                    .filter(|tip| tip.ref_range == fref.range && tip.raw_label == raw_label);
                let (hovered_card, selection, dragging, drag_anchor, focus, text, layout) =
                    if let Some(p) = prev {
                        (
                            p.hovered_card,
                            p.selection.clone(),
                            p.dragging,
                            p.drag_anchor,
                            p.focus.clone(),
                            p.text.clone(),
                            p.layout.clone(),
                        )
                    } else {
                        (
                            false,
                            None,
                            false,
                            0,
                            cx.focus_handle(),
                            Rc::new(std::cell::RefCell::new(SharedString::default())),
                            Rc::new(std::cell::RefCell::new(None)),
                        )
                    };
                self.footnote_tip = Some(super::FootnoteTipState {
                    ref_range: fref.range,
                    raw_label,
                    key: fref.key,
                    anchor,
                    hovered_ref: true,
                    hovered_card,
                    text,
                    layout,
                    selection,
                    dragging,
                    drag_anchor,
                    focus,
                });
                cx.notify();
            }
        } else if let Some(tip) = self.footnote_tip.as_mut()
            && tip.hovered_ref
        {
            tip.hovered_ref = false;
            let should_hide = !tip.hovered_card
                && !tip.dragging
                && tip.selection.as_ref().is_none_or(|r| r.is_empty());
            if should_hide {
                self.schedule_footnote_tip_hide(cx);
            }
        }
    }

    fn render_footnote_tooltip(
        &self,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> Option<AnyElement> {
        if self.editor.source || self.overlay_blocked {
            return None;
        }
        let tip = self.footnote_tip.as_ref()?;
        let vp = self.editor.list.viewport_bounds();
        if vp.size.width <= px(0.) || vp.size.height <= px(0.) {
            return None;
        }
        let max_w = (f32::from(vp.size.width) - 24.0).clamp(180.0, 380.0);
        let local_left = (f32::from(tip.anchor.left() - vp.left()) - 8.0)
            .clamp(12.0, (f32::from(vp.size.width) - max_w - 12.0).max(12.0));
        let local_top = f32::from(tip.anchor.top() - vp.top());
        let local_bottom = f32::from(tip.anchor.bottom() - vp.top());
        let place_above = local_bottom + 110.0 > f32::from(vp.size.height) && local_top > 90.0;

        let syntax = self.editor.view_syntax();
        let def = syntax.and_then(|s| s.footnote_def_by_key(&tip.key));
        let sel_bg: Hsla = theme.states.sel.into();

        let (display_text, runs, code_spans, links, trailing_action): (
            SharedString,
            Vec<TextRun>,
            Vec<Range<usize>>,
            Vec<(Range<usize>, String)>,
            Option<AnyElement>,
        ) = if let Some(def) = def {
            if def.content.is_empty() {
                let text: SharedString = "（脚注内容为空）".into();
                let run = TextRun {
                    len: text.len(),
                    font: font(theme.font()),
                    color: theme.text.muted.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                (text, vec![run], Vec::new(), Vec::new(), None)
            } else {
                let raw = self.editor.doc.slice(def.content.clone());
                let mut tip_scale = self.scale;
                tip_scale.text_scale *= 13.0 / metrics::BODY_SIZE;
                let mut proj = Projection::new(
                    raw.as_str(),
                    def.content.start,
                    syntax,
                    &[],
                    None,
                    super::layout::RenderMode::Live,
                    false,
                    &[],
                    None,
                    None,
                    None,
                    &theme,
                    tip_scale,
                    &[],
                    None,
                );
                proj.apply_cell_styling(theme.text.primary, false, None, &theme);
                let links: Vec<(Range<usize>, String)> = syntax
                    .map(|s| {
                        s.links
                            .iter()
                            .filter(|l| {
                                l.range.start < def.content.end && def.content.start < l.range.end
                            })
                            .filter_map(|l| {
                                let d0 = proj.display_index(l.range.start.max(def.content.start));
                                let d1 = proj.display_index(l.range.end.min(def.content.end));
                                (d0 < d1).then(|| (d0..d1, l.target.clone()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let code_spans = proj.code_spans().to_vec();
                (proj.display, proj.runs, code_spans, links, None)
            }
        } else {
            let label = tip.raw_label.clone();
            let text: SharedString = format!("未找到脚注 [^{label}] 的定义，").into();
            let run = TextRun {
                len: text.len(),
                font: font(theme.font()),
                color: theme.text.secondary.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let owner = entity.clone();
            let create_btn = div()
                .id("fn-tip-create-def")
                .text_color(theme.accent.primary)
                .cursor_pointer()
                .hover(|s| s.underline())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    let label = label.clone();
                    owner.update(cx, |ed, cx| {
                        ed.insert_missing_footnote_def(&label, window, cx);
                    });
                })
                .child("点击添加定义")
                .into_any_element();
            (text, vec![run], Vec::new(), Vec::new(), Some(create_btn))
        };

        *tip.text.borrow_mut() = display_text.clone();
        let active_sel = tip
            .selection
            .clone()
            .filter(|r| r.start < r.end && r.end <= display_text.len());
        let styled_runs = apply_selection_to_runs(runs, active_sel.clone(), sel_bg, &code_spans);
        let text_layout = Rc::clone(&tip.layout);
        let code_bg: Hsla = theme.markdown.inline_code_bg.into();
        let styled = CodeText {
            text: display_text,
            runs: styled_runs,
            code_spans,
            selection: active_sel,
            style: CodeTextStyle {
                font_size: px(if def.is_some() { 13.0 } else { 12.5 }),
                line_height: px(if def.is_some() { 19.0 } else { 18.0 }),
                padding: inline_code::padding_y(1.),
                align: TextAlign::Left,
                background: code_bg,
                selected_background: code_bg.blend(sel_bg.opacity(0.65)),
            },
            layout_sink: Some(Rc::clone(&text_layout)),
        };

        let down_layout = text_layout.clone();
        let down_owner = entity.clone();
        let down_focus = tip.focus.clone();
        let move_layout = text_layout;
        let move_owner = entity.clone();
        let up_owner = entity.clone();
        let up_links = links;
        let up_out_owner = entity.clone();

        let selectable_text = div()
            .id("footnote-tooltip-text")
            .text_size(px(if def.is_some() { 13.0 } else { 12.5 }))
            .line_height(px(if def.is_some() { 19.0 } else { 18.0 }))
            .text_color(theme.text.primary)
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                down_focus.focus(window);
                let ix = down_layout
                    .borrow()
                    .as_ref()
                    .map_or(0, |layout| layout.index_for_position(event.position));
                down_owner.update(cx, |ed, cx| {
                    if let Some(tip) = ed.footnote_tip.as_mut() {
                        let text = tip.text.borrow();
                        let ix = ix.min(text.len());
                        if event.click_count >= 3 {
                            tip.selection = Some(0..text.len());
                            tip.dragging = false;
                        } else if event.click_count == 2 {
                            tip.selection = Some(word_bounds_at(&text, ix));
                            tip.dragging = false;
                        } else {
                            tip.drag_anchor = ix;
                            tip.selection = Some(ix..ix);
                            tip.dragging = true;
                        }
                        cx.notify();
                    }
                });
            })
            .on_mouse_move(move |event, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let ix = move_layout
                    .borrow()
                    .as_ref()
                    .map_or(0, |layout| layout.index_for_position(event.position));
                move_owner.update(cx, |ed, cx| {
                    if let Some(tip) = ed.footnote_tip.as_mut()
                        && tip.dragging
                    {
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
                });
            })
            .on_mouse_up(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                let links = up_links.clone();
                up_owner.update(cx, |ed, cx| {
                    let clicked_at = ed.footnote_tip.as_mut().and_then(|tip| {
                        let was_dragging = tip.dragging;
                        tip.dragging = false;
                        (was_dragging && event.click_count == 1)
                            .then(|| {
                                tip.selection
                                    .as_ref()
                                    .filter(|r| r.start == r.end)
                                    .map(|r| r.start)
                            })
                            .flatten()
                    });
                    if let Some(ix) = clicked_at
                        && let Some((_, target)) =
                            links.iter().find(|(range, _)| range.contains(&ix))
                    {
                        if let Some(fragment) = target.strip_prefix('#') {
                            if let Some(pos) = ed.editor.parsed.heading_anchor(fragment) {
                                ed.clear_footnote_tip(cx);
                                ed.jump_top(pos, window, cx);
                            }
                        } else {
                            cx.open_url(target);
                        }
                    }
                    cx.notify();
                });
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                up_out_owner.update(cx, |ed, cx| {
                    if let Some(tip) = ed.footnote_tip.as_mut()
                        && tip.dragging
                    {
                        tip.dragging = false;
                        cx.notify();
                    }
                });
            })
            .child(styled);

        let card_body: AnyElement = if let Some(action_el) = trailing_action {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(4.))
                .text_size(px(12.5))
                .line_height(px(18.0))
                .child(icons::icon(
                    icons::ALERT_WARNING,
                    14.,
                    theme.markdown.alerts[3],
                ))
                .child(selectable_text)
                .child(action_el)
                .into_any_element()
        } else {
            selectable_text.into_any_element()
        };

        let hover_owner = entity.clone();
        let copy_owner = entity.clone();
        let select_all_owner = entity.clone();
        let mut wrap = div()
            .id("footnote-tooltip-wrap")
            .occlude()
            .absolute()
            .left(px(local_left))
            .max_w(px(max_w));
        if place_above {
            wrap = wrap.bottom(px((f32::from(vp.size.height) - local_top + 6.0).max(8.0)));
        } else {
            wrap = wrap.top(px((local_bottom + 6.0).max(8.0)));
        }
        Some(
            wrap.child(
                div()
                    .id("footnote-tooltip-card")
                    .key_context("Editor")
                    .track_focus(&tip.focus)
                    .bg(theme.surfaces.panel_bg)
                    .border_1()
                    .border_color(theme.borders.strong)
                    .rounded(px(6.))
                    .px(px(12.))
                    .py(px(8.))
                    .shadow(theme.shadow_popover())
                    .on_action(move |_: &Copy, _, cx| {
                        copy_owner.update(cx, |ed, cx| {
                            if let Some(tip) = ed.footnote_tip.as_ref()
                                && let Some(sel) = tip.selection.as_ref()
                                && sel.start < sel.end
                            {
                                let text = tip.text.borrow();
                                if let Some(slice) = text.get(sel.clone()) {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        slice.to_string(),
                                    ));
                                }
                            }
                        });
                    })
                    .on_action(move |_: &SelectAll, _, cx| {
                        select_all_owner.update(cx, |ed, cx| {
                            if let Some(tip) = ed.footnote_tip.as_mut() {
                                let len = tip.text.borrow().len();
                                tip.selection = Some(0..len);
                                cx.notify();
                            }
                        });
                    })
                    .on_hover(move |&hovered, _, cx| {
                        hover_owner.update(cx, |ed, cx| {
                            if let Some(t) = ed.footnote_tip.as_mut() {
                                t.hovered_card = hovered;
                                if hovered {
                                    ed.footnote_tip_timer.take();
                                } else if !t.hovered_ref
                                    && !t.dragging
                                    && t.selection.as_ref().is_none_or(|r| r.is_empty())
                                {
                                    ed.schedule_footnote_tip_hide(cx);
                                }
                            }
                        });
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(card_body),
            )
            .into_any_element(),
        )
    }
}

fn apply_selection_to_runs(
    runs: Vec<TextRun>,
    selection: Option<Range<usize>>,
    sel_bg: Hsla,
    code_spans: &[Range<usize>],
) -> Vec<TextRun> {
    let Some(sel) = selection.filter(|r| r.start < r.end) else {
        return runs;
    };
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut pos = 0;
    for run in runs {
        let r_start = pos;
        let r_end = pos + run.len;
        pos = r_end;
        if run.len == 0 {
            continue;
        }
        if r_end <= sel.start
            || r_start >= sel.end
            || code_spans
                .iter()
                .any(|code| code.start <= r_start && r_end <= code.end)
        {
            out.push(run);
            continue;
        }
        if r_start < sel.start {
            let mut before = run.clone();
            before.len = sel.start - r_start;
            out.push(before);
        }
        let s0 = r_start.max(sel.start);
        let s1 = r_end.min(sel.end);
        if s0 < s1 {
            let mut mid = run.clone();
            mid.len = s1 - s0;
            mid.background_color = Some(match run.background_color {
                Some(bg) => bg.blend(sel_bg.opacity(0.65)),
                None => sel_bg,
            });
            out.push(mid);
        }
        if sel.end < r_end {
            let mut after = run;
            after.len = r_end - sel.end;
            out.push(after);
        }
    }
    out
}

fn word_bounds_at(text: &str, offset: usize) -> Range<usize> {
    let offset = offset.min(text.len());
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut start = offset;
    for (idx, ch) in text[..offset].char_indices().rev() {
        if !is_word(ch) {
            break;
        }
        start = idx;
    }
    let mut end = offset;
    for (idx, ch) in text[offset..].char_indices() {
        if !is_word(ch) {
            break;
        }
        end = offset + idx + ch.len_utf8();
    }
    if start == end && offset < text.len() {
        let ch = text[offset..].chars().next().unwrap();
        return offset..offset + ch.len_utf8();
    }
    start..end
}

fn code_row_padding(code_info: Option<&CodeRowInfo>) -> (Pixels, Pixels) {
    if let Some(info) = code_info {
        (
            if info.first_of_code {
                px(metrics::CODE_PAD_TOP)
            } else {
                px(0.)
            },
            if info.last_of_code {
                px(if info.fenced {
                    metrics::CODE_PAD_BOTTOM
                } else {
                    10.
                })
            } else {
                px(0.)
            },
        )
    } else {
        (px(0.), px(0.))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_rich_cell(
    table_start: usize,
    cell_id: crate::features::table::Cell,
    projection: &Projection,
    selection: Option<Range<usize>>,
    caret: Option<(usize, bool)>,
    width: Pixels,
    alignment: pumice_core::Alignment,
    cell_layouts: Option<std::rc::Rc<std::cell::RefCell<std::collections::HashMap<(usize, crate::features::table::Cell), super::CachedCellLayout>>>>,
    theme: Theme,
    window: &Window,
) -> AnyElement {
    let sublines = shape_rich_row(projection, width, window);
    let line_height = projection.line_height;
    let height = if sublines.is_empty() {
        line_height
    } else {
        sublines
            .iter()
            .fold(px(0.), |total, sub| total + sub.height(line_height))
    };
    let scale_factor = window.scale_factor();
    let selected_code_bg = mix(theme.markdown.inline_code_bg, theme.states.sel, 0.55).into();
    let sel_color: Hsla = theme.states.sel.into();
    let caret_color: Hsla = theme.accent.primary.into();
    let projection = projection.clone();
    let sublines_for_prepaint = sublines.clone();
    let proj_for_prepaint = projection.clone();
    canvas(
        move |bounds, _, _| {
            if let Some(cache) = &cell_layouts {
                cache.borrow_mut().insert(
                    (table_start, cell_id),
                    super::CachedCellLayout {
                        bounds,
                        sublines: sublines_for_prepaint.clone(),
                        projection: proj_for_prepaint.clone(),
                        alignment,
                        scale_factor,
                    },
                );
            }
        },
        move |bounds, _, window, cx| {
            let mut y = bounds.top();
            for sub in &sublines {
                // 对齐对象包含各类胶囊左右内边距，文字与胶囊一起移动。
                let indent = super::geometry::aligned_subline_indent(
                    bounds.size.width,
                    sub.width(),
                    alignment,
                );
                let origin = point(bounds.left() + indent, y);
                let code_sel = selection.as_ref().map(|range| (range, selected_code_bg));
                Geometry::paint_subline_pills(
                    sub,
                    &projection,
                    origin,
                    line_height,
                    code_sel,
                    &theme,
                    window,
                );
                if let Some(sel) = &selection {
                    Geometry::paint_subline_selection(
                        sub,
                        &projection,
                        origin,
                        line_height,
                        sel,
                        sel_color,
                        window,
                    );
                }
                paint_rich_subline_text(sub, origin, line_height, false, window, cx);
                y += sub.height(line_height);
            }
            if let Some((offset, true)) = caret {
                let rect = super::geometry::rich_cell_caret_bounds(
                    &sublines,
                    &projection,
                    bounds,
                    alignment,
                    offset,
                    scale_factor,
                );
                window.paint_quad(fill(rect, caret_color));
            }
        },
    )
    .w_full()
    .h(height)
    .into_any_element()
}

fn paint_rich_subline_text(
    sub: &RichSubline,
    origin: Point<Pixels>,
    line_height: Pixels,
    paint_background: bool,
    window: &mut Window,
    cx: &mut App,
) {
    for chunk in &sub.chunks {
        let origin = origin + point(chunk.x_start, sub.extra_top + chunk.y_offset);
        if let Some(ruby_segs) = &chunk.ruby {
            let mut x = origin.x;
            for seg in ruby_segs {
                let base_origin = point(x + seg.base_x, origin.y + seg.base_y);
                let rt_origin = point(x + seg.rt_x, origin.y + seg.rt_y);
                if seg.rt.len() > 0 {
                    let _ = seg
                        .rt
                        .paint(rt_origin, seg.rt_h, TextAlign::Left, None, window, cx);
                }
                if seg.base.len() > 0 {
                    let _ = seg
                        .base
                        .paint(base_origin, line_height, TextAlign::Left, None, window, cx);
                }
                x += seg.slot_w;
            }
        } else if let Some(image) = &chunk.formula {
            let size = size(
                chunk.x_end - chunk.x_start,
                (image.ascent + image.descent) * chunk.formula_scale,
            );
            let _ = window.paint_image(
                Bounds::new(origin, size),
                Corners::default(),
                image.image.clone(),
                0,
                false,
            );
        } else if let Some(text) = &chunk.shaped {
            if paint_background {
                let _ =
                    text.paint_background(origin, line_height, TextAlign::Left, None, window, cx);
            }
            let _ = text.paint(origin, line_height, TextAlign::Left, None, window, cx);
        }
    }
}

fn render_text_layer(shape: &Rc<ShapeEntry>, line_height: Pixels) -> AnyElement {
    if matches!(shape.layout, RowLayout::Rich(_)) {
        let shape = Rc::clone(shape);
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let RowLayout::Rich(sublines) = &shape.layout else {
                    return;
                };
                let mut sub_y = bounds.top();
                for sub in sublines {
                    paint_rich_subline_text(
                        sub,
                        point(bounds.left(), sub_y),
                        line_height,
                        false,
                        window,
                        cx,
                    );
                    sub_y += sub.height(line_height);
                }
            },
        )
        .size_full()
        .into_any_element()
    } else {
        StyledText::new(shape.projection.display.clone())
            .with_runs(shape.projection.runs.clone())
            .into_any_element()
    }
}

fn render_list_bullet(
    item_mark: Option<&pumice_core::ItemMark>,
    item_depth: usize,
    slot: f32,
    line_height: Pixels,
    font_size: Pixels,
    top_offset: Pixels,
    theme: Theme,
) -> Div {
    let ordered = item_mark.is_some_and(|mark| mark.ordered);
    let container = div()
        .absolute()
        .left(px(-slot))
        .top(top_offset)
        .w(px(slot))
        .h(line_height)
        .flex()
        .items_center()
        .justify_end()
        .pr(if ordered { font_size * 0.4 } else { px(10.) });
    if ordered {
        let mark = item_mark.unwrap();
        let label = format!("{}{}", mark.number.unwrap_or(1), mark.delimiter);
        container
            .font(theme.tabular_font())
            .text_size(font_size)
            .line_height(line_height)
            .whitespace_nowrap()
            .text_color(theme.text.secondary)
            .child(label)
    } else {
        let level = item_depth.saturating_sub(1) % 3;
        let disc_size = (font_size * 0.42).round().max(px(5.));
        let square_size = (font_size * 0.39).round().max(px(4.5));
        let bullet = match level {
            0 => div()
                .size(disc_size)
                .rounded_full()
                .bg(theme.text.secondary),
            1 => div()
                .size(disc_size)
                .rounded_full()
                .border(px(1.25))
                .border_color(theme.text.secondary),
            _ => div()
                .size(square_size)
                .rounded(px(1.))
                .bg(theme.text.secondary),
        };
        container.child(bullet)
    }
}

fn render_source_row(
    number: Option<usize>,
    gutter_w: Pixels,
    line_height: Pixels,
    pad_top: Pixels,
    pad_bottom: Pixels,
    inner: Stateful<Div>,
    theme: Theme,
) -> AnyElement {
    let gutter = div()
        .w(gutter_w)
        .h(line_height)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_end()
        .pr(px(12.))
        .text_size(px(11.5))
        .font_family(theme.mono())
        .text_color(fade(theme.text.muted, 0.85))
        .when_some(number, |el, num| el.child(num.to_string()));
    div()
        .flex()
        .items_start()
        .w_full()
        .pt(pad_top)
        .pb(pad_bottom)
        .child(gutter)
        .child(inner)
        .into_any_element()
}

#[allow(dead_code)]
fn _use_instant(_: Instant) {}

/// 源码模式下按空行分隔的段落判定某视觉行是否应在专注模式下淡化。
/// `focus_range` 为 `None`（例如预览模式尚未指定焦点目标）时不淡化任何行。
pub(super) fn is_dimmed_in_source(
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
pub(super) fn is_dimmed_in_live(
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
    use gpui::{Hsla, TextRun, font, hsla};

    use super::{apply_selection_to_runs, word_bounds_at};

    #[test]
    fn apply_selection_to_runs_splits_and_highlights_selected_slice() {
        let sel: Hsla = hsla(0.6, 0.7, 0.5, 0.35);
        let run = TextRun {
            len: 10,
            font: font("Segoe UI"),
            color: hsla(0., 0., 0.1, 1.),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let split = apply_selection_to_runs(vec![run], Some(2..7), sel, &[]);
        assert_eq!(split.len(), 3);
        assert_eq!(split[0].len, 2);
        assert_eq!(split[0].background_color, None);
        assert_eq!(split[1].len, 5);
        assert_eq!(split[1].background_color, Some(sel));
        assert_eq!(split[2].len, 3);
        assert_eq!(split[2].background_color, None);
    }

    #[test]
    fn word_bounds_at_selects_word_or_single_non_word_char() {
        assert_eq!(word_bounds_at("hello world", 1), 0..5);
        assert_eq!(word_bounds_at("foo_bar baz", 4), 0..7);
        assert_eq!(word_bounds_at("a,  b", 2), 2..3);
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
