//! Mermaid 图表卡片交互与源码编辑实时预览。

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use pumice_core::{CodeBlock, Selection};

use super::{
    EditorView,
    code_block,
    diagram_render::{DiagramGraphic, DiagramKey},
    diagram_vector,
    state::code_block_copy_range,
};
use crate::ui::theme::{Theme, metrics};

const CARD_PAD_X: f32 = 16.0;
const CARD_PAD_Y: f32 = 14.0;
const ERROR_GRACE_DELAY: Duration = Duration::from_millis(350);

const MAX_RECENT_KEYS: usize = 16;

/// 每个 Mermaid 代码块的编辑期保底预览状态（Stale-While-Revalidate）。
#[derive(Clone, Default)]
pub(super) struct BlockPreviewState {
    pub last_good: Option<DiagramGraphic>,
    pub last_good_key: Option<DiagramKey>,
    pub recent_keys: VecDeque<DiagramKey>,
    pub error: Option<(DiagramKey, String, Instant)>,
}

impl BlockPreviewState {
    fn record_key(&mut self, key: &DiagramKey) {
        if self.recent_keys.back() == Some(key) {
            return;
        }
        if let Some(pos) = self.recent_keys.iter().position(|k| k == key) {
            self.recent_keys.remove(pos);
        }
        if self.recent_keys.len() >= MAX_RECENT_KEYS {
            self.recent_keys.pop_front();
        }
        self.recent_keys.push_back(key.clone());
    }

    /// 仅当新完成的结果在请求序列中不早于当前 `last_good_key` 时才晋升，避免乱序回退旧图。
    fn promote_if_newer(&mut self, key: &DiagramKey, graphic: DiagramGraphic) -> bool {
        let Some(new_idx) = self.recent_keys.iter().position(|k| k == key) else {
            return false;
        };
        let old_idx = self
            .last_good_key
            .as_ref()
            .and_then(|prev| self.recent_keys.iter().position(|k| k == prev));
        if old_idx.is_some_and(|old| new_idx < old) {
            return false;
        }
        self.last_good = Some(graphic);
        self.last_good_key = Some(key.clone());
        true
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

    pub(super) fn mermaid_block_at(&self, offset: usize) -> Option<&CodeBlock> {
        self.editor
            .view_syntax()?
            .code_block_at(offset)
            .filter(|block| Self::is_mermaid_code_block(block))
    }

    pub(super) fn mermaid_block_by_start(&self, start: usize) -> Option<&CodeBlock> {
        let syntax = self.editor.view_syntax()?;
        syntax
            .code_block_at(start)
            .filter(|block| Self::is_mermaid_code_block(block))
    }

    pub(super) fn mermaid_key(&self, block: &CodeBlock, dark: bool) -> DiagramKey {
        let (doc, _) = self.editor.view();
        let copy_range = code_block_copy_range(doc, block);
        DiagramKey {
            source: doc.slice(copy_range),
            dark,
        }
    }

    pub(super) fn editing_diagram(&self, block: &CodeBlock, focused: bool) -> bool {
        if self.editor.source {
            return false;
        }
        let (_, selection) = self.editor.view();
        let range = selection.range();
        focused
            && (self.diagram_edit == Some(block.range.start)
                || (range.start >= block.range.start && range.end <= block.range.end))
    }

    pub(super) fn estimate_mermaid_card_height(
        &self,
        block: &CodeBlock,
        content_width: f32,
        dark: bool,
    ) -> Option<f32> {
        let focused = false;
        if self.editing_diagram(block, focused) || self.diagram_edit == Some(block.range.start) {
            return None;
        }
        let key = self.mermaid_key(block, dark);
        let (nat_w, nat_h) = self.diagram_renderer.size_hint(&key).or_else(|| {
            self.diagram_previews
                .borrow()
                .get(&block.range.start)
                .and_then(|state| {
                    state
                        .last_good
                        .as_ref()
                        .map(|g| (g.width(), g.height()))
                })
        })?;
        let (_, disp_h) = fit_diagram_size(nat_w, nat_h, content_width);
        Some(disp_h + CARD_PAD_Y * 2.0)
    }

    pub(super) fn open_diagram(
        &mut self,
        block_start: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(block) = self.mermaid_block_by_start(block_start).cloned() else {
            return;
        };
        cx.emit(super::EditorEvent::Interacted);
        self.diagram_edit = Some(block_start);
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
        self.relayout_diagrams([block_start], cx);
    }

    pub(super) fn finish_diagram(&mut self, block_start: usize, cx: &mut Context<Self>) {
        let Some(block) = self.mermaid_block_by_start(block_start).cloned() else {
            self.diagram_edit = None;
            return;
        };
        self.diagram_edit = None;
        let close_end = block.close_line.as_ref().map_or(block.range.end, |c| c.end);
        let close_line = self.editor.doc.line_at(close_end);
        if close_line + 1 < self.editor.doc.line_count() {
            let next = self.editor.doc.line_start(close_line + 1);
            self.editor.move_to(next, false);
            self.relayout_diagrams([block_start], cx);
        } else {
            let nl = self.newline();
            let end = self.editor.doc.len();
            self.replace_with_selection(end..end, nl, Selection::caret(end + nl.len()), cx);
        }
    }

    pub(super) fn copy_diagram_source(
        &mut self,
        block_start: usize,
        source: String,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(source));
        self.diagram_copied_gen = self.diagram_copied_gen.wrapping_add(1);
        let epoch = self.diagram_copied_gen;
        self.diagram_copied = Some(block_start);
        cx.notify();
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.diagram_copied_gen == epoch {
                    this.diagram_copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn watch_diagrams(&mut self, cx: &mut Context<Self>) {
        if self.diagram_watch.is_some() || !self.diagram_renderer.pending() {
            return;
        }
        let notify = self.diagram_renderer.notifier();
        self.diagram_watch = Some(cx.spawn(async move |weak, cx| {
            loop {
                let notified = notify.notified();
                let still_pending = weak
                    .update(cx, |this, cx| {
                        let changed = this.diagram_renderer.poll();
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
                                let mut previews = this.diagram_previews.borrow_mut();
                                for (&block_start, state) in previews.iter_mut() {
                                    for key in &changed {
                                        if let Some(img) = this.diagram_renderer.peek_ok(key)
                                            && state.promote_if_newer(key, img)
                                        {
                                            offsets.push(block_start);
                                        }
                                    }
                                }
                            }
                            this.relayout_diagrams(offsets, cx);
                        }
                        let pending = this.diagram_renderer.pending();
                        if !pending {
                            this.diagram_watch = None;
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
        self.diagram_error_wake_pending.replace(false)
    }

    pub(super) fn schedule_diagram_error_wake(&mut self, cx: &mut Context<Self>) {
        if self.diagram_error_timer.is_some() {
            return;
        }
        let next_wait = {
            let previews = self.diagram_previews.borrow();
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
        self.diagram_error_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(wait + Duration::from_millis(8))
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.diagram_error_timer = None;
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
            self.diagram_renderer.set_scale_factor(scale_factor);
        }
        let block_start = block.range.start;
        let key = self.mermaid_key(block, theme.dark);
        let result = self.diagram_renderer.get(&key, !measure_only, false);
        let hover_key: SharedString = format!("mermaid:{block_start}").into();
        let hovered = self.hover.is_hovered(&hover_key);
        let copied = self.diagram_copied == Some(block_start);

        let mut toolbar = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .when(hovered || copied, |el| el.opacity(1.))
            .when(!hovered && !copied, |el| el.opacity(0.));

        let src_copy = key.source.clone();
        toolbar = toolbar.child(code_block::render_readonly_lang_label(
            "mermaid",
            hovered || copied,
            theme,
        ));
        toolbar = toolbar.child(action_chip(
            ("mermaid-copy-src", block_start),
            if copied { "已复制源码" } else { "源码" },
            theme,
            copied,
            {
                let owner = entity.clone();
                move |_, _, cx| {
                    let text = src_copy.clone();
                    owner.update(cx, |this, cx| {
                        this.copy_diagram_source(block_start, text, cx);
                    });
                }
            },
        ));

        let empty_source = key.source.trim().is_empty();
        if empty_source && !measure_only {
            self.diagram_previews.borrow_mut().remove(&block_start);
        }
        if !measure_only {
            if let Some(Ok(ref img)) = result {
                let mut previews = self.diagram_previews.borrow_mut();
                let state = previews.entry(block_start).or_default();
                state.record_key(&key);
                state.last_good = Some(img.clone());
                state.last_good_key = Some(key.clone());
                state.error = None;
            } else if let Some(Err(_)) = result
                && let Some(state) = self.diagram_previews.borrow_mut().get_mut(&block_start)
            {
                state.error = None;
            }
        }
        let stale_good = if !empty_source && result.is_none() {
            self.diagram_previews
                .borrow()
                .get(&block_start)
                .and_then(|state| state.last_good.clone())
        } else {
            None
        };

        let content: AnyElement = match result {
            Some(Ok(img)) => render_diagram_canvas(&img, f32::from(width)),
            Some(Err(err)) => diagram_status_box(
                err,
                true,
                theme,
                entity,
                block_start,
                "编辑源码修复",
            ),
            None => {
                if let Some(img) = stale_good {
                    render_diagram_canvas(&img, f32::from(width))
                } else {
                    let text = if empty_source {
                        "空 Mermaid 图表（点击输入源码）"
                    } else {
                        "正在渲染 Mermaid 图表…"
                    };
                    let hint_h = self
                        .diagram_renderer
                        .size_hint(&key)
                        .map(|(w, h)| fit_diagram_size(w, h, f32::from(width)).1)
                        .unwrap_or(68.0);
                    div()
                        .w_full()
                        .h(px(hint_h))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(metrics::BODY_SIZE * 0.85))
                        .text_color(theme.text.secondary)
                        .child(text)
                        .into_any_element()
                }
            }
        };

        let hover_owner = entity.clone();
        let hover_key_evt = hover_key.clone();
        let click_owner = entity.clone();

        div()
            .id(("mermaid-card", block_start))
            .relative()
            .w(width)
            .px(px(CARD_PAD_X))
            .py(px(CARD_PAD_Y))
            .rounded(px(8.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .flex()
            .flex_col()
            .items_center()
            .on_hover(move |&is_hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.set_hover(hover_key_evt.clone(), is_hovered, cx);
                });
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, win, cx| {
                click_owner.update(cx, |this, cx| {
                    this.open_diagram(block_start, win, cx);
                });
            })
            .child(content)
            .child(
                div()
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .child(toolbar),
            )
            .into_any_element()
    }

    pub(super) fn render_mermaid_live_preview(
        &self,
        block: &CodeBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        scale_factor: f32,
    ) -> AnyElement {
        if !measure_only {
            self.diagram_renderer.set_scale_factor(scale_factor);
        }
        let block_start = block.range.start;
        let key = self.mermaid_key(block, theme.dark);
        let result = self.diagram_renderer.get(&key, !measure_only, true);
        let finish_owner = entity.clone();

        let empty_source = key.source.trim().is_empty();
        let (stale_good, compact_error): (Option<DiagramGraphic>, Option<String>) = if empty_source {
            if !measure_only {
                self.diagram_previews.borrow_mut().remove(&block_start);
            }
            (None, None)
        } else {
            match &result {
                Some(Ok(img)) => {
                    if !measure_only {
                        let mut previews = self.diagram_previews.borrow_mut();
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
                        let previews = self.diagram_previews.borrow();
                        let state = previews.get(&block_start);
                        let show = state
                            .and_then(|s| s.error.as_ref())
                            .is_some_and(|(err_key, _, since)| {
                                err_key == &key && since.elapsed() >= ERROR_GRACE_DELAY
                            });
                        (state.and_then(|s| s.last_good.clone()), show)
                    } else {
                        let mut previews = self.diagram_previews.borrow_mut();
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
                            self.diagram_error_wake_pending.set(true);
                        }
                        (state.last_good.clone(), show)
                    };
                    (last_good, show_error.then(|| err.clone()))
                }
                None => {
                    let last_good = if measure_only {
                        self.diagram_previews
                            .borrow()
                            .get(&block_start)
                            .and_then(|state| state.last_good.clone())
                    } else {
                        let mut previews = self.diagram_previews.borrow_mut();
                        let state = previews.entry(block_start).or_default();
                        state.record_key(&key);
                        state.last_good.clone()
                    };
                    (last_good, None)
                }
            }
        };

        let body: AnyElement = match result {
            Some(Ok(img)) => render_diagram_canvas(&img, f32::from(width)),
            Some(Err(_)) => {
                if let Some(img) = stale_good {
                    let mut container = div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(render_diagram_canvas(&img, f32::from(width)));
                    if let Some(err_msg) = compact_error {
                        container = container.child(compact_error_strip(err_msg, theme));
                    }
                    container.into_any_element()
                } else if let Some(err_msg) = compact_error {
                    compact_error_strip(err_msg, theme)
                } else {
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .text_size(px(12.5))
                        .text_color(theme.text.secondary)
                        .child("正在更新 Mermaid 预览…")
                        .into_any_element()
                }
            }
            None => {
                if let Some(img) = stale_good {
                    render_diagram_canvas(&img, f32::from(width))
                } else {
                    let hint_h = self
                        .diagram_renderer
                        .size_hint(&key)
                        .map(|(w, h)| fit_diagram_size(w, h, f32::from(width)).1);
                    let placeholder = div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .text_color(theme.text.secondary)
                        .child(if empty_source {
                            "输入 Mermaid 语法后自动实时预览"
                        } else {
                            "正在更新 Mermaid 预览…"
                        });
                    if let Some(h) = hint_h {
                        placeholder.h(px(h)).into_any_element()
                    } else {
                        placeholder.into_any_element()
                    }
                }
            }
        };

        div()
            .id(("mermaid-live-preview", block_start))
            .mt(px(6.))
            .w(width)
            .px(px(CARD_PAD_X))
            .py(px(10.))
            .rounded(px(8.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .flex()
            .flex_col()
            .gap(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.text.muted)
                            .child("Mermaid 实时预览"),
                    )
                    .child(action_chip(
                        ("finish-mermaid", block_start),
                        "完成",
                        theme,
                        false,
                        move |_, _, cx| {
                            finish_owner.update(cx, |this, cx| this.finish_diagram(block_start, cx));
                        },
                    )),
            )
            .child(body)
            .into_any_element()
    }
}

fn render_diagram_canvas(graphic: &DiagramGraphic, avail_w: f32) -> AnyElement {
    let (disp_w, disp_h) = fit_diagram_size(graphic.width(), graphic.height(), avail_w);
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
            .h(px(disp_h)),
        )
        .into_any_element()
}

fn compact_error_strip(message: String, theme: Theme) -> AnyElement {
    div()
        .w_full()
        .px(px(8.))
        .py(px(5.))
        .rounded(px(4.))
        .bg(theme.surfaces.code_bg)
        .border_1()
        .border_color(theme.accent.danger)
        .text_size(px(11.5))
        .text_color(theme.accent.danger)
        .child(message)
        .into_any_element()
}

fn fit_diagram_size(natural_w: f32, natural_h: f32, avail_w: f32) -> (f32, f32) {
    let max_w = (avail_w - CARD_PAD_X * 2.0).max(64.0);
    let scale = (max_w / natural_w.max(1.0)).min(1.0);
    ((natural_w * scale).max(16.0), (natural_h * scale).max(16.0))
}

fn diagram_status_box(
    message: String,
    is_error: bool,
    theme: Theme,
    entity: &Entity<EditorView>,
    block_start: usize,
    button_label: &'static str,
) -> AnyElement {
    let owner = entity.clone();
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .text_size(px(12.5))
                .text_color(if is_error {
                    theme.accent.danger
                } else {
                    theme.text.secondary
                })
                .child(message),
        )
        .child(action_chip(
            ("mermaid-fix", block_start),
            button_label,
            theme,
            false,
            move |_, win, cx| {
                owner.update(cx, |this, cx| this.open_diagram(block_start, win, cx));
            },
        ))
        .into_any_element()
}

pub(super) fn action_chip(
    id: impl Into<ElementId>,
    label: &'static str,
    theme: Theme,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .px(px(7.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(theme.surfaces.code_bg)
        .border_1()
        .border_color(theme.borders.subtle)
        .text_size(px(11.5))
        .text_color(if active {
            theme.accent.primary
        } else {
            theme.text.muted
        })
        .cursor_pointer()
        .hover(move |el| el.bg(theme.states.hover).text_color(theme.text.primary))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .child(label)
        .into_any_element()
}
