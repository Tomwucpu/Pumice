//! Mermaid 图表卡片交互与源码编辑实时预览。

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use pumice_core::{CodeBlock, Document, Selection};

use super::{
    EditorView,
    code_block,
    diagram_render::{DiagramGraphic, DiagramKey, DiagramRenderer},
    diagram_vector,
    layout,
    offset::{ShiftRule, remap_offset_map, shift_offset_map, shift_option_offset},
    preview_state::{ERROR_GRACE_DELAY, PreviewState},
    source_reveal::{PREVIEW_GAP, RevealKind},
    state::{code_block_body_lines, code_block_copy_range},
};
use crate::ui::theme::{Theme, metrics};

/// 每个 Mermaid 代码块的编辑期保底预览状态（Stale-While-Revalidate）。
pub(super) type BlockPreviewState = PreviewState<DiagramGraphic, DiagramKey>;

/// 编辑器内 Mermaid 图表渲染器、编辑态与预览缓存的统一状态容器。
pub(super) struct DiagramFeatureState {
    pub(super) renderer: Rc<DiagramRenderer>,
    pub(super) watch: Option<Task<()>>,
    pub(super) edit: Option<usize>,
    pub(super) previews: RefCell<HashMap<usize, BlockPreviewState>>,
    pub(super) error_wake_pending: Cell<bool>,
    pub(super) error_timer: Option<Task<()>>,
}

impl DiagramFeatureState {
    pub(super) fn new(text_system: Arc<TextSystem>) -> Self {
        Self {
            renderer: Rc::new(DiagramRenderer::new(text_system)),
            watch: None,
            edit: None,
            previews: RefCell::new(HashMap::new()),
            error_wake_pending: Cell::new(false),
            error_timer: None,
        }
    }

    /// 文档替换编辑后按 `StickyLeft` 规则平移图表编辑态与预览缓存偏移。
    pub(super) fn on_edit(&mut self, range: &Range<usize>, inserted_len: usize) {
        shift_option_offset(&mut self.edit, range, inserted_len, ShiftRule::StickyLeft);
        shift_offset_map(
            &mut self.previews.borrow_mut(),
            range,
            inserted_len,
            ShiftRule::StickyLeft,
        );
    }

    pub(super) fn collect_history_previews(
        &self,
        doc: &Document,
        redo: bool,
    ) -> HashMap<usize, BlockPreviewState> {
        remap_offset_map(&self.previews.borrow(), |pos| doc.history_anchor(pos, redo))
    }

    pub(super) fn apply_history_previews(&self, previews: HashMap<usize, BlockPreviewState>) {
        *self.previews.borrow_mut() = previews;
    }

    pub(super) fn clear_edit_session(&mut self) {
        self.edit = None;
    }

    /// 切换/重载文档时清空全部文档级图表编辑与缓存态（保留后台渲染器线程句柄）。
    pub(super) fn reset_for_document(&mut self) {
        self.edit = None;
        self.previews.borrow_mut().clear();
        self.error_wake_pending.set(false);
        self.error_timer = None;
    }
}

impl EditorView {
    pub(super) fn is_mermaid_code_block(block: &CodeBlock) -> bool {
        block.fenced
            && block
                .language
                .as_deref()
                .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
    }

    pub(super) fn is_mermaid_code_block_enabled(&self, block: &CodeBlock) -> bool {
        self.markdown_options.diagram && Self::is_mermaid_code_block(block)
    }

    pub(super) fn mermaid_block_at(&self, offset: usize) -> Option<&CodeBlock> {
        self.editor
            .view_syntax()?
            .code_block_at(offset)
            .filter(|block| self.is_mermaid_code_block_enabled(block))
    }

    pub(super) fn mermaid_block_by_start(&self, start: usize) -> Option<&CodeBlock> {
        let syntax = self.editor.view_syntax()?;
        syntax
            .code_block_at(start)
            .filter(|block| self.is_mermaid_code_block_enabled(block))
    }

    pub(super) fn mermaid_key(&self, block: &CodeBlock, dark: bool) -> DiagramKey {
        let (doc, _) = self.editor.view();
        let copy_range = code_block_copy_range(doc, block);
        DiagramKey {
            source: doc.slice(copy_range),
            dark,
            theme: self.markdown_settings.mermaid_theme,
        }
    }

    pub(super) fn editing_diagram(&self, block: &CodeBlock, focused: bool) -> bool {
        if self.editor.source {
            return false;
        }
        if self.editor.current_hit_overlaps(&block.range) {
            return true;
        }
        let (_, selection) = self.editor.view();
        let range = selection.range();
        // 闭合围栏之后（如越界退到 `range.end`）不再视为块内编辑。
        let inside_end = block
            .close_line
            .as_ref()
            .map_or(block.range.end, |close| close.start);
        focused
            && (self.diagram.edit == Some(block.range.start)
                || (range.start >= block.range.start && range.end <= inside_end))
    }

    /// 估算 Mermaid 源码块自身的自然像素高度（用于展开首帧与高度表估算）。
    pub(super) fn estimate_mermaid_source_height(
        &self,
        block: &CodeBlock,
        content_width: f32,
    ) -> f32 {
        let doc = &self.editor.doc;
        let (first, last) = code_block_body_lines(doc, block);
        let code_font = self.scale.code_font_size();
        let code_line = self.scale.code_line_height();
        let mut h = if block.content.is_empty() {
            code_line
        } else {
            let total = last.saturating_sub(first) + 1;
            let gutter = layout::code_gutter_width(total);
            let code_w = (content_width - gutter - 48.0).max(80.0);
            let mut lines_h = 0.0f32;
            for line in first..=last {
                let (_, raw) = doc.line(line);
                lines_h += layout::estimate_wrapped_lines(
                    &raw,
                    code_w,
                    code_font,
                    true,
                ) * code_line;
            }
            lines_h.max(code_line)
        };
        h += metrics::CODE_PAD_TOP + metrics::CODE_PAD_BOTTOM;
        h
    }

    pub(super) fn estimate_mermaid_card_height(
        &self,
        block: &CodeBlock,
        content_width: f32,
        dark: bool,
    ) -> Option<f32> {
        let key = self.mermaid_key(block, dark);
        let disp_h = self
            .diagram.renderer
            .size_hint(&key)
            .or_else(|| {
                self.diagram.previews
                    .borrow()
                    .get(&block.range.start)
                    .and_then(|state| {
                        state
                            .last_good
                            .as_ref()
                            .map(|g| (g.width(), g.height()))
                    })
            })
            .map(|(nat_w, nat_h)| {
                fit_diagram_size(nat_w, nat_h, content_width, self.scale.zoom_scale).1
            });

        let snap = self
            .source_reveals
            .borrow()
            .snapshot(RevealKind::Mermaid, block.range.start);
        if let Some(snap) = snap {
            let source_h = snap
                .measured_height
                .unwrap_or_else(|| self.estimate_mermaid_source_height(block, content_width));
            let preview_h = disp_h.unwrap_or(0.0);
            let gap = if preview_h > 0.0 {
                PREVIEW_GAP * snap.progress
            } else {
                0.0
            };
            return Some(source_h * snap.progress + gap + preview_h);
        }
        if self.diagram.edit == Some(block.range.start) {
            let source_h = self.estimate_mermaid_source_height(block, content_width);
            let preview_h = disp_h.unwrap_or(0.0);
            let gap = if preview_h > 0.0 { PREVIEW_GAP } else { 0.0 };
            return Some(source_h + gap + preview_h);
        }
        disp_h
    }

    pub(super) fn open_diagram(
        &mut self,
        block_start: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let Some(block) = self.mermaid_block_by_start(block_start).cloned() else {
            return;
        };
        cx.emit(super::EditorEvent::Interacted);
        self.math.edit = None;
        self.diagram.edit = Some(block_start);
        self.editor.focus.focus(window);
        self.editor.caret_on = true;
        let caret = if block.content.is_empty() {
            block.close_line.as_ref().map_or(block.range.end, |c| c.start)
        } else {
            let body = self.editor.doc.slice(block.content.clone());
            block.content.start + body.trim_end_matches(['\r', '\n']).len()
        };
        self.editor.selection = Selection::caret(caret);
        self.editor.preferred_x.set(None);
        self.sync_source_reveals_for(RevealKind::Mermaid, Some(block_start));
        cx.notify();
    }

    /// 编辑态 Mermaid 块的方向键越界退出：上/左越过首行、下/右越过末行时收起编辑并返回目标光标位置。
    pub(super) fn mermaid_navigation_exit(
        &mut self,
        head: usize,
        direction: &str,
    ) -> Option<usize> {
        let block = self.mermaid_block_at(head)?.clone();
        if !self.editing_diagram(&block, true) {
            return None;
        }
        if matches!(direction, "up" | "down")
            && self.keyboard_visual_subline(head, direction == "down")
                .is_some_and(|offset| (block.content.start..=block.content.end).contains(&offset))
        {
            return None;
        }
        let doc = &self.editor.doc;
        let row = doc.line_at(head);
        let open = doc.line_at(block.open_line.start);
        let close = block.close_line.as_ref().map(|c| doc.line_at(c.start));
        let (first_body, last_body) = super::state::code_block_body_lines(doc, &block);
        let first_visible = self.live_content_start(first_body);
        let empty = block.content.is_empty();
        let prev_line_end = || {
            self.next_keyboard_line(open, false).map(|line| doc.line_end(line))
        };
        let next_line_start = || {
            close
                .and_then(|close_line| self.next_keyboard_line(close_line, true))
                .map(|line| self.live_content_start(line))
        };
        let target = match direction {
            "up" if row <= first_body => prev_line_end(),
            "left" if row <= first_body && head <= first_visible => prev_line_end(),
            "down" if row >= last_body => next_line_start(),
            "right"
                if row >= last_body
                    && if empty {
                        head >= doc.line_start(last_body)
                    } else {
                        head >= doc.line_end(last_body)
                    } =>
            {
                next_line_start()
            }
            _ => return None,
        };
        if target.is_some() {
            self.diagram.edit = None;
        }
        Some(target.unwrap_or(head))
    }

    pub(super) fn finish_diagram(&mut self, block_start: usize, cx: &mut Context<Self>) {
        let Some(block) = self.mermaid_block_by_start(block_start).cloned() else {
            self.diagram.edit = None;
            return;
        };
        self.diagram.edit = None;
        self.sync_source_reveals_for(RevealKind::Mermaid, None);
        let close_end = block.close_line.as_ref().map_or(block.range.end, |c| c.end);
        let close_line = self.editor.doc.line_at(close_end);
        self.move_out_after_block_line(close_line, cx);
    }

    pub(super) fn watch_diagrams(&mut self, cx: &mut Context<Self>) {
        if self.diagram.watch.is_some() || !self.diagram.renderer.pending() {
            return;
        }
        let notify = self.diagram.renderer.notifier();
        self.diagram.watch = Some(cx.spawn(async move |weak, cx| {
            loop {
                let notified = notify.notified();
                let still_pending = weak
                    .update(cx, |this, cx| {
                        let changed = this.diagram.renderer.poll();
                        if !changed.is_empty() && !this.editor.source {
                            let mut offsets = this.editor.view_syntax().map_or_else(Vec::new, |md| {
                                let (doc, _) = this.editor.view();
                                md.code_blocks
                                    .iter()
                                    .filter(|block| {
                                        Self::is_mermaid_code_block(block)
                                            && changed.iter().any(|key| {
                                                let copy = code_block_copy_range(doc, block);
                                                doc.slice(copy) == key.source
                                            })
                                    })
                                    .map(|block| block.range.start)
                                    .collect::<Vec<_>>()
                            });
                            // 连续快速输入期间，刚完成的前序在途帧（key 可能已落后当前源码）也立即晋升为保底预览并刷新画面。
                            {
                                let mut previews = this.diagram.previews.borrow_mut();
                                for (&block_start, state) in previews.iter_mut() {
                                    for key in &changed {
                                        if let Some(img) = this.diagram.renderer.peek_ok(key)
                                            && state.promote_if_newer(key, img)
                                        {
                                            offsets.push(block_start);
                                        }
                                    }
                                }
                            }
                            this.relayout_diagrams(offsets, cx);
                        }
                        if !changed.is_empty() {
                            this.refresh_lightbox(cx);
                        }
                        let pending = this.diagram.renderer.pending();
                        if !pending {
                            this.diagram.watch = None;
                        }
                        pending
                    })
                    .unwrap_or(false);
                if !still_pending {
                    break;
                }
                notified.await;
            }
        }));
    }

    pub(super) fn take_diagram_error_wake(&self) -> bool {
        self.diagram.error_wake_pending.replace(false)
    }

    pub(super) fn schedule_diagram_error_wake(&mut self, cx: &mut Context<Self>) {
        if self.diagram.error_timer.is_some() {
            return;
        }
        let next_wait = {
            let previews = self.diagram.previews.borrow();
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
        self.diagram.error_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(wait + Duration::from_millis(8))
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.diagram.error_timer = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn relayout_diagrams(
        &mut self,
        offsets: impl IntoIterator<Item = usize>,
        cx: &mut Context<Self>,
    ) {
        let offsets: Vec<_> = offsets.into_iter().collect();
        if offsets.is_empty() || self.editor.source {
            return;
        }
        let anchor = self.capture_viewport_anchor();
        let width = self.fallback_content_width();
        let mut items = Vec::new();
        for offset in offsets {
            items.push(self.editor.item_at(offset));
        }
        items.sort_unstable();
        items.dedup();
        let item_count = self.editor.list_len();
        for ix in items.into_iter().filter(|&ix| ix < item_count) {
            let estimate = self.estimate_item_height(ix, width);
            self.editor.heights.invalidate(ix, Some(estimate));
            self.editor.list.splice(ix..ix + 1, 1);
        }
        self.restore_viewport_anchor(anchor);
        cx.notify();
    }

    /// 折叠卡片与实时预览共用的 Mermaid 右上角工具条（mermaid 标签 + 灯箱预览 + 复制）。
    pub(super) fn mermaid_preview_toolbar(
        &self,
        block_start: usize,
        source: String,
        previewable: bool,
        theme: Theme,
        entity: &Entity<Self>,
        scope: code_block::ToolbarScope,
    ) -> AnyElement {
        let hover_key: SharedString = format!("mermaid:{block_start}").into();
        let hovered = self.hover.is_hovered(&hover_key);
        let copied = self.code_block.is_copied(block_start);
        let visible = hovered || copied;
        let label = code_block::render_readonly_lang_label(
            "mermaid",
            visible,
            code_block::ToolbarSurface::FloatingPreview,
            theme,
        );
        let preview_owner = entity.clone();
        let on_preview = previewable.then(|| {
            Box::new(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                preview_owner.update(cx, |this, cx| {
                    this.open_diagram_lightbox(block_start, window, cx);
                });
            }) as Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>
        });
        let copy_owner = entity.clone();
        code_block::render_block_toolbar(
            block_start,
            scope,
            Some(label),
            copied,
            visible,
            code_block::ToolbarSurface::FloatingPreview,
            on_preview,
            move |_, _, cx| {
                copy_owner.update(cx, |this, cx| {
                    code_block::copy_code_text(this, block_start, source.clone(), cx);
                });
            },
        )
    }

    pub(super) fn render_mermaid_card(
        &self,
        block: &CodeBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        scale_factor: f32,
    ) -> AnyElement {
        if !measure_only {
            self.diagram.renderer.set_scale_factor(scale_factor);
        }
        let block_start = block.range.start;
        let key = self.mermaid_key(block, theme.dark);
        let result = self.diagram.renderer.get(&key, !measure_only, false);
        let toolbar = self.mermaid_preview_toolbar(
            block_start,
            key.source.clone(),
            matches!(result, Some(Ok(_))),
            theme,
            entity,
            code_block::ToolbarScope::Card,
        );

        let empty_source = key.source.trim().is_empty();
        if empty_source && !measure_only {
            self.diagram.previews.borrow_mut().remove(&block_start);
        }
        if !measure_only {
            if let Some(Ok(ref img)) = result {
                let mut previews = self.diagram.previews.borrow_mut();
                let state = previews.entry(block_start).or_default();
                state.record_key(&key);
                state.last_good = Some(img.clone());
                state.last_good_key = Some(key.clone());
                state.error = None;
            } else if let Some(Err(_)) = result
                && let Some(state) = self.diagram.previews.borrow_mut().get_mut(&block_start)
            {
                state.error = None;
            }
        }
        let stale_good = if !empty_source && result.is_none() {
            self.diagram.previews
                .borrow()
                .get(&block_start)
                .and_then(|state| state.last_good.clone())
        } else {
            None
        };

        let avail_w = f32::from(width).max(16.0);
        let zoom_scale = self.scale.zoom_scale;
        let content: AnyElement = match result {
            Some(Ok(img)) => render_diagram_canvas(&img, avail_w, zoom_scale),
            Some(Err(err)) => diagram_error_text(err, theme),
            None => {
                if let Some(img) = stale_good {
                    render_diagram_canvas(&img, avail_w, zoom_scale)
                } else {
                    let hint_h = self
                        .diagram.renderer
                        .size_hint(&key)
                        .map(|(w, h)| fit_diagram_size(w, h, avail_w, zoom_scale).1)
                        .unwrap_or(68.0);
                    if empty_source {
                        div()
                            .w_full()
                            .h(px(hint_h))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(self.scale.body_size() * 0.85))
                            .text_color(theme.text.secondary)
                            .child("空 Mermaid 图表（点击输入源码）")
                            .into_any_element()
                    } else {
                        // 首次渲染中：不显示等待文案，仅按估算高度保留空白占位。
                        div().w_full().h(px(hint_h)).into_any_element()
                    }
                }
            }
        };

        let click_owner = entity.clone();
        let right_owner = entity.clone();

        // 未点击态无边框、无背景、无卡片内边距，直接按正文宽度等比呈现；悬停右上角淡入源码工具条。
        let card = div()
            .id(("mermaid-card", block_start))
            .w(width)
            .flex()
            .flex_col()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let pos = event.position;
                right_owner.update(cx, |this, cx| {
                    this.handle_editor_right_click(
                        pos,
                        Some(super::context::ExplicitRightClickTarget::DiagramBlock(
                            block_start,
                        )),
                        window,
                        cx,
                    );
                });
            })
            .on_click(move |_, win, cx| {
                click_owner.update(cx, |this, cx| {
                    this.open_diagram(block_start, win, cx);
                });
            })
            .child(content);
        self.attach_preview_hover_toolbar(
            card,
            format!("mermaid:{block_start}").into(),
            entity,
            toolbar,
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_mermaid_live_preview(
        &self,
        block: &CodeBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        scale_factor: f32,
        reveal_progress: f32,
        clickable_to_open: bool,
    ) -> AnyElement {
        if !measure_only {
            self.diagram.renderer.set_scale_factor(scale_factor);
        }
        let block_start = block.range.start;
        let key = self.mermaid_key(block, theme.dark);
        let result = self.diagram.renderer.get(&key, !measure_only, true);
        let previewable = matches!(result, Some(Ok(_)));

        let empty_source = key.source.trim().is_empty();
        let (stale_good, compact_error): (Option<DiagramGraphic>, Option<String>) = if empty_source {
            if !measure_only {
                self.diagram.previews.borrow_mut().remove(&block_start);
            }
            (None, None)
        } else {
            match &result {
                Some(Ok(img)) => {
                    if !measure_only {
                        let mut previews = self.diagram.previews.borrow_mut();
                        let state = previews.entry(block_start).or_default();
                        state.record_key(&key);
                        state.last_good = Some(img.clone());
                        state.last_good_key = Some(key.clone());
                        state.error = None;
                    }
                    (None, None)
                }
                Some(Err(err)) => {
                    let (last_good, show_error) = if measure_only {
                        let previews = self.diagram.previews.borrow();
                        let state = previews.get(&block_start);
                        let show = state
                            .and_then(|s| s.error.as_ref())
                            .is_some_and(|(err_key, _, since)| {
                                err_key == &key && since.elapsed() >= ERROR_GRACE_DELAY
                            });
                        (state.and_then(|s| s.last_good.clone()), show)
                    } else {
                        let mut previews = self.diagram.previews.borrow_mut();
                        let state = previews.entry(block_start).or_default();
                        state.record_key(&key);
                        let since = match &state.error {
                            Some((prev_key, _, since)) if prev_key == &key => *since,
                            _ => {
                                let now = Instant::now();
                                state.error = Some((key.clone(), err.clone(), now));
                                now
                            }
                        };
                        let show = since.elapsed() >= ERROR_GRACE_DELAY;
                        if !show {
                            self.diagram.error_wake_pending.set(true);
                        }
                        (state.last_good.clone(), show)
                    };
                    (last_good, show_error.then(|| err.clone()))
                }
                None => {
                    let last_good = if measure_only {
                        self.diagram.previews
                            .borrow()
                            .get(&block_start)
                            .and_then(|state| state.last_good.clone())
                    } else {
                        let mut previews = self.diagram.previews.borrow_mut();
                        let state = previews.entry(block_start).or_default();
                        state.record_key(&key);
                        state.last_good.clone()
                    };
                    (last_good, None)
                }
            }
        };

        let zoom_scale = self.scale.zoom_scale;
        let body: AnyElement = match result {
            Some(Ok(img)) => render_diagram_canvas(&img, f32::from(width), zoom_scale),
            Some(Err(_)) | None => {
                if let Some(img) = stale_good {
                    let mut container = div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .child(render_diagram_canvas(&img, f32::from(width), zoom_scale));
                    if let Some(err_msg) = compact_error {
                        container = container.child(diagram_error_text(err_msg, theme));
                    }
                    container.into_any_element()
                } else if let Some(err_msg) = compact_error {
                    diagram_error_text(err_msg, theme)
                } else if empty_source {
                    // 空源码编辑态不显示引导/等待文案。
                    div().h_0().into_any_element()
                } else {
                    // 首帧未就绪：不显示等待文案，仅按估算高度保留空白占位。
                    let hint_h = self
                        .diagram.renderer
                        .size_hint(&key)
                        .map(|(w, h)| fit_diagram_size(w, h, f32::from(width), zoom_scale).1)
                        .unwrap_or(0.0);
                    if hint_h > 0.0 {
                        div().w_full().h(px(hint_h)).into_any_element()
                    } else {
                        div().h_0().into_any_element()
                    }
                }
            }
        };

        let right_owner = entity.clone();
        let mut container = div()
            .id(("mermaid-live-preview", block_start))
            .mt(px(PREVIEW_GAP * reveal_progress))
            .w(width)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let pos = event.position;
                right_owner.update(cx, |this, cx| {
                    this.handle_editor_right_click(
                        pos,
                        Some(super::context::ExplicitRightClickTarget::DiagramBlock(
                            block_start,
                        )),
                        window,
                        cx,
                    );
                });
            })
            .child(body);
        if !empty_source {
            let toolbar = self.mermaid_preview_toolbar(
                block_start,
                key.source.clone(),
                previewable,
                theme,
                entity,
                code_block::ToolbarScope::LivePreview,
            );
            container = self.attach_preview_hover_toolbar(
                container,
                format!("mermaid:{block_start}").into(),
                entity,
                toolbar,
            );
        }
        if clickable_to_open {
            let click_owner = entity.clone();
            container = container.cursor_pointer().on_click(move |_, win, cx| {
                click_owner.update(cx, |this, cx| {
                    this.open_diagram(block_start, win, cx);
                });
            });
        }
        container.into_any_element()
    }
}

fn render_diagram_canvas(
    graphic: &DiagramGraphic,
    avail_w: f32,
    zoom_scale: f32,
) -> AnyElement {
    let (disp_w, disp_h) = fit_diagram_size(graphic.width(), graphic.height(), avail_w, zoom_scale);
    let paint_graphic = graphic.clone();
    div()
        .w_full()
        .flex()
        .justify_center()
        .items_start()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| match &paint_graphic {
                    DiagramGraphic::Vector(draw_list) => {
                        diagram_vector::paint_draw_list(draw_list, bounds, window, cx);
                    }
                    DiagramGraphic::Raster(img) => {
                        let _ = window.paint_image(
                            bounds,
                            Corners::default(),
                            img.image.clone(),
                            0,
                            false,
                        );
                    }
                },
            )
            .w(px(disp_w))
            .h(px(disp_h))
            .flex_shrink_0(),
        )
        .into_any_element()
}

fn diagram_error_text(message: String, theme: Theme) -> AnyElement {
    div()
        .w_full()
        .text_size(px(12.5))
        .text_color(theme.accent.danger)
        .child(message)
        .into_any_element()
}

/// 块级 Mermaid 图表最大纵向展示高度（超限等比缩小，灯箱预览仍可高清放大）。
const DIAGRAM_MAX_H: f32 = 3200.0;

fn fit_diagram_size(natural_w: f32, natural_h: f32, avail_w: f32, zoom_scale: f32) -> (f32, f32) {
    let zoom = if zoom_scale.is_finite() {
        f64::from(zoom_scale).max(0.25)
    } else {
        1.0
    };
    let nw = if natural_w.is_finite() {
        f64::from(natural_w).max(1.0)
    } else {
        1.0
    };
    let nh = if natural_h.is_finite() {
        f64::from(natural_h).max(1.0)
    } else {
        1.0
    };
    let scaled_w = nw * zoom;
    let scaled_h = nh * zoom;
    let max_w = if avail_w.is_finite() {
        f64::from(avail_w).max(64.0)
    } else {
        640.0
    };
    let max_h = (f64::from(DIAGRAM_MAX_H) * zoom).max(64.0);
    let fit = (max_w / scaled_w).min(max_h / scaled_h).min(1.0);
    ((scaled_w * fit).max(16.0) as f32, (scaled_h * fit).max(16.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::{DIAGRAM_MAX_H, fit_diagram_size};

    #[test]
    fn fit_diagram_size_caps_tall_diagrams_proportionally() {
        let (w, h) = fit_diagram_size(800.0, 12_800.0, 800.0, 1.0);
        assert!((h - DIAGRAM_MAX_H).abs() < 0.01);
        assert!((w - 200.0).abs() < 0.01);

        let (nw, nh) = fit_diagram_size(f32::NAN, f32::INFINITY, f32::NAN, f32::NAN);
        assert!(nw.is_finite() && nh.is_finite() && nw >= 16.0 && nh >= 16.0);
    }
}
