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
use pumice_core::{HighlightToken, Markdown, Style as MarkdownStyle, hits_in_row};

use super::{
    EditorEvent, EditorView, alert_meta,
    code_block, emoji_suggest,
    geometry::{Geometry, hit, nearest_prose_hit},
    layout,
    picture::{self, PictureHost},
    picture_wrap::{CachedPictureWrap, PictureWrap, PictureWrapBuilder, PictureWrapKey},
    projection::{
        Projection, ProjectionOptions, RichSubline, RowLayout, extract_bg_spans, shape_rich_row,
        shape_unwrapped_line, should_draw_heading_underline,
    },
    reveal,
    state::{
        CodeLineContext, EditorState, MEASURE_FRAME_BUDGET, SCROLLBAR_HOLD, ShapeEntry, ShapeKey,
        SourceCardHighlight, TextDrag, compute_scrollbar_metrics, emoji_click_selection,
    },
};
use crate::features::table;
use crate::ui::{
    actions::{
        Backspace, BackTab, Bold, ClearFormat, Copy, CopyPlain, Cut, Delete, DeleteWordBackward,
        DeleteWordForward, DemoteHeading, Down,
        End, Enter, ExitCodeBlock, Finish, Heading1, Heading2, Heading3, Heading4, Heading5,
        Heading6, Home, Indent, InlineCode, InsertCodeFence, InsertLink, InsertMathBlock, InsertTable, Italic, Left,
        OrderedList, Outdent, Paragraph, Paste, PromoteHeading, Quote, Right, SelectAll, SelectDown,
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

struct EditorRowSpan<'a> {
    row: usize,
    line: usize,
    range: Range<usize>,
    line_text: &'a str,
    picture_wrap: Option<&'a PictureWrapKey>,
}

/// 统一源码卡片单行构建结果（由 `block_view::render_source_card` 装配为统一卡片）。
pub(super) struct BuiltCodeLine {
    pub row_height: Pixels,
    pub line_height: Pixels,
    pub line_number: Option<usize>,
    pub text_el: AnyElement,
    pub natural_w: f32,
    pub active_caret_x: Option<f32>,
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
        self.editor.active_picture_wraps.borrow_mut().clear();
        // 保留上一帧测量供当前渲染参考，淘汰已滚出视口的旧坐标。
        self.table
            .metrics
            .borrow_mut()
            .retain(|_, metrics| metrics.render_epoch == self.render_epoch);
        self.cell_layouts
            .borrow_mut()
            .retain(|_, layout| layout.render_epoch == self.render_epoch);
        self.html_layouts
            .borrow_mut()
            .retain(|_, (epoch, _)| *epoch == self.render_epoch);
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
            self.preview_focus_range.clone()
        } else {
            Some(selection.range())
        };
        let dimmed = self.editor_settings.focus_mode
            && !self.focus_scroll_suspended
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
                    && table::grid_step_vertical(this, -1, false, window, cx)
                {
                    return;
                }
                this.navigate("up", false, cx);
            }))
            .on_action(cx.listener(|this, _: &Down, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, 1, false, window, cx)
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
            .on_action(cx.listener(|this, _: &SelectUp, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, -1, true, window, cx)
                {
                    return;
                }
                this.navigate("up", true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectDown, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, 1, true, window, cx)
                {
                    return;
                }
                this.navigate("down", true, cx);
            }))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.navigate("home", false, cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| this.navigate("end", false, cx)))
            .on_action(cx.listener(|this, _: &SelectHome, _, cx| this.navigate("home", true, cx)))
            .on_action(cx.listener(|this, _: &SelectEnd, _, cx| this.navigate("end", true, cx)))
            .on_action(cx.listener(|this, _: &Start, _, cx| this.navigate("start", false, cx)))
            .on_action(cx.listener(|this, _: &Finish, _, cx| this.navigate("finish", false, cx)))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| {
                this.erase(false, cx);
            }))
            .on_action(cx.listener(|this, _: &Delete, _, cx| {
                this.erase(true, cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteWordBackward, _, cx| {
                this.erase_word(false, cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteWordForward, _, cx| {
                this.erase_word(true, cx);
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
            .on_action(cx.listener(|this, _: &Indent, window, cx| {
                this.handle_indent_command(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Outdent, window, cx| {
                this.handle_indent_command(true, window, cx);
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
            .on_action(cx.listener(|this, _: &CopyPlain, window, cx| {
                if !this.editor.selection.range().is_empty() {
                    this.copy_plain_cmd(window, cx);
                }
            }))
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

    /// 跨正文、GFM 表格与 HTML 块（含 HTML `<table>`）的统一文档坐标命中入口。
    ///
    /// 优先按当前可见帧的同行带精确命中（含表格左右页边距同行首/尾定位），
    /// 若落在块间垂直空隙且 `nearest = true`，则在三类可见块之间选择纵向距离真实最近的候选。
    pub(super) fn hit_document_offset(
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
                let anchor = this.editor.selection.anchor;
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
                this.selected_picture = None;
                this.html_press = None;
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
                        this.preview_focus_range = Some(r);
                    } else {
                        if !this.editor.source {
                            table::sync_table_after_selection_change(this);
                        }
                        this.normalize_live_caret();
                        this.sync_editing_guard_on_cursor_move(cx);
                    }
                } else if readonly {
                    this.preview_focus_range = None;
                }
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
            if event.pressed_button.is_none()
                && !matches!(this.editor.text_drag, TextDrag::Idle)
            {
                this.html_press = None;
                if this.end_text_drag() {
                    this.prune_stale_inline_edits();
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
                this.html_press = None;
                let scrolled = table::nudge_table_scroll_for_drag(this, event.position);
                let anchor = this.editor.selection.anchor;
                let offset = this.hit_document_offset(event.position, anchor, true);
                if let Some(offset) = offset {
                    let head = {
                        let (doc, _) = this.editor.view();
                        doc.floor_boundary(offset)
                    };
                    this.editor.selection.head = head;
                    if this.readonly {
                        this.preview_focus_range = Some(this.editor.selection.range());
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
                let had_freeze = this.end_text_drag();
                if this.html_press.is_some() {
                    this.finish_html_press(Some(event.position), window, cx);
                } else if let Some(start) = this.math_press.take() {
                    this.open_math(start, window, cx);
                } else if let Some(range) = this.emoji_press.take() {
                    this.emoji_edit = Some(range.start);
                    this.editor.selection = emoji_click_selection(&range);
                    this.editor.caret_on = true;
                    this.editor.focus.focus(window);
                    cx.notify();
                } else {
                    this.prune_stale_inline_edits();
                }
                if had_freeze {
                    cx.notify();
                }
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, _window, cx| {
                this.html_press = None;
                let had_freeze = this.end_text_drag();
                this.math_press = None;
                this.emoji_press = None;
                this.prune_stale_inline_edits();
                if had_freeze {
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
        consumed_list_depth: usize,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let (doc, _) = self.editor.view();
        let rows = self.editor.view_rows();
        if row >= rows.count(doc) {
            return div().into_any_element();
        }
        let (line, r) = rows.range(doc, row);
        let grid_end = if row == rows.first(line) {
            doc.line_start(line + 1)
        } else {
            r.end
        };
        if !measure_only {
            self.math_renderer.set_scale_factor(window.scale_factor());
        }
        if let Some(table) = table::grid_for_row(
            self,
            row,
            r.start..grid_end,
            width,
            consumed_list_depth > 0,
            entity,
            measure_only,
            window,
            cx,
        ) {
            return table;
        }
        let physical_line = doc.line_start(line)..doc.line_end(line);
        if !self.editor.source
            && let Some(md) = self.editor.view_syntax()
            && let Some(plan) = self.picture_wrap_plan(
                line,
                physical_line.clone(),
                width,
                consumed_list_depth,
                md,
                theme,
                window,
                cx,
            )
        {
            if !measure_only {
                self.editor
                    .active_picture_wraps
                    .borrow_mut()
                    .insert(physical_line.start, plan.clone());
            }
            // 视觉行可能跨越源码分片。每个分片只发射起点落在自己范围内的行。
            return div()
                .flex()
                .flex_col()
                .w_full()
                .children(plan.spans_in(r).map(|range| {
                    let span = EditorRowSpan {
                        row,
                        line,
                        range,
                        line_text: &plan.text,
                        picture_wrap: Some(&plan.key),
                    };
                    self.render_editor_row_span(
                        &span,
                        width,
                        consumed_list_depth,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                    )
                }))
                .into_any_element();
        }
        let line_text = doc.slice(physical_line);
        let span = EditorRowSpan {
            row,
            line,
            range: r,
            line_text: &line_text,
            picture_wrap: None,
        };
        self.render_editor_row_span(
            &span,
            width,
            consumed_list_depth,
            theme,
            entity,
            measure_only,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_editor_row_span(
        &self,
        span: &EditorRowSpan<'_>,
        width: Pixels,
        consumed_list_depth: usize,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let (doc, _) = self.editor.view();
        let line = span.line;
        let r = &span.range;
        if !self.editor.source
            && let Some(md) = self.editor.view_syntax()
        {
            let editor_focused = self.is_edit_focused(window);
            let reveal_ctx = self.reveal_context(md, editor_focused);
            let reveal_freeze = self.active_reveal_freeze();
            let line_start = doc.line_start(line);
            let line_end = doc.line_end(line);
            let line_text = span.line_text;
            let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
            let (item_depth, _) = resolve_live_list_alignment(
                doc,
                md,
                line,
                line_text,
                line_start,
                line_end,
                self.editor.soft_break_line == Some(line),
                marked,
            );
            let effective_depth = item_depth.saturating_sub(consumed_list_depth);
            let (indent_px, flow_w_px) =
                layout::list_slot_widths(f32::from(width), effective_depth, self.scale);
            let indent = px(indent_px);
            let flow_width = px(flow_w_px);
            let seg_consumed = consumed_list_depth.max(item_depth);

            let mut cursor = r.start;
            let mut flow = div().flex().flex_wrap().items_center().w(flow_width);
            let mut mixed = false;
            for pic in md.pictures_in(r.clone()).filter(|p| !p.block) {
                let is_revealed = span.picture_wrap.map_or_else(
                    || reveal::is_picture_revealed(&reveal_ctx, reveal_freeze, pic),
                    |wrap| wrap.revealed.contains(&pic.range),
                );
                let picture_span = r.start.max(pic.range.start)..r.end.min(pic.range.end);
                mixed = true;
                if cursor < picture_span.start {
                    flow = flow.child(self.render_segment(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(cursor..picture_span.start),
                    ));
                }
                if is_revealed && r.contains(&pic.range.start) {
                    // 对标 Typora：展开态行内图片在语法前保留图片图标，在链接内随链接着色并加下划线。
                    let in_link = md.links_enclosing(&pic.range).next().is_some();
                    let (font_size, line_height, icon_size) =
                        self.picture_icon_metrics(md, &pic.range);
                    let icon_color = if in_link {
                        theme.accent.primary
                    } else {
                        theme.text.muted
                    };
                    let start = pic.range.start;
                    let alt_range = pic.alt_range(&doc.slice(pic.range.clone()));
                    let owner = entity.clone();
                    let icon_inner = div()
                        .flex()
                        .items_center()
                        .h(px(font_size * 1.15))
                        .when(in_link, |el| el.border_b_1().border_color(theme.accent.primary))
                        .child(icons::icon(icons::IMAGE, icon_size, icon_color));
                    flow = flow.child(
                        div()
                            .id(("pic-icon", start))
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .h(px(line_height))
                            .pr(px(2.))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                let alt = alt_range.clone();
                                owner.update(cx, |this, cx| {
                                    this.select_picture(start, alt, window, cx);
                                });
                            })
                            .child(icon_inner),
                    );
                }
                if is_revealed {
                    flow = flow.child(self.render_segment(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(picture_span.clone()),
                    ));
                }
                if picture::preview_belongs_to_span(&pic.range, &r, is_revealed) {
                    let frame = picture::append_picture_decorations(
                        self,
                        div().flex_shrink_0().when(is_revealed, |el| el.pl(px(2.))),
                        picture_span.clone(),
                        if is_revealed { std::slice::from_ref(&pic.range) } else { &[] },
                        flow_width,
                        theme,
                        md,
                        entity,
                        true,
                        measure_only,
                        cx,
                    );
                    flow = flow.child(frame);
                }
                cursor = picture_span.end;
            }
            if mixed {
                if cursor < r.end {
                    flow = flow.child(self.render_segment(
                        span,
                        flow_width,
                        seg_consumed,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        Some(cursor..r.end),
                    ));
                }
                let marker_el: Option<AnyElement> = if effective_depth > 0 {
                    let body_line = px(self.scale.body_line());
                    let body_size = px(self.scale.body_size());
                    let task_idx = md.tasks.partition_point(|t| t.range.end <= line_start);
                    if let Some(task) = md
                        .tasks
                        .get(task_idx)
                        .filter(|t| t.range.start >= r.start && t.range.start < r.end)
                    {
                        self.render_task_checkbox(
                            task.range.clone(),
                            task.checked,
                            px(0.),
                            px(0.),
                            body_line,
                            theme,
                            entity,
                        )
                    } else {
                        md.item_mark_on_line(line_start, line_text)
                            .filter(|m| m.marker.start >= r.start && m.marker.start < r.end)
                            .map(|mark| {
                                render_list_bullet(
                                    Some(mark),
                                    item_depth,
                                    self.scale,
                                    body_line,
                                    body_size,
                                    px(0.),
                                    theme,
                                )
                                .into_any_element()
                            })
                    }
                } else {
                    None
                };
                if indent > px(0.) || marker_el.is_some() {
                    return div()
                        .flex()
                        .w(width)
                        .child(div().w(indent).flex_shrink_0())
                        .child(
                            div()
                                .relative()
                                .w(flow_width)
                                .when_some(marker_el, |el, m| el.child(m))
                                .child(flow),
                        )
                        .into_any_element();
                }
                return flow.into_any_element();
            }
        }
        self.render_segment(
            span,
            width,
            consumed_list_depth,
            theme,
            entity,
            measure_only,
            window,
            cx,
            None,
        )
    }

    fn picture_icon_metrics(&self, md: &Markdown, range: &Range<usize>) -> (f32, f32, f32) {
        let (font_size, line_height) = md
            .styles_in(range.clone())
            .find_map(|style| match style.style {
                MarkdownStyle::Heading(level) => Some(self.scale.heading(level)),
                _ => None,
            })
            .unwrap_or_else(|| (self.scale.body_size(), self.scale.body_line()));
        (font_size, line_height, (font_size * 0.95).round())
    }

    #[allow(clippy::too_many_arguments)]
    fn picture_wrap_plan(
        &self,
        line: usize,
        range: Range<usize>,
        width: Pixels,
        consumed_list_depth: usize,
        md: &Markdown,
        theme: Theme,
        window: &Window,
        cx: &App,
    ) -> Option<CachedPictureWrap> {
        let mut pictures = md.pictures_in(range.clone()).peekable();
        pictures.peek()?;
        let focused = self.is_edit_focused(window);
        let ctx = self.reveal_context(md, focused);
        let freeze = self.active_reveal_freeze();
        let pictures: Vec<_> = pictures
            .map(|pic| (pic, reveal::is_picture_revealed(&ctx, freeze, pic)))
            .collect();
        if !pictures.iter().any(|(_, expanded)| *expanded) {
            return None;
        }
        let (doc, _) = self.editor.view();
        let revealed = self.resolve_revealed_spans(
            line,
            range.start,
            range.start,
            &range,
            false,
            Some(md),
            focused,
        );
        let collapse_whitespace = self.markdown_settings.ignore_line_break;
        let whitespace_caret = collapse_whitespace
            .then(|| reveal::active_caret_for_ws(&ctx, freeze, &range))
            .flatten()
            .filter(|&caret| {
                // 光标在图片源码内移动时不改变外部连续空格的投影。
                let bytes = doc.rope();
                let from = caret.saturating_sub(2).max(range.start);
                let to = caret.saturating_add(2).min(range.end);
                (from..to.saturating_sub(1))
                    .any(|at| bytes.byte(at) == b' ' && bytes.byte(at + 1) == b' ')
                    && !pictures
                        .iter()
                        .any(|(pic, expanded)| *expanded && pic.range.contains(&caret))
            });
        let key = PictureWrapKey {
            generation: self.editor.generation,
            revision: doc.revision(),
            parsed_revision: self.editor.parsed_revision,
            parsed_generation: self.editor.parsed_generation,
            width: f32::from(width).to_bits(),
            text_scale: self.scale.text_scale.to_bits(),
            zoom_scale: self.scale.zoom_scale.to_bits(),
            list_depth: consumed_list_depth,
            collapse_whitespace,
            show_br_tags: self.markdown_settings.show_br_tags,
            revealed,
            whitespace_caret,
        };
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        if marked.is_none()
            && let Some(plan) = self
                .editor
                .picture_wraps
                .borrow()
                .get(&range.start)
                .filter(|cached| cached.key == key)
        {
            return Some(plan.clone());
        }

        let text = doc.slice(range.clone());
        let (item_depth, indent_hide) = resolve_live_list_alignment(
            doc,
            md,
            line,
            &text,
            range.start,
            range.end,
            self.editor.soft_break_line == Some(line),
            marked,
        );
        let (_, flow_width) = layout::list_slot_widths(
            f32::from(width),
            item_depth.saturating_sub(consumed_list_depth),
            self.scale,
        );
        let flow_width = px(flow_width);
        let mut builder = PictureWrapBuilder::new(range.start, flow_width);
        let task_index = md
            .tasks
            .partition_point(|task| task.range.end <= range.start);
        let task_hide = md
            .tasks
            .get(task_index)
            .filter(|task| range.contains(&task.range.start))
            .map(|task| {
                let start = md
                    .styles_in(range.start..task.range.start)
                    .find_map(|style| {
                        matches!(style.style, MarkdownStyle::Bullet).then_some(style.range.start)
                    })
                    .unwrap_or(task.range.start);
                let space = text
                    .as_bytes()
                    .get(task.range.end - range.start)
                    .is_some_and(|byte| matches!(byte, b' ' | b'\t'));
                start..task.range.end + usize::from(space)
            });
        let add_text = |builder: &mut PictureWrapBuilder,
                        span: Range<usize>,
                        picture_source: bool,
                        leading: Pixels| {
            let mut from = span.start;
            while from < span.end {
                // 单次字形测量有界，未排满的行把剩余宽度留给下一个分片。
                let limit = (from + pumice_core::ROW_CHUNK_BYTES).min(span.end);
                let to = if limit == span.end {
                    limit
                } else {
                    doc.grapheme(doc.floor_boundary(limit - 1), true)
                        .min(span.end)
                };
                let raw = &text[from - range.start..to - range.start];
                let projection = Projection::new_with_options(
                    raw,
                    from,
                    Some(md),
                    &key.revealed,
                    marked,
                    self.editor.mode(),
                    false,
                    &[],
                    task_hide.as_ref(),
                    indent_hide.as_ref(),
                    None,
                    &theme,
                    self.scale,
                    &[],
                    None,
                    ProjectionOptions {
                        show_br_tags: key.show_br_tags,
                        collapse_whitespace,
                        active_caret: whitespace_caret,
                        ..ProjectionOptions::default()
                    },
                );
                let leading = if from == span.start { leading } else { px(0.) };
                builder.add_projection(doc, &projection, !picture_source, leading, window);
                from = to;
            }
        };

        let mut cursor = range.start;
        for (pic, expanded) in pictures {
            let start = pic.range.start.max(cursor);
            let end = pic.range.end.min(range.end);
            add_text(&mut builder, cursor..start, false, px(0.));
            if expanded {
                let icon = if !pic.block && start == pic.range.start {
                    px(self.picture_icon_metrics(md, &pic.range).2 + 2.)
                } else {
                    px(0.)
                };
                add_text(&mut builder, start..end, true, icon);
            }
            if !pic.block && picture::preview_belongs_to_span(&pic.range, &range, expanded) {
                let (width, _, _) = picture::render_embedded_picture(
                    self,
                    pic.range.start,
                    &pic.target,
                    &pic.alt,
                    pic.sizing,
                    f32::from(flow_width),
                    layout::PICTURE_MAX_H,
                    true,
                    theme,
                    true,
                    cx,
                );
                builder.add_preview(px(width + if expanded { 2. } else { 0. }));
            }
            cursor = end;
        }
        add_text(&mut builder, cursor..range.end, false, px(0.));
        let plan = Rc::new(PictureWrap {
            key,
            text,
            breaks: builder.finish(range.end),
        });
        if marked.is_none() {
            let mut cache = self.editor.picture_wraps.borrow_mut();
            if cache.len() >= 32 {
                cache.clear();
            }
            cache.insert(range.start, plan.clone());
        }
        Some(plan)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_segment(
        &self,
        row_span: &EditorRowSpan<'_>,
        width: Pixels,
        consumed_list_depth: usize,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
        segment: Option<Range<usize>>,
    ) -> AnyElement {
        let (doc, selection) = self.editor.view();
        let rows = self.editor.view_rows();
        let EditorRowSpan {
            row,
            line,
            line_text,
            picture_wrap,
            ..
        } = *row_span;
        let prewrapped = picture_wrap.is_some();
        let mut span = row_span.range.clone();
        let line_end = doc.line_end(line);
        let row_end = if prewrapped { line_end } else { span.end };
        let segmented = segment.is_some();
        if let Some(range) = segment {
            span = range;
        }
        let start = span.start;
        let active = if prewrapped {
            segment_owns_caret(&span, row_end, selection.head)
        } else {
            rows.row(doc, selection.head) == row
                && (!segmented || segment_owns_caret(&span, row_end, selection.head))
        };
        let caret_on = !self.readonly && self.editor.caret_on;
        let mode = self.editor.mode();
        let syntax = self.editor.view_syntax();
        let syntax_live = (!mode.is_source()).then_some(syntax).flatten();
        let line_start = doc.line_start(line);

        if syntax_live.is_some() && self.is_live_hidden_line(line) {
            return div().h_0().into_any_element();
        }

        let editor_focused = self.is_edit_focused(window);
        let code_meta = syntax.and_then(|s| {
            s.code_block_at(line_start)
                .or_else(|| s.code_block_at(line_end.saturating_sub(1).max(line_start)))
        });
        let empty_placeholder = syntax_live.is_some_and(|md| {
            md.front_matter_body().is_some_and(|b| b.is_empty())
                && line > 0
                && md.front_matter_fence(line_start)
        });
        if empty_placeholder {
            span = start..start;
        }

        let revealed = picture_wrap.map_or_else(
            || {
                self.resolve_revealed_spans(
                    line,
                    start,
                    line_start,
                    &span,
                    empty_placeholder,
                    syntax_live,
                    editor_focused,
                )
            },
            |wrap| wrap.revealed.clone(),
        );
        let collapsed_block_picture = syntax_live.filter(|_| !segmented).and_then(|md| {
            let picture = md.pictures_in(line_start..line_end).find(|p| p.block)?;
            let ctx = self.reveal_context(md, editor_focused);
            (!reveal::is_picture_revealed(&ctx, self.active_reveal_freeze(), picture))
                .then_some(picture)
        });
        let block_picture_line = collapsed_block_picture.is_some();
        if let Some(picture) = collapsed_block_picture
            && !picture::preview_belongs_to_span(&picture.range, &span, false)
        {
            return div().h_0().into_any_element();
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

        let (item_depth, live_list_indent_hide) = syntax_live.map_or((0, None), |s| {
            resolve_live_list_alignment(
                doc,
                s,
                line,
                line_text,
                line_start,
                line_end,
                self.editor.soft_break_line == Some(line),
                marked,
            )
        });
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
            .and_then(|s| s.item_mark_on_line(line_start, line_text))
            .filter(|mark| mark.marker.start >= start && mark.marker.start < span.end);
        let alert_line = (!segmented)
            .then(|| {
                syntax_live
                    .and_then(|s| s.alert_on_line(line_start, line_end))
                    .filter(|a| a.tag.start >= start && a.tag.end <= span.end)
            })
            .flatten();
        let effective_depth = item_depth.saturating_sub(consumed_list_depth);
        let draw_list_marker = effective_depth > 0;
        let show_bullet = draw_list_marker && !checkbox && item_mark.is_some();
        let (indent_px, _) =
            layout::list_slot_widths(f32::from(width), effective_depth, self.scale);
        let indent = px(indent_px);
        let gutter_w = if mode.is_source() {
            px(layout::source_gutter_width(doc.line_count()))
        } else {
            px(0.)
        };
        let text_width = (width - indent - gutter_w).max(px(1.));
        let mut shape_width = if alert_line.is_some() {
            (text_width - px(96. * self.scale.text_scale)).max(px(40.))
        } else {
            text_width
        };

        let last_row_of_line = if prewrapped {
            row_span.range.end == line_end
        } else {
            row == rows.first(line + 1).saturating_sub(1)
        };
        let first_row_of_line = if prewrapped {
            row_span.range.start == line_start
        } else {
            row == rows.first(line)
        };
        // 源码模式严格对齐 Typora CodeMirror 源码视图：全篇等行距、无段落额外间距；
        // 实时模式的块间外边距由顶层 `BlockTree.gap_before` 统一承担。
        let gap_before = 0.0_f32;
        let pad_top = px(0.);
        let pad_bottom = px(0.);

        let current = self.editor.current_hit();
        let in_code = mode.is_source() && code_meta.is_some();
        let list_indent_hide = (!in_code && !empty_placeholder)
            .then_some(live_list_indent_hide)
            .flatten()
            .filter(|hide| hide.start >= start && hide.end <= span.end);
        let first_line_indent = if !mode.is_source()
            && self.markdown_settings.indent_first_line
            && !in_code
            && !segmented
            && !prewrapped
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
        let active_caret = if let Some(wrap) = picture_wrap {
            wrap.whitespace_caret
        } else if collapse_ws {
            syntax_live.and_then(|md| {
                let reveal_ctx = self.reveal_context(md, editor_focused);
                reveal::active_caret_for_ws(&reveal_ctx, self.active_reveal_freeze(), &span)
            })
        } else {
            None
        };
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
            prewrapped.hash(&mut hasher);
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

        let shape_entry = if let Some(entry) = cached {
            entry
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
                self.extract_code_tokens(code_meta, None, line, line_start, start, raw.len())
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
            if segmented {
                let mut natural = if projection.needs_rich_layout() {
                    shape_rich_row(&projection, px(100_000.), window)
                        .iter()
                        .map(|sub| {
                            if prewrapped {
                                sub.width()
                            } else {
                                sub.chunks.last().map_or(px(0.), |chunk| chunk.x_end)
                            }
                        })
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
                if !prewrapped
                    && (!projection.code_spans().is_empty()
                        || !projection.key_spans.is_empty()
                        || !projection.footnote_spans.is_empty()
                        || !projection.bg_pill_spans().is_empty())
                {
                    natural += px(8.);
                }
                shape_width =
                    if prewrapped { natural } else { natural.ceil() }.clamp(px(1.), shape_width);
                shape_key.width = f32::from(shape_width).to_bits();
            }
            self.shape_or_cached_row(
                start,
                shape_key,
                (!prewrapped).then_some(shape_width),
                projection,
                window,
            )
        };
        // 行内图片把一行拆成多个横向文本分片，测量与命中必须使用同一宽度。
        let (width, text_width) = if segmented {
            (shape_width + indent + gutter_w, shape_width)
        } else {
            (width, text_width)
        };

        let line_height = shape_entry.projection.line_height;
        let font_size = shape_entry.projection.font_size;
        let height = if block_picture_line {
            px(0.)
        } else {
            shape_entry.layout.height(line_height)
        };

        let bullet_top_offset = match &shape_entry.layout {
            RowLayout::Rich(sublines) => sublines.first().map_or(px(0.), |sub| sub.extra_top),
            RowLayout::Wrapped(_) => px(0.),
        };
        let text_el = render_text_layer(&shape_entry, line_height);
        let preview_shape = shape_entry.clone();
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let focus_prepaint = focus.clone();
        let preserve_sel = self.preserve_active_selection;
        let readonly = self.readonly;
        let setext_line = syntax_live.is_some_and(|s| s.setext_underline(line_start));
        let heading_underline =
            should_draw_heading_underline(heading, last_row_of_line, setext_line);
        let caret_pos = Rc::new(Cell::new(None));
        let caret_pos_writer = caret_pos.clone();

        let bg_canvas = canvas(
            move |bounds, window, _| Geometry {
                bounds,
                shape: shape_entry,
                line_height,
                selection: super::resolve_selection_color(
                    focus_prepaint.is_focused(window),
                    preserve_sel,
                    &theme,
                ),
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
                geometry.paint_selection(selection, window);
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

        let bullet = show_bullet.then(|| {
            render_list_bullet(
                item_mark,
                item_depth,
                self.scale,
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
                selection: theme.states.sel.into(),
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
            .when(alert_badge.is_none(), |el| el.w(text_width))
            .when(alert_badge.is_some(), |el| el.flex_1().min_w(px(1.)))
            .h(height + extra_footnote_h)
            .when(block_picture_line, |el| el.overflow_hidden())
            .text_size(font_size)
            .line_height(line_height)
            .child(bg_canvas)
            .when(!block_picture_line, |el| el.child(text_el))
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

        let stack = if mode.is_source() {
            let number = (row == rows.first(line)).then_some(line + 1);
            render_source_row(number, gutter_w, line_height, pad_top, pad_bottom, inner, theme)
        } else {
            let task_box = if draw_list_marker {
                task_info.and_then(|(_, _, _, task_range, checked)| {
                    self.render_task_checkbox(
                        task_range,
                        checked,
                        pad_top,
                        bullet_top_offset,
                        line_height,
                        theme,
                        entity,
                    )
                })
            } else {
                None
            };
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

        let row_slot: AnyElement = if !mode.is_source() && !segmented {
            let mut col = div().flex().flex_col().w(text_width).child(stack);
            if let Some(syntax) = syntax_live {
                col = picture::append_picture_decorations(
                    self,
                    col,
                    span.clone(),
                    &revealed,
                    text_width,
                    theme,
                    syntax,
                    entity,
                    false,
                    measure_only,
                    cx,
                );
            }
            col.into_any_element()
        } else {
            stack
        };

        let line_row = div()
            .flex()
            .w(width)
            .child(div().w(indent).flex_shrink_0())
            .child(row_slot);
        let top_pad = if mode.is_source() && row == 0 && !segmented {
            self.typewriter_padding(self.cached_viewport_h.get()).0 + gap_before
        } else {
            gap_before
        };
        let mut content = if segmented {
            div()
                .flex()
                .flex_col()
                .items_start()
                .flex_shrink_0()
                .w(width)
                .child(line_row)
        } else {
            div()
                .flex()
                .flex_col()
                .items_center()
                .w_full()
                .when(top_pad > 0., |el| el.pt(px(top_pad)))
                .child(line_row)
        };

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
                selection: theme.states.sel.into(),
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
        let active_caret = syntax_live.and_then(|md| {
            let reveal_ctx = self.reveal_context(md, editor_focused);
            reveal::active_caret_for_ws(&reveal_ctx, self.active_reveal_freeze(), &span)
        });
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
            self.shape_or_cached_row(start, shape_key, Some(width), projection, window)
        };
        let line_height = shape_entry.projection.line_height;
        let font_size = shape_entry.projection.font_size;
        let height = shape_entry.layout.height(line_height);
        let text_el = render_text_layer(&shape_entry, line_height);
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let focus_prepaint = focus.clone();
        let preserve_sel = self.preserve_active_selection;
        let readonly = self.readonly;
        let caret_pos = Rc::new(Cell::new(None));
        let caret_pos_writer = caret_pos.clone();

        let bg_canvas = canvas(
            move |bounds, window, _| Geometry {
                bounds,
                shape: shape_entry,
                line_height,
                selection: super::resolve_selection_color(
                    focus_prepaint.is_focused(window),
                    preserve_sel,
                    &theme,
                ),
            },
            move |_, geometry, window, _| {
                geometry.paint_code_pills(&theme, window);
                geometry.paint_bg_spans(window);
                geometry.paint_selection(selection, window);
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
    /// 轻量构建统一源码卡片内的单行排版与交互元素（不绘制卡片外壳、边框或工具条）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_code_line_row(
        &self,
        row: usize,
        line: usize,
        ctx: CodeLineContext,
        text_width: Pixels,
        theme: Theme,
        measure_only: bool,
        window: &mut Window,
    ) -> BuiltCodeLine {
        let (doc, selection) = self.editor.view();
        let rows = self.editor.view_rows();
        let (_, mut span) = rows.range(doc, row);
        let start = span.start;
        if ctx.empty_placeholder {
            span = start..start;
        }
        let line_start = doc.line_start(line);
        let active = rows.row(doc, selection.head) == row;
        let caret_on = !self.readonly && self.editor.caret_on;
        let mode = self.editor.mode();
        let syntax = self.editor.view_syntax();
        let editor_focused = self.is_edit_focused(window);
        let shape_width = if ctx.no_wrap {
            px(100_000.)
        } else {
            text_width
        };
        let current = self.editor.current_hit();
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);

        let row_hash = {
            let mut hasher = DefaultHasher::new();
            0xfdu8.hash(&mut hasher);
            for hit in hits_in_row(&self.editor.hits, span.clone()) {
                hit.start.hash(&mut hasher);
                hit.end.hash(&mut hasher);
                (current.as_ref() == Some(hit)).hash(&mut hasher);
            }
            ctx.empty_placeholder.hash(&mut hasher);
            ctx.no_wrap.hash(&mut hasher);
            ctx.highlight.hash(&mut hasher);
            hasher.finish()
        };

        let shape_key = ShapeKey {
            revision: doc.revision(),
            generation: self.editor.generation,
            parsed_revision: self.editor.parsed_revision,
            parsed_generation: self.editor.parsed_generation,
            width: f32::from(shape_width).to_bits(),
            text_scale_bits: self.scale.text_scale.to_bits(),
            end: span.end,
            row_hash,
            source: false,
            in_code: true,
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
            let raw = if ctx.empty_placeholder {
                String::new()
            } else {
                doc.slice(span.clone())
            };
            let row_hits: Vec<Range<usize>> = hits_in_row(&self.editor.hits, span.clone())
                .cloned()
                .collect();
            let code_tokens = if !raw.is_empty() {
                match ctx.highlight {
                    SourceCardHighlight::CodeBlock(block_start) => {
                        let code_meta = syntax.and_then(|s| s.code_block_at(block_start));
                        self.extract_code_tokens(code_meta, None, line, line_start, start, raw.len())
                    }
                    SourceCardHighlight::HtmlBlock(html_start) => {
                        let html_meta = syntax.and_then(|s| s.html_block_at(html_start));
                        self.extract_code_tokens(None, html_meta, line, line_start, start, raw.len())
                    }
                    SourceCardHighlight::Plain => Vec::new(),
                }
            } else {
                Vec::new()
            };
            let proj_opts = ProjectionOptions {
                show_br_tags: false,
                collapse_whitespace: false,
                merge_soft_breaks: false,
                first_line_indent: px(0.),
                active_caret: None,
            };
            let projection = Projection::new_with_options(
                raw.as_str(),
                start,
                syntax,
                &[],
                marked,
                mode,
                true,
                &code_tokens,
                None,
                None,
                None,
                &theme,
                self.scale,
                &row_hits,
                current.as_ref(),
                proj_opts,
            );
            self.shape_or_cached_row(start, shape_key, Some(shape_width), projection, window)
        };

        let line_height = shape_entry.projection.line_height;
        let font_size = shape_entry.projection.font_size;
        let row_height = shape_entry.layout.height(line_height);
        let natural_w = if ctx.no_wrap {
            f32::from(shape_entry.layout.max_line_width()) + 20.0
        } else {
            f32::from(text_width)
        };
        let active_caret_x = if ctx.no_wrap
            && !self.readonly
            && editor_focused
            && active
            && selection.range().is_empty()
            && !measure_only
        {
            let probe = Geometry {
                bounds: Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(natural_w.max(f32::from(text_width))), row_height),
                ),
                shape: shape_entry.clone(),
                line_height,
                selection: theme.states.sel.into(),
            };
            probe.position(selection.head).map(|pt| f32::from(pt.x))
        } else {
            None
        };

        let text_layer = render_text_layer(&shape_entry, line_height);
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let focus_prepaint = focus.clone();
        let preserve_sel = self.preserve_active_selection;
        let readonly = self.readonly;
        let caret_pos = Rc::new(Cell::new(None));
        let caret_pos_writer = caret_pos.clone();

        let bg_canvas = canvas(
            move |bounds, window, _| Geometry {
                bounds,
                shape: shape_entry,
                line_height,
                selection: super::resolve_selection_color(
                    focus_prepaint.is_focused(window),
                    preserve_sel,
                    &theme,
                ),
            },
            move |_bounds, geometry, window, _| {
                geometry.paint_bg_spans(window);
                geometry.paint_selection(selection, window);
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

        let text_el = div()
            .id(("code-line", row))
            .relative()
            .w_full()
            .h(row_height)
            .text_size(font_size)
            .line_height(line_height)
            .child(bg_canvas)
            .child(text_layer)
            .child(caret_canvas)
            .into_any_element();

        BuiltCodeLine {
            row_height,
            line_height,
            line_number: ctx.line_number,
            text_el,
            natural_w,
            active_caret_x,
        }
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
        let Some(syntax) = syntax_live else {
            return Vec::new();
        };
        let ctx = self.reveal_context(syntax, editor_focused);
        let freeze = self.active_reveal_freeze();
        reveal::resolve_line_reveals(&ctx, freeze, line, start, line_start, span, empty_placeholder)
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
            if block.fenced && (line_start < block.content.start || line_start >= block.content.end) {
                return Vec::new();
            }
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
        wrap_width: Option<Pixels>,
        mut projection: Projection,
        window: &Window,
    ) -> Rc<ShapeEntry> {
        let bg_spans = extract_bg_spans(&mut projection);
        let layout = if projection.needs_rich_layout() {
            RowLayout::Rich(shape_rich_row(
                &projection,
                wrap_width.unwrap_or(px(100_000.)),
                window,
            ))
        } else {
            let lines = window
                .text_system()
                .shape_text(
                    projection.display.clone(),
                    projection.font_size,
                    &projection.runs,
                    wrap_width,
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
    pub(super) fn render_task_checkbox(
        &self,
        task_range: Range<usize>,
        checked: bool,
        pad_top: Pixels,
        top_offset: Pixels,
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
        let ts = self.scale.text_scale;
        let gutter = layout::ListGutterMetrics::for_scale(self.scale);
        let hit_size = gutter.checkbox_hit;
        let box_base = gutter.checkbox_box;
        let left_offset = gutter.checkbox_left_offset;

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
                let box_size = px(box_base) * box_scale;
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
                        Corners::all(px(4.0 * ts)),
                        transparent_black(),
                        px(1.4 * ts),
                        border_color,
                        BorderStyle::default(),
                    ));
                }
                if fill_t > 0.001 {
                    window.paint_quad(
                        fill(square, fade(theme.accent.primary, fill_t))
                            .corner_radii(Corners::all(px(4.0 * ts))),
                    );
                }
                if check_opacity > 0.01 {
                    let icon = px(9.0 * ts) * check_scale;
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
            .left(px(left_offset))
            .top(pad_top + top_offset + (line_height - px(hit_size)) * 0.5)
            .w(px(hit_size))
            .h(px(hit_size))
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
        } else if self.readonly {
            let label = tip.raw_label.clone();
            let text: SharedString = format!("未找到脚注 [^{label}] 的定义").into();
            let run = TextRun {
                len: text.len(),
                font: font(theme.font()),
                color: theme.text.secondary.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            (text, vec![run], Vec::new(), Vec::new(), None)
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

#[allow(clippy::too_many_arguments)]
pub(super) fn render_rich_cell(
    table_start: usize,
    cell_id: crate::features::table::Cell,
    projection: &Projection,
    selection: Option<Range<usize>>,
    sel_color: Hsla,
    caret: Option<(usize, bool)>,
    width: Pixels,
    alignment: pumice_core::Alignment,
    cell_layouts: Option<std::rc::Rc<std::cell::RefCell<std::collections::HashMap<(usize, crate::features::table::Cell), super::CachedCellLayout>>>>,
    render_epoch: u64,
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
    let selected_code_bg =
        Hsla::from(theme.markdown.inline_code_bg).blend(sel_color.opacity(0.65));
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
                        render_epoch,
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
    let shape = Rc::clone(shape);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| match &shape.layout {
            RowLayout::Rich(sublines) => {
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
            }
            RowLayout::Wrapped(lines) => {
                let mut y = bounds.top();
                for line in lines {
                    let _ = line.paint(
                        point(bounds.left(), y),
                        line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                    y += line.size(line_height).height;
                }
            }
        },
    )
    .size_full()
    .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnorderedBulletKind {
    Disc,
    Circle,
    Square,
}

/// 无序列表项目符号层级映射：第 1 层实心圆，第 2 层空心圆，第 3 层及以上统一采用实心方块。
fn unordered_bullet_kind(item_depth: usize) -> UnorderedBulletKind {
    match item_depth {
        0 | 1 => UnorderedBulletKind::Disc,
        2 => UnorderedBulletKind::Circle,
        _ => UnorderedBulletKind::Square,
    }
}

/// 计算实时模式下当前行的列表嵌套深度与需隐藏的前导缩进区间。
/// 当该行是活跃的 `Shift+Enter` 临时软换行续行时，即使外层祖先列表项包裹导致
/// `item_depth_on_line` 返回小于真实层级的正数（如第 3 层后接第 2/3 层兄弟项时返回 1 或 2），
/// 仍优先按所属列表项对齐，避免光标向左跳偏。
#[allow(clippy::too_many_arguments)]
fn resolve_live_list_alignment(
    doc: &pumice_core::Document,
    syntax: &Markdown,
    line: usize,
    line_text: &str,
    line_start: usize,
    line_end: usize,
    is_soft_break_line: bool,
    marked: Option<&Range<usize>>,
) -> (usize, Option<Range<usize>>) {
    let parsed_depth = syntax.item_depth_on_line(line_start, line_text);
    let try_soft_align =
        is_soft_break_line || pumice_core::blocks::is_indented_list_blank_line(line_text);
    if try_soft_align
        && let Some((inherited_depth, hide)) =
            soft_break_list_alignment(doc, syntax, line, line_text, line_start, line_end, marked)
    {
        return (inherited_depth, Some(hide));
    }
    let hide = syntax.list_indent_hide_range(line_start, line_text);
    (parsed_depth, hide)
}

/// 当光标位于 `Shift+Enter` 刚创建的临时空白列表续行（含 IME 预编辑态）上时，
/// 按引用层级与 CommonMark 缩进列宽从上方所属列表项继承缩进层级与需隐藏的前导续行空白。
pub(super) fn soft_break_list_alignment(
    doc: &pumice_core::Document,
    syntax: &Markdown,
    line: usize,
    line_text: &str,
    line_start: usize,
    line_end: usize,
    marked: Option<&Range<usize>>,
) -> Option<(usize, Range<usize>)> {
    if line == 0 || line_text.is_empty() {
        return None;
    }
    if syntax.code_block_at(line_start).is_some() || syntax.html_block_at(line_start).is_some() {
        return None;
    }
    let (prefix_text, hide_end) = if let Some(m) = marked
        && m.start >= line_start
        && m.end <= line_end
    {
        if m.end != line_end {
            return None;
        }
        (&line_text[..m.start - line_start], m.start)
    } else {
        (line_text, line_end)
    };
    if prefix_text.is_empty() {
        return None;
    }
    let (cur_quote_depth, cur_indent, hide) =
        if prefix_text.bytes().all(|b| b == b' ' || b == b'\t') {
            (0usize, prefix_text, line_start..hide_end)
        } else if let Some(pre) = pumice_core::parse_prefix(prefix_text)
            && pre.marker.is_empty()
            && !pre.quote.is_empty()
            && !pre.indent.is_empty()
            && !pre.has_content
        {
            let qd = pumice_core::list::quote_depth_of(&pre.quote);
            (
                qd,
                &prefix_text[pre.quote.len()..],
                (line_start + pre.quote.len())..hide_end,
            )
        } else {
            return None;
        };
    let cur_indent_cols = pumice_core::list::indent_columns_cm(cur_indent);
    if cur_indent_cols == 0 {
        return None;
    }

    let mut scan = line;
    while scan > 0 {
        scan -= 1;
        let ps = doc.line_start(scan);
        let pe = doc.line_end(scan);
        let ptext = doc.slice(ps..pe);
        let p_pre = pumice_core::parse_prefix(&ptext);
        let p_quote_depth = p_pre
            .as_ref()
            .map_or(0, |pre| pumice_core::list::quote_depth_of(&pre.quote));
        if cur_quote_depth == 0 {
            if ptext.trim().is_empty() {
                if ptext.is_empty() {
                    break;
                }
                continue;
            }
            if p_quote_depth != 0 {
                break;
            }
        } else {
            if p_quote_depth != cur_quote_depth {
                break;
            }
            if let Some(pre) = p_pre.as_ref()
                && pre.marker.is_empty()
                && !pre.has_content
            {
                if pre.indent.is_empty() {
                    break;
                }
                continue;
            }
        }
        let depth = syntax.item_depth_on_line(ps, &ptext);
        if depth == 0 {
            break;
        }
        if let Some(pre) = p_pre.as_ref()
            && !pre.marker.is_empty()
        {
            if pumice_core::list::indent_columns_cm(&pre.indent) < cur_indent_cols {
                return Some((depth, hide));
            }
            continue;
        }
        let p_after_quote = if cur_quote_depth == 0 {
            ptext.as_str()
        } else if let Some(pre) = p_pre.as_ref() {
            &ptext[pre.quote.len()..]
        } else {
            break;
        };
        let p_ws_len = p_after_quote
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let p_indent_cols = pumice_core::list::indent_columns_cm(&p_after_quote[..p_ws_len]);
        if p_indent_cols <= cur_indent_cols {
            return Some((depth, hide));
        }
    }
    None
}

pub(super) fn render_list_bullet(
    item_mark: Option<&pumice_core::ItemMark>,
    item_depth: usize,
    scale: crate::ui::theme::EditorScale,
    line_height: Pixels,
    font_size: Pixels,
    top_offset: Pixels,
    theme: Theme,
) -> Div {
    let ordered = item_mark.is_some_and(|mark| mark.ordered);
    let gutter = layout::ListGutterMetrics::for_scale(scale);
    let slot = gutter.slot_w;
    let container = div()
        .absolute()
        .left(px(-slot))
        .top(top_offset)
        .w(px(slot))
        .h(line_height)
        .flex()
        .items_center()
        .justify_end()
        .pr(if ordered {
            px(gutter.ordered_gap(f32::from(font_size)))
        } else {
            px(gutter.bullet_gap)
        });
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
        let disc_size = (font_size * 0.42).round().max(px(5.));
        let square_size = (font_size * 0.39).round().max(px(4.5));
        let bullet = match unordered_bullet_kind(item_depth) {
            UnorderedBulletKind::Disc => div()
                .size(disc_size)
                .rounded_full()
                .bg(theme.text.secondary),
            UnorderedBulletKind::Circle => div()
                .size(disc_size)
                .rounded_full()
                .border(px(1.25))
                .border_color(theme.text.secondary),
            UnorderedBulletKind::Square => div()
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

/// 分片边界由右侧文本接管，显示行末尾仍可在最后一个文本分片显示光标。
fn segment_owns_caret(span: &Range<usize>, row_end: usize, head: usize) -> bool {
    span.contains(&head) || head == span.end && head == row_end
}

#[cfg(test)]
mod tests {
    use gpui::{Hsla, TextRun, font, hsla};

    use super::{apply_selection_to_runs, segment_owns_caret, word_bounds_at};

    #[test]
    fn inline_picture_segments_have_one_caret_at_each_boundary() {
        let segments = [0..4, 4..12, 12..18];
        for (head, owner) in [(4, 1), (12, 2), (18, 2)] {
            let owners: Vec<_> = segments.iter().enumerate()
                .filter(|(_, span)| segment_owns_caret(span, 18, head))
                .map(|(index, _)| index)
                .collect();
            assert_eq!(owners, [owner]);
        }
    }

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

    #[test]
    fn unordered_bullet_kind_uses_solid_square_from_third_level_onward() {
        use super::{UnorderedBulletKind as K, unordered_bullet_kind};
        assert_eq!(unordered_bullet_kind(1), K::Disc);
        assert_eq!(unordered_bullet_kind(2), K::Circle);
        for depth in 3..=12 {
            assert_eq!(
                unordered_bullet_kind(depth),
                K::Square,
                "无序列表第 {depth} 层应使用实心方块"
            );
        }
    }

    #[test]
    fn soft_break_list_alignment_inherits_depth_only_for_indented_list_continuations() {
        use super::soft_break_list_alignment;

        // 1. 深层嵌套列表（4 层）Shift+Enter 后的空白续行继承深度 4 并隐藏全部续行缩进。
        let deep = "- a\n  - b\n    - c\n      - d\n        ";
        let doc = pumice_core::Document::new(deep);
        let md = pumice_core::Markdown::parse(deep);
        let ls = doc.line_start(4);
        let le = doc.line_end(4);
        assert_eq!(
            soft_break_list_alignment(&doc, &md, 4, &doc.slice(ls..le), ls, le, None),
            Some((4, ls..le))
        );

        // 2. 有序列表 Shift+Enter 后的空白续行继承深度 1。
        let ol = "1. 第一项\n   \n2. 第二项";
        let doc_ol = pumice_core::Document::new(ol);
        let md_ol = pumice_core::Markdown::parse(ol);
        let ls = doc_ol.line_start(1);
        let le = doc_ol.line_end(1);
        assert_eq!(
            soft_break_list_alignment(&doc_ol, &md_ol, 1, &doc_ol.slice(ls..le), ls, le, None),
            Some((1, ls..le))
        );

        // 3. 引用内列表 Shift+Enter 后的 `>   ` 续行继承深度 1 且仅隐藏 `> ` 之后的缩进空白。
        let ql = "> - item\n>   ";
        let doc_ql = pumice_core::Document::new(ql);
        let md_ql = pumice_core::Markdown::parse(ql);
        let ls = doc_ql.line_start(1);
        let le = doc_ql.line_end(1);
        assert_eq!(
            soft_break_list_alignment(&doc_ql, &md_ql, 1, &doc_ql.slice(ls..le), ls, le, None),
            Some((1, (ls + 2)..le))
        );

        // 4. Ctrl+Enter 插入的独立空段落（`"- a\n\n"`）无缩进空白，不继承列表层级。
        let ctrl_enter = "- a\n\n";
        let doc_ce = pumice_core::Document::new(ctrl_enter);
        let md_ce = pumice_core::Markdown::parse(ctrl_enter);
        let ls = doc_ce.line_start(2);
        let le = doc_ce.line_end(2);
        assert_eq!(
            soft_break_list_alignment(&doc_ce, &md_ce, 2, &doc_ce.slice(ls..le), ls, le, None),
            None
        );
    }

    #[test]
    fn resolve_live_list_alignment_fixes_nested_soft_break_with_following_siblings_and_ime() {
        use super::resolve_live_list_alignment;

        // 1. 第 3 层无序列表后接同级第 3 层兄弟项：解析深度因外层包裹为 2，软换行必须仍对齐到 3。
        let l3_same_sib = "- a\n  - b\n    - c\n      \n    - d";
        let doc = pumice_core::Document::new(l3_same_sib);
        let md = pumice_core::Markdown::parse(l3_same_sib);
        let ls = doc.line_start(3);
        let le = doc.line_end(3);
        let line_text = doc.slice(ls..le);
        assert_eq!(md.item_depth_on_line(ls, &line_text), 2);
        assert_eq!(
            resolve_live_list_alignment(&doc, &md, 3, &line_text, ls, le, true, None),
            (3, Some(ls..le))
        );
        // 可见的纯缩进列表空续行（含多次 Shift+Enter 产生的上方可见空段）同样对齐到真实嵌套深度 3。
        assert_eq!(
            resolve_live_list_alignment(&doc, &md, 3, &line_text, ls, le, false, None),
            (3, Some(ls..le))
        );

        // 2. 第 3 层与第 4 层无序列表后接第 2 层外层兄弟项：解析深度为 1，软换行必须分别对齐到 3 与 4。
        let l3_outer_sib = "- a\n  - b\n    - c\n      \n  - b2";
        let doc3 = pumice_core::Document::new(l3_outer_sib);
        let md3 = pumice_core::Markdown::parse(l3_outer_sib);
        let ls3 = doc3.line_start(3);
        let le3 = doc3.line_end(3);
        let text3 = doc3.slice(ls3..le3);
        assert_eq!(md3.item_depth_on_line(ls3, &text3), 1);
        assert_eq!(
            resolve_live_list_alignment(&doc3, &md3, 3, &text3, ls3, le3, true, None),
            (3, Some(ls3..le3))
        );

        let l4_outer_sib = "- a\n  - b\n    - c\n      - d\n        \n  - b2";
        let doc4 = pumice_core::Document::new(l4_outer_sib);
        let md4 = pumice_core::Markdown::parse(l4_outer_sib);
        let ls4 = doc4.line_start(4);
        let le4 = doc4.line_end(4);
        let text4 = doc4.slice(ls4..le4);
        assert_eq!(md4.item_depth_on_line(ls4, &text4), 1);
        assert_eq!(
            resolve_live_list_alignment(&doc4, &md4, 4, &text4, ls4, le4, true, None),
            (4, Some(ls4..le4))
        );

        // 3. 第 2 层后接第 2 层兄弟项、连续两次 Shift+Enter、Tab 缩进与含 `>` 字符正文。
        let l2_sib = "- a\n  - b\n    \n  - b2";
        let doc2 = pumice_core::Document::new(l2_sib);
        let md2 = pumice_core::Markdown::parse(l2_sib);
        let ls2 = doc2.line_start(2);
        let le2 = doc2.line_end(2);
        assert_eq!(
            resolve_live_list_alignment(&doc2, &md2, 2, &doc2.slice(ls2..le2), ls2, le2, true, None),
            (2, Some(ls2..le2))
        );

        let dbl_sb = "- a\n  - b\n    - c > d\n      \n      \n  - b2";
        let doc_dbl = pumice_core::Document::new(dbl_sb);
        let md_dbl = pumice_core::Markdown::parse(dbl_sb);
        let ls_dbl = doc_dbl.line_start(4);
        let le_dbl = doc_dbl.line_end(4);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_dbl,
                &md_dbl,
                4,
                &doc_dbl.slice(ls_dbl..le_dbl),
                ls_dbl,
                le_dbl,
                true,
                None
            ),
            (3, Some(ls_dbl..le_dbl))
        );

        let tab_l3 = "- a\n\t- b\n\t\t- c\n\t\t\t\n\t- b2";
        let doc_tab = pumice_core::Document::new(tab_l3);
        let md_tab = pumice_core::Markdown::parse(tab_l3);
        let ls_tab = doc_tab.line_start(3);
        let le_tab = doc_tab.line_end(3);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_tab,
                &md_tab,
                3,
                &doc_tab.slice(ls_tab..le_tab),
                ls_tab,
                le_tab,
                true,
                None
            ),
            (3, Some(ls_tab..le_tab))
        );

        // 4. 有序列表、任务列表与引用内第 3 层列表。
        let ol_l3 = "1. a\n   1. b\n      1. c\n         \n   2. b2";
        let doc_ol = pumice_core::Document::new(ol_l3);
        let md_ol = pumice_core::Markdown::parse(ol_l3);
        let ls_ol = doc_ol.line_start(3);
        let le_ol = doc_ol.line_end(3);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_ol,
                &md_ol,
                3,
                &doc_ol.slice(ls_ol..le_ol),
                ls_ol,
                le_ol,
                true,
                None
            ),
            (3, Some(ls_ol..le_ol))
        );

        let task_l3 = "- [ ] a\n  - [ ] b\n    - [ ] c\n      \n  - [ ] b2";
        let doc_task = pumice_core::Document::new(task_l3);
        let md_task = pumice_core::Markdown::parse(task_l3);
        let ls_task = doc_task.line_start(3);
        let le_task = doc_task.line_end(3);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_task,
                &md_task,
                3,
                &doc_task.slice(ls_task..le_task),
                ls_task,
                le_task,
                true,
                None
            ),
            (3, Some(ls_task..le_task))
        );

        let quote_l3 = "> - a\n>   - b\n>     - c > d\n>       \n>   - b2";
        let doc_ql = pumice_core::Document::new(quote_l3);
        let md_ql = pumice_core::Markdown::parse(quote_l3);
        let ls_ql = doc_ql.line_start(3);
        let le_ql = doc_ql.line_end(3);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_ql,
                &md_ql,
                3,
                &doc_ql.slice(ls_ql..le_ql),
                ls_ql,
                le_ql,
                true,
                None
            ),
            (3, Some((ls_ql + 2)..le_ql))
        );

        // 5. IME 预编辑态：syntax 尚未重解析，但仍保持深度 3 并仅隐藏前导 6 空格。
        let ime_base = "- a\n  - b\n    - c\n      \n  - b2";
        let mut md_ime = pumice_core::Markdown::parse(ime_base);
        let insert_at = pumice_core::Document::new(ime_base).line_end(3);
        md_ime.shift_for_composition(insert_at, 0, 2);
        let doc_ime = pumice_core::Document::new(ime_base).overlay(insert_at..insert_at, "ni");
        let ls_ime = doc_ime.line_start(3);
        let le_ime = doc_ime.line_end(3);
        let marked = insert_at..(insert_at + 2);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_ime,
                &md_ime,
                3,
                &doc_ime.slice(ls_ime..le_ime),
                ls_ime,
                le_ime,
                true,
                Some(&marked)
            ),
            (3, Some(ls_ime..insert_at))
        );

        // 6. 外层续段（第 3 层之后隔空行回到第 1 层续段）按 Shift+Enter 保持深度 1，不误吸第 3 层；
        // 无空行时的 lazy continuation 本身归属第 3 层，则与上一行保持一致。
        let outer_cont = "- a\n  - b\n    - c\n\n  outer\n  \n- a2";
        let doc_oc = pumice_core::Document::new(outer_cont);
        let md_oc = pumice_core::Markdown::parse(outer_cont);
        assert_eq!(
            md_oc.item_depth_on_line(doc_oc.line_start(4), &doc_oc.slice(doc_oc.line_start(4)..doc_oc.line_end(4))),
            1
        );
        let ls_oc = doc_oc.line_start(5);
        let le_oc = doc_oc.line_end(5);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_oc,
                &md_oc,
                5,
                &doc_oc.slice(ls_oc..le_oc),
                ls_oc,
                le_oc,
                true,
                None
            ),
            (1, Some(ls_oc..le_oc))
        );

        // 7. 3x/4x Shift+Enter 时，上方非光标行的可见纯缩进空段（is_soft_break_line = false）同样对齐至真实嵌套深度。
        let multi_sb = "- a\n  - b\n    - c\n      \n      \n      \n  - b2";
        let doc_ms = pumice_core::Document::new(multi_sb);
        let md_ms = pumice_core::Markdown::parse(multi_sb);
        let ls_ms = doc_ms.line_start(4);
        let le_ms = doc_ms.line_end(4);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_ms,
                &md_ms,
                4,
                &doc_ms.slice(ls_ms..le_ms),
                ls_ms,
                le_ms,
                false,
                None
            ),
            (3, Some(ls_ms..le_ms))
        );
    }
}
