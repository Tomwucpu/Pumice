//! 原始 HTML 与多媒体块交互及上方源码/下方实时渲染状态管理。

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use pumice_core::{HtmlBlock, Selection};

use super::{
    EditorView,
    code_block,
    html_parse::{HtmlTree, parse_html_fragment},
    html_render::{
        HtmlSelectionSource, hit_html_link, hit_html_segments, open_html_link, render_html_tree,
    },
    layout,
    preview_state::{ERROR_GRACE_DELAY, PreviewState},
    source_reveal::{PREVIEW_GAP, RevealKind},
};
use crate::ui::theme::{Theme, metrics};

pub(super) type HtmlPreviewState = PreviewState<HtmlTree, String>;

const HTML_DRAG_THRESHOLD_PX: f32 = 4.0;

#[derive(Clone, Debug)]
pub(super) struct HtmlDragState {
    pub block_start: usize,
    pub press_pos: Point<Pixels>,
    pub anchor_rendered: Option<(usize, usize)>,
    pub head_rendered: Option<(usize, usize)>,
    pub anchor_src: Option<usize>,
    pub head_src: Option<usize>,
    pub dragged: bool,
    pub was_collapsed: bool,
}

impl EditorView {
    pub(super) fn html_block_at(&self, offset: usize) -> Option<&HtmlBlock> {
        let blocks = &self.editor.view_syntax()?.html_blocks;
        html_block_at_caret(blocks, offset)
    }

    pub(super) fn html_block_by_start(&self, start: usize) -> Option<&HtmlBlock> {
        self.editor
            .view_syntax()?
            .html_blocks
            .iter()
            .find(|block| block.range.start == start)
    }

    pub(super) fn editing_html(&self, block: &HtmlBlock, focused: bool) -> bool {
        if self.editor.source {
            return false;
        }
        let (_, selection) = self.editor.view();
        let range = selection.range();
        focused
            && (self.html_edit == Some(block.range.start)
                || (range.start >= block.range.start && range.end <= block.range.end))
    }

    /// 判断指定源码行是否处于编辑态或展开/收起动画中的 HTML 源码区。
    pub(super) fn html_source_at_line(&self, line: usize, focused: bool) -> Option<&HtmlBlock> {
        if self.editor.source {
            return None;
        }
        let doc = &self.editor.doc;
        let syntax = self.editor.view_syntax()?;
        let line_start = doc.line_start(line);
        let block = syntax.html_block_at(line_start).or_else(|| {
            let line_end = doc.line_end(line);
            syntax.html_blocks.iter().find(|b| {
                let first = doc.line_at(b.range.start);
                let last = doc.line_at(b.range.end.saturating_sub(1).max(b.range.start));
                line >= first && line <= last && b.range.start < line_end
            })
        })?;
        let active = self.html_edit == Some(block.range.start)
            || self.editing_html(block, focused)
            || self
                .source_reveals
                .borrow()
                .snapshot(RevealKind::Html, block.range.start)
                .is_some();
        active.then_some(block)
    }

    /// 估算 HTML 源码块自身的自然像素高度（用于展开动画首帧与高度表估算）。
    pub(super) fn estimate_html_source_height(
        &self,
        block: &HtmlBlock,
        content_width: f32,
    ) -> f32 {
        let doc = &self.editor.doc;
        let first = doc.line_at(block.range.start);
        let last = doc.line_at(block.range.end.saturating_sub(1).max(block.range.start));
        let total = last.saturating_sub(first) + 1;
        let gutter = layout::code_gutter_width(total);
        let code_w = (content_width - gutter - 48.0).max(80.0);
        let code_font = self.scale.code_font_size();
        let code_line = self.scale.code_line_height();
        let mut lines_h = 0.0f32;
        for line in first..=last {
            let (_, raw) = doc.line(line);
            lines_h += layout::estimate_wrapped_lines(&raw, code_w, code_font, true) * code_line;
        }
        lines_h.max(code_line) + metrics::CODE_PAD_TOP + metrics::CODE_PAD_BOTTOM
    }

    pub(super) fn estimate_html_block_height(
        &self,
        block: &HtmlBlock,
        content_width: f32,
    ) -> f32 {
        let (doc, _) = self.editor.view();
        let src = doc.slice(block.range.clone());
        let line_count = src.lines().count().max(1) as f32;
        let has_media = {
            let lower = src.to_ascii_lowercase();
            lower.contains("<video") || lower.contains("<audio") || lower.contains("<iframe")
        };
        let is_collapsed_details = {
            let trimmed = src.trim_start();
            let first_line = trimmed.lines().next().unwrap_or("");
            first_line.len() >= 9
                && first_line.starts_with('<')
                && first_line[1..].len() >= 7
                && first_line.as_bytes()[1..8].eq_ignore_ascii_case(b"details")
                && !pumice_core::is_details_expanded(
                    first_line,
                    block.range.start,
                    &self.editor.open_details,
                )
        };
        let preview_h = if is_collapsed_details {
            42.0 * self.scale.text_scale.max(0.85)
        } else if has_media {
            88.0 * self.scale.zoom_scale
        } else {
            (line_count * self.scale.body_line()).clamp(32.0, 260.0 * self.scale.text_scale.max(1.0))
        };

        let snap = self
            .source_reveals
            .borrow()
            .snapshot(RevealKind::Html, block.range.start);
        if let Some(snap) = snap {
            let source_h = snap
                .measured_height
                .unwrap_or_else(|| self.estimate_html_source_height(block, content_width));
            return source_h * snap.progress + PREVIEW_GAP * snap.progress + preview_h;
        }
        if self.html_edit == Some(block.range.start) {
            let source_h = self.estimate_html_source_height(block, content_width);
            return source_h + PREVIEW_GAP + preview_h;
        }
        preview_h
    }

    pub(super) fn open_html(
        &mut self,
        block_start: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let Some(block) = self.html_block_by_start(block_start).cloned() else {
            return;
        };
        cx.emit(super::EditorEvent::Interacted);
        self.math_edit = None;
        self.diagram_edit = None;
        self.emoji_edit = None;
        self.html_edit = Some(block_start);
        self.editor.focus.focus(window);
        self.editor.caret_on = true;
        let body = self.editor.doc.slice(block.range.clone());
        let caret = block.range.start + body.trim_end_matches(['\r', '\n']).len();
        self.editor.selection = Selection::caret(caret);
        self.editor.preferred_x.set(None);
        self.sync_source_reveals_for(RevealKind::Html, Some(block_start));
        cx.notify();
    }

    /// 编辑态 HTML 块的方向键越界退出：上/左越过首行、下/右越过末行时收起编辑并返回目标光标位置。
    pub(super) fn html_navigation_exit(
        &mut self,
        head: usize,
        direction: &str,
    ) -> Option<usize> {
        let block = self.html_block_at(head)?.clone();
        if !self.editing_html(&block, true) {
            return None;
        }
        let doc = &self.editor.doc;
        let row = doc.line_at(head);
        let first_line = doc.line_at(block.range.start);
        let last_line = doc.line_at(block.range.end.saturating_sub(1).max(block.range.start));
        let first_visible = self.live_content_start(first_line);
        let prev_line_end = || {
            self.next_visible_line(first_line, false)
                .map(|line| doc.line_end(line))
                .unwrap_or(block.range.start)
        };
        let next_line_start = || {
            self.next_visible_line(last_line, true)
                .map(|line| self.live_content_start(line))
                .unwrap_or(block.range.end)
        };
        let target = match direction {
            "up" if row <= first_line => prev_line_end(),
            "left" if row <= first_line && head <= first_visible => prev_line_end(),
            "down" if row >= last_line => next_line_start(),
            "right" if row >= last_line && head >= doc.line_end(last_line) => next_line_start(),
            _ => return None,
        };
        self.html_edit = None;
        Some(target)
    }

    pub(super) fn finish_html(&mut self, block_start: usize, cx: &mut Context<Self>) {
        let Some(block) = self.html_block_by_start(block_start).cloned() else {
            self.html_edit = None;
            return;
        };
        self.html_edit = None;
        self.sync_source_reveals_for(RevealKind::Html, None);
        let end_line = self
            .editor
            .doc
            .line_at(block.range.end.saturating_sub(1).max(block.range.start));
        if end_line + 1 < self.editor.doc.line_count() {
            let next = self.editor.doc.line_start(end_line + 1);
            self.editor.move_to(next, false);
            cx.notify();
        } else {
            let nl = self.newline();
            let end = self.editor.doc.len();
            self.replace_with_selection(end..end, nl, Selection::caret(end + nl.len()), cx);
        }
    }

    pub(super) fn schedule_html_error_wake(&mut self, cx: &mut Context<Self>) {
        if self.html_error_timer.is_some() {
            return;
        }
        let next_wait = {
            let previews = self.html_previews.borrow();
            previews
                .values()
                .filter_map(|state| {
                    state
                        .error
                        .as_ref()
                        .map(|(_, _, since)| ERROR_GRACE_DELAY.saturating_sub(since.elapsed()))
                })
                .filter(|wait| !wait.is_zero())
                .min()
        };
        let Some(wait) = next_wait else {
            return;
        };
        self.html_error_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(wait + Duration::from_millis(8))
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.html_error_timer = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn take_html_error_wake(&self) -> bool {
        self.html_error_wake_pending.replace(false)
    }

    fn hit_html_block_pos(
        &self,
        block_start: usize,
        position: Point<Pixels>,
        nearest: bool,
    ) -> (Option<(usize, usize)>, Option<usize>) {
        let Some(segments) = self.html_layouts.borrow().get(&block_start).cloned() else {
            return (None, None);
        };
        let segs = segments.borrow();
        let Some((seg_ix, off, rel_src)) = hit_html_segments(&segs, position, nearest) else {
            return (None, None);
        };
        let doc_src = rel_src.map(|rel| {
            self.editor
                .doc
                .floor_boundary((block_start + rel).min(self.editor.doc.len()))
        });
        (Some((seg_ix, off)), doc_src)
    }

    pub(super) fn begin_html_press(
        &mut self,
        block_start: usize,
        position: Point<Pixels>,
        was_collapsed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (anchor_rendered, anchor_src) = self.hit_html_block_pos(block_start, position, true);
        self.html_drag = Some(HtmlDragState {
            block_start,
            press_pos: position,
            anchor_rendered,
            head_rendered: anchor_rendered,
            anchor_src,
            head_src: anchor_src,
            dragged: false,
            was_collapsed,
        });
        self.editor.focus.focus(window);
        cx.notify();
    }

    pub(super) fn update_html_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(mut drag) = self.html_drag.take() else {
            return;
        };
        if !drag.dragged {
            let delta = position - drag.press_pos;
            if f32::from(delta.x).hypot(f32::from(delta.y)) < HTML_DRAG_THRESHOLD_PX {
                self.html_drag = Some(drag);
                return;
            }
            drag.dragged = true;
        }
        let (head_rendered, head_src) = self.hit_html_block_pos(drag.block_start, position, true);
        if head_rendered.is_some() {
            drag.head_rendered = head_rendered;
        }
        if head_src.is_some() {
            drag.head_src = head_src;
        }
        if !drag.was_collapsed
            && let (Some(a), Some(h)) = (drag.anchor_src, drag.head_src)
        {
            self.html_edit = Some(drag.block_start);
            self.editor.selection = Selection { anchor: a, head: h };
            self.editor.caret_on = true;
        }
        self.html_drag = Some(drag);
        cx.notify();
    }

    pub(super) fn finish_html_drag(
        &mut self,
        position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.html_drag.take() else {
            return;
        };
        if !drag.dragged {
            let link_url = position.and_then(|pos| {
                self.html_layouts
                    .borrow()
                    .get(&drag.block_start)
                    .and_then(|segments| hit_html_link(&segments.borrow(), pos))
            });
            if let Some(url) = link_url {
                open_html_link(self, &url, window, cx);
                return;
            }
            if drag.was_collapsed {
                self.open_html(drag.block_start, window, cx);
            } else if let Some(src) = drag.anchor_src {
                self.html_edit = Some(drag.block_start);
                self.editor.focus.focus(window);
                self.editor.caret_on = true;
                self.editor.selection = Selection::caret(src);
                self.editor.preferred_x.set(None);
                cx.notify();
            }
            return;
        }
        if let (Some(a), Some(h)) = (drag.anchor_src, drag.head_src)
            && (a != h || drag.anchor_rendered != drag.head_rendered)
        {
            cx.emit(super::EditorEvent::Interacted);
            self.math_edit = None;
            self.diagram_edit = None;
            self.emoji_edit = None;
            self.html_edit = Some(drag.block_start);
            self.editor.focus.focus(window);
            self.editor.caret_on = true;
            self.editor.selection = Selection {
                anchor: self.editor.doc.floor_boundary(a),
                head: self.editor.doc.floor_boundary(h),
            };
            self.editor.preferred_x.set(None);
            self.sync_source_reveals_for(RevealKind::Html, Some(drag.block_start));
        }
        cx.notify();
    }

    fn html_selection_for(&self, block: &HtmlBlock, focused: bool) -> HtmlSelectionSource {
        let block_start = block.range.start;
        if let Some(drag) = &self.html_drag
            && drag.block_start == block_start
            && drag.dragged
            && let (Some(anchor), Some(head)) = (drag.anchor_rendered, drag.head_rendered)
        {
            return HtmlSelectionSource::Drag { anchor, head };
        }
        if self.editing_html(block, focused) || self.html_edit == Some(block_start) {
            let (_, selection) = self.editor.view();
            let range = selection.range();
            let start = range.start.max(block_start).saturating_sub(block_start);
            let end = range.end.min(block.range.end).saturating_sub(block_start);
            if start < end {
                return HtmlSelectionSource::SourceRel(start..end);
            }
        }
        HtmlSelectionSource::None
    }

    pub(super) fn render_html_card(
        &self,
        block: &HtmlBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        focused: bool,
        cx: &App,
    ) -> AnyElement {
        let block_start = block.range.start;
        let (doc, _) = self.editor.view();
        let src = doc.slice(block.range.clone());
        let parsed = parse_html_fragment(&src);
        let hover_key: SharedString = format!("html:{block_start}").into();
        let hovered = self.hover.is_hovered(&hover_key);
        let copied = self.code_block.is_copied(block_start);
        let toolbar_visible = hovered || copied;

        let label = code_block::render_readonly_lang_label(
            "HTML",
            toolbar_visible,
            code_block::ToolbarSurface::FloatingPreview,
            theme,
        );
        let src_copy = src.clone();
        let copy_owner = entity.clone();
        let toolbar = code_block::render_block_toolbar(
            block_start,
            code_block::ToolbarScope::Card,
            Some(label),
            copied,
            toolbar_visible,
            code_block::ToolbarSurface::FloatingPreview,
            None,
            move |_, _, cx| {
                let text = src_copy.clone();
                copy_owner.update(cx, |this, cx| {
                    code_block::copy_code_text(this, block_start, text, cx);
                });
            },
        );

        let link_clicked = Rc::new(Cell::new(false));
        let avail_w = f32::from(width).max(64.0);
        let selection = self.html_selection_for(block, focused);
        let content = match parsed {
            Ok(tree) => {
                if !measure_only {
                    let mut previews = self.html_previews.borrow_mut();
                    let state = previews.entry(block_start).or_default();
                    state.record_key(&src);
                    state.last_good = Some(tree.clone());
                    state.last_good_key = Some(src.clone());
                    state.error = None;
                }
                let (el, layout_sink) = render_html_tree(
                    self,
                    entity,
                    &tree,
                    block_start,
                    avail_w,
                    theme,
                    measure_only,
                    selection,
                    link_clicked,
                    cx,
                );
                if !measure_only {
                    self.html_layouts.borrow_mut().insert(block_start, layout_sink);
                }
                el
            }
            Err(err) => {
                if !measure_only {
                    self.html_layouts.borrow_mut().remove(&block_start);
                }
                html_error_text(err, theme)
            }
        };

        let press_owner = entity.clone();
        let right_owner = entity.clone();

        let card = div()
            .id(("html-card", block_start))
            .w(width)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |event, win, cx| {
                cx.stop_propagation();
                press_owner.update(cx, |this, cx| {
                    this.begin_html_press(block_start, event.position, true, win, cx);
                });
            })
            .on_mouse_down(MouseButton::Right, move |event, win, cx| {
                cx.stop_propagation();
                let pos = event.position;
                right_owner.update(cx, |this, cx| {
                    this.handle_editor_right_click(
                        pos,
                        Some(super::context::ExplicitRightClickTarget::HtmlBlock(
                            block_start,
                        )),
                        win,
                        cx,
                    );
                });
            })
            .child(content);
        self.attach_preview_hover_toolbar(card, hover_key, entity, toolbar)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_html_live_preview(
        &self,
        block: &HtmlBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        focused: bool,
        reveal_progress: f32,
        clickable_to_open: bool,
        cx: &App,
    ) -> AnyElement {
        let block_start = block.range.start;
        let (doc, _) = self.editor.view();
        let src = doc.slice(block.range.clone());
        let empty_source = src.trim().is_empty();
        let parsed = parse_html_fragment(&src);

        let (stale_good, compact_error): (Option<HtmlTree>, Option<String>) = if empty_source {
            if !measure_only {
                self.html_previews.borrow_mut().remove(&block_start);
            }
            (None, None)
        } else {
            match &parsed {
                Ok(tree) => {
                    if !measure_only {
                        let mut previews = self.html_previews.borrow_mut();
                        let state = previews.entry(block_start).or_default();
                        state.record_key(&src);
                        state.last_good = Some(tree.clone());
                        state.last_good_key = Some(src.clone());
                        state.error = None;
                    }
                    (None, None)
                }
                Err(err) => {
                    let (last_good, show_error) = if measure_only {
                        let previews = self.html_previews.borrow();
                        let state = previews.get(&block_start);
                        let show = state
                            .and_then(|s| s.error.as_ref())
                            .is_some_and(|(err_key, _, since)| {
                                err_key == &src && since.elapsed() >= ERROR_GRACE_DELAY
                            });
                        (state.and_then(|s| s.last_good.clone()), show)
                    } else {
                        let mut previews = self.html_previews.borrow_mut();
                        let state = previews.entry(block_start).or_default();
                        state.record_key(&src);
                        let since = match &state.error {
                            Some((prev_key, _, since)) if prev_key == &src => *since,
                            _ => {
                                let now = Instant::now();
                                state.error = Some((src.clone(), err.clone(), now));
                                now
                            }
                        };
                        let show = since.elapsed() >= ERROR_GRACE_DELAY;
                        if !show {
                            self.html_error_wake_pending.set(true);
                        }
                        (state.last_good.clone(), show)
                    };
                    (last_good, show_error.then(|| err.clone()))
                }
            }
        };

        let link_clicked = Rc::new(Cell::new(false));
        let avail_w = f32::from(width).max(64.0);
        let selection = self.html_selection_for(block, focused);
        let body: AnyElement = match parsed {
            Ok(tree) => {
                let (el, layout_sink) = render_html_tree(
                    self,
                    entity,
                    &tree,
                    block_start,
                    avail_w,
                    theme,
                    measure_only,
                    selection,
                    link_clicked,
                    cx,
                );
                if !measure_only {
                    self.html_layouts.borrow_mut().insert(block_start, layout_sink);
                }
                el
            }
            Err(_) => {
                if let Some(tree) = stale_good {
                    let (el, layout_sink) = render_html_tree(
                        self,
                        entity,
                        &tree,
                        block_start,
                        avail_w,
                        theme,
                        measure_only,
                        selection,
                        link_clicked,
                        cx,
                    );
                    if !measure_only {
                        self.html_layouts.borrow_mut().insert(block_start, layout_sink);
                    }
                    let mut container = div().w_full().flex().flex_col().gap(px(6.)).child(el);
                    if let Some(err_msg) = compact_error {
                        container = container.child(html_error_text(err_msg, theme));
                    }
                    container.into_any_element()
                } else {
                    if !measure_only {
                        self.html_layouts.borrow_mut().remove(&block_start);
                    }
                    if let Some(err_msg) = compact_error {
                        html_error_text(err_msg, theme)
                    } else {
                        div().h_0().into_any_element()
                    }
                }
            }
        };

        let press_owner = entity.clone();
        let right_owner = entity.clone();
        let mut container = div()
            .id(("html-live-preview", block_start))
            .mt(px(PREVIEW_GAP * reveal_progress))
            .w(width)
            .flex()
            .flex_col()
            .gap(px(6.))
            .on_mouse_down(MouseButton::Left, move |event, win, cx| {
                cx.stop_propagation();
                press_owner.update(cx, |this, cx| {
                    this.begin_html_press(block_start, event.position, clickable_to_open, win, cx);
                });
            })
            .on_mouse_down(MouseButton::Right, move |event, win, cx| {
                cx.stop_propagation();
                let pos = event.position;
                right_owner.update(cx, |this, cx| {
                    this.handle_editor_right_click(
                        pos,
                        Some(super::context::ExplicitRightClickTarget::HtmlBlock(
                            block_start,
                        )),
                        win,
                        cx,
                    );
                });
            })
            .child(body);
        if clickable_to_open {
            container = container.cursor_pointer();
        }
        container.into_any_element()
    }
}

fn html_block_at_caret(blocks: &[HtmlBlock], offset: usize) -> Option<&HtmlBlock> {
    let index = blocks.partition_point(|block| block.range.start <= offset);
    let block = blocks.get(index.checked_sub(1)?)?;
    (offset <= block.range.end).then_some(block)
}

fn html_error_text(message: String, theme: Theme) -> AnyElement {
    div()
        .w_full()
        .text_size(px(12.5))
        .text_color(theme.accent.danger)
        .child(message)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use pumice_core::HtmlBlock;

    use super::html_block_at_caret;

    #[test]
    fn html_block_at_caret_includes_closing_tag_end() {
        let block = HtmlBlock { range: 10..64 };
        let blocks = [block.clone()];
        assert_eq!(html_block_at_caret(&blocks, 10), Some(&block));
        assert_eq!(html_block_at_caret(&blocks, 64), Some(&block));
        assert_eq!(html_block_at_caret(&blocks, 65), None);
    }
}
