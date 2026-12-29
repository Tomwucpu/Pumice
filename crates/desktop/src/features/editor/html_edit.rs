//! 原始 HTML 与多媒体块交互及上方源码/下方实时渲染状态管理。

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use pumice_core::{Document, HtmlBlock, Markdown, Selection, plain_text_slice};

use super::{
    EditorView, code_block,
    html_parse::{HtmlDisplay, HtmlNode, HtmlTree, parse_html_fragment, strip_html_quote_prefixes},
    html_render::{
        HtmlBlockSegments, HtmlSelectionSource, extract_html_selection_text, hit_html_link,
        hit_html_segments, html_segment_full_source_range, html_segment_word_source_range,
        html_segments_bounds, open_html_link, render_html_tree, source_range_to_rendered,
    },
    layout,
    offset::{ShiftRule, remap_offset_map, shift_offset_map, shift_option_offset},
    preview_state::{ERROR_GRACE_DELAY, PreviewState},
    source_reveal::{PREVIEW_GAP, RevealKind},
    state::TextDrag,
};
use crate::features::table;
use crate::ui::theme::{Theme, metrics};

pub(super) type HtmlPreviewState = PreviewState<HtmlTree, HtmlPreviewKey>;

/// 保存解析树对应的原始字节与容器层级，供编辑过程中的保底帧使用。
#[derive(Clone, PartialEq)]
pub(super) struct HtmlPreviewKey {
    source: String,
    quote_depth: usize,
}

impl HtmlPreviewKey {
    fn parse(&self) -> Result<HtmlTree, String> {
        parse_html_fragment(&strip_html_quote_prefixes(
            &self.source,
            self.quote_depth,
            true,
        ))
    }
}

const MAX_HTML_SVG_CACHE: usize = 64;
const MAX_HTML_SVG_CACHE_BYTES: usize = 48 * 1024 * 1024;

/// 已光栅化的裸 `<svg>` 图形缓存条目（自然逻辑尺寸，绘制时按栏宽与上限等比缩放）。
#[derive(Clone)]
pub(super) struct CachedSvgGraphic {
    pub(super) image: Arc<RenderImage>,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) byte_len: usize,
}

pub(super) struct CachedSvgEntry {
    pub(super) raw_hash: u64,
    pub(super) last_use: u64,
    pub(super) result: Result<CachedSvgGraphic, String>,
}

pub(super) fn hash_raw_svg(raw_xml: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    raw_xml.hash(&mut hasher);
    hasher.finish()
}

/// HTML 渲染卡片上的待确认纯点击态：一旦进入主 `TextDrag::Selecting` 即自动取消，
/// 确保纯拖选文字松手后保持渲染态高亮选区而不强制展开 HTML 源码卡片。
#[derive(Clone, Debug)]
pub(super) struct HtmlPressPending {
    pub block_start: usize,
    pub clickable_to_open: bool,
    pub anchor_src: Option<usize>,
}

/// 编辑器内原始 HTML 块编辑态、几何分段与预览缓存的统一状态容器。
pub(super) struct HtmlFeatureState {
    pub(super) edit: Option<usize>,
    pub(super) previews: RefCell<HashMap<usize, HtmlPreviewState>>,
    pub(super) layouts: RefCell<HashMap<usize, (u64, HtmlBlockSegments)>>,
    pub(super) press: Option<HtmlPressPending>,
    pub(super) error_wake_pending: Cell<bool>,
    pub(super) error_timer: Option<Task<()>>,
    pub(super) svg_cache: RefCell<HashMap<u64, CachedSvgEntry>>,
    pub(super) svg_clock: Cell<u64>,
    pub(super) svg_fonts: RefCell<Option<super::svg_raster::FontState>>,
}

impl HtmlFeatureState {
    pub(super) fn new() -> Self {
        Self {
            edit: None,
            previews: RefCell::new(HashMap::new()),
            layouts: RefCell::new(HashMap::new()),
            press: None,
            error_wake_pending: Cell::new(false),
            error_timer: None,
            svg_cache: RefCell::new(HashMap::new()),
            svg_clock: Cell::new(0),
            svg_fonts: RefCell::new(None),
        }
    }

    pub(super) fn get_svg_cached(&self, key: u64) -> Option<Result<CachedSvgGraphic, String>> {
        let mut cache = self.svg_cache.borrow_mut();
        let entry = cache.get_mut(&key)?;
        let tick = self.svg_clock.get().wrapping_add(1);
        self.svg_clock.set(tick);
        entry.last_use = tick;
        Some(entry.result.clone())
    }

    pub(super) fn insert_svg_cached(
        &self,
        key: u64,
        raw_hash: u64,
        result: Result<CachedSvgGraphic, String>,
    ) {
        let mut cache = self.svg_cache.borrow_mut();
        let new_bytes = result.as_ref().map_or(0, |graphic| graphic.byte_len);
        if new_bytes > MAX_HTML_SVG_CACHE_BYTES {
            return;
        }
        let tick = self.svg_clock.get().wrapping_add(1);
        self.svg_clock.set(tick);
        cache.remove(&key);
        let mut bytes = new_bytes
            + cache
                .values()
                .filter_map(|entry| entry.result.as_ref().ok())
                .map(|graphic| graphic.byte_len)
                .sum::<usize>();
        // 图形的像素数据按实际字节数参与淘汰，失败条目仍受数量上限约束。
        while cache.len() >= MAX_HTML_SVG_CACHE || bytes > MAX_HTML_SVG_CACHE_BYTES {
            let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(Ok(graphic)) = cache.remove(&oldest).map(|entry| entry.result) {
                bytes -= graphic.byte_len;
            }
        }
        cache.insert(
            key,
            CachedSvgEntry {
                raw_hash,
                last_use: tick,
                result,
            },
        );
    }

    pub(super) fn cached_svg_height_for_raw(&self, raw_xml: &str) -> Option<(f32, f32)> {
        let raw_hash = hash_raw_svg(raw_xml);
        let cache = self.svg_cache.borrow();
        cache.values().find_map(|entry| {
            if entry.raw_hash == raw_hash
                && let Ok(g) = &entry.result
            {
                Some((g.width, g.height))
            } else {
                None
            }
        })
    }

    /// 文档替换编辑后按 `StickyLeft` 规则平移 HTML 编辑态与预览缓存偏移。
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
    ) -> HashMap<usize, HtmlPreviewState> {
        remap_offset_map(&self.previews.borrow(), |pos| doc.history_anchor(pos, redo))
    }

    pub(super) fn apply_history_previews(&self, previews: HashMap<usize, HtmlPreviewState>) {
        *self.previews.borrow_mut() = previews;
    }

    /// 每帧按 `render_epoch` 淘汰不再可见的 HTML 块几何缓存。
    pub(super) fn prune_layouts(&self, current_epoch: u64) {
        self.layouts
            .borrow_mut()
            .retain(|_, (epoch, _)| *epoch == current_epoch);
    }

    /// 退出瞬态 HTML 编辑态；`clear_press` 用于区分只读切换（清空按压）与源码模式切换（保持原语义）。
    pub(super) fn clear_edit_session(&mut self, clear_press: bool) {
        self.edit = None;
        if clear_press {
            self.press = None;
        }
    }

    /// 切换/重载文档时清空全部文档级 HTML 编辑与缓存态。
    pub(super) fn reset_for_document(&mut self) {
        self.edit = None;
        self.previews.borrow_mut().clear();
        self.layouts.borrow_mut().clear();
        self.press = None;
        self.error_wake_pending.set(false);
        self.error_timer = None;
        self.svg_cache.borrow_mut().clear();
    }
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
        if self.editor.source || !focused {
            return false;
        }
        if self.html.edit == Some(block.range.start) {
            return true;
        }
        // 鼠标按下待判定、拖选进行中或保持非空渲染态选区时，不自动展开 HTML 源码卡片。
        if self.html.press.is_some() || !matches!(self.editor.text_drag, TextDrag::Idle) {
            return false;
        }
        let (_, selection) = self.editor.view();
        let range = selection.range();
        range.is_empty() && range.start >= block.range.start && range.end <= block.range.end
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
        let trimmed_src = src.trim();
        let preview_h = if is_collapsed_details {
            42.0 * self.scale.text_scale.max(0.85)
        } else if trimmed_src
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("<svg"))
            && let Some((w, h)) = self.html.cached_svg_height_for_raw(
                strip_html_quote_prefixes(
                    trimmed_src,
                    html_quote_depth(doc, block.range.start),
                    false,
                )
                .trim(),
            )
        {
            let max_w = content_width.max(64.0);
            let scale = (max_w / w.max(1.0))
                .min(layout::PICTURE_MAX_H / h.max(1.0))
                .min(1.0);
            (h * scale).max(20.0)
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
        if self.html.edit == Some(block.range.start) {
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
        self.math.edit = None;
        self.diagram.edit = None;
        self.suggest.emoji_edit = None;
        self.html.edit = Some(block_start);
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
        if matches!(direction, "up" | "down")
            && self.keyboard_visual_subline(head, direction == "down")
                .is_some_and(|offset| block.range.contains(&offset))
        {
            return None;
        }
        let doc = &self.editor.doc;
        let row = doc.line_at(head);
        let first_line = doc.line_at(block.range.start);
        let last_line = doc.line_at(block.range.end.saturating_sub(1).max(block.range.start));
        let first_visible = self.live_content_start(first_line);
        let prev_line_end = || {
            self.next_keyboard_line(first_line, false).map(|line| doc.line_end(line))
        };
        let next_line_start = || {
            self.next_keyboard_line(last_line, true)
                .map(|line| self.live_content_start(line))
        };
        let target = match direction {
            "up" if row <= first_line => prev_line_end(),
            "left" if row <= first_line && head <= first_visible => prev_line_end(),
            "down" if row >= last_line => next_line_start(),
            "right" if row >= last_line && head >= doc.line_end(last_line) => next_line_start(),
            _ => return None,
        };
        if target.is_some() {
            self.html.edit = None;
        }
        Some(target.unwrap_or(head))
    }

    pub(super) fn finish_html(&mut self, block_start: usize, cx: &mut Context<Self>) {
        let Some(block) = self.html_block_by_start(block_start).cloned() else {
            self.html.edit = None;
            return;
        };
        self.html.edit = None;
        self.sync_source_reveals_for(RevealKind::Html, None);
        let end_line = self
            .editor
            .doc
            .line_at(block.range.end.saturating_sub(1).max(block.range.start));
        self.move_out_after_block_line(end_line, cx);
    }

    pub(super) fn schedule_html_error_wake(&mut self, cx: &mut Context<Self>) {
        if self.html.error_timer.is_some() {
            return;
        }
        let next_wait = {
            let previews = self.html.previews.borrow();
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
        self.html.error_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(wait + Duration::from_millis(8))
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.html.error_timer = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn take_html_error_wake(&self) -> bool {
        self.html.error_wake_pending.replace(false)
    }

    fn hit_html_block_detail(
        &self,
        block_start: usize,
        position: Point<Pixels>,
        nearest: bool,
    ) -> Option<(usize, usize, Option<usize>)> {
        let segments = self
            .html.layouts
            .borrow()
            .get(&block_start)
            .map(|(_, segs)| segs.clone())?;
        let segs = segments.borrow();
        let (seg_ix, off, rel_src) = hit_html_segments(&segs, position, nearest)?;
        let doc_src = rel_src.map(|rel| {
            self.editor
                .doc
                .floor_boundary((block_start + rel).min(self.editor.doc.len()))
        });
        Some((seg_ix, off, doc_src))
    }

    /// 命中当前可见帧中纵向覆盖 `position.y` 的 HTML 块（含 HTML `<table>` 及其左右空白页边距）。
    pub(super) fn hit_html_offset(&self, position: Point<Pixels>) -> Option<usize> {
        if self.editor.source {
            return None;
        }
        let epoch = self.render_epoch;
        let layouts = self.html.layouts.borrow();
        let mut best: Option<(Pixels, usize)> = None;
        for (&block_start, (entry_epoch, segments)) in layouts.iter() {
            if epoch > 0 && *entry_epoch != epoch {
                continue;
            }
            let segs = segments.borrow();
            let Some(bounds) = html_segments_bounds(&segs) else {
                continue;
            };
            if position.y < bounds.top() || position.y > bounds.bottom() {
                continue;
            }
            let Some((_, _, Some(rel_src))) = hit_html_segments(&segs, position, true) else {
                continue;
            };
            let doc_src = self
                .editor
                .doc
                .floor_boundary((block_start + rel_src).min(self.editor.doc.len()));
            let dx = if position.x < bounds.left() {
                bounds.left() - position.x
            } else if position.x > bounds.right() {
                position.x - bounds.right()
            } else {
                px(0.)
            };
            if best.as_ref().is_none_or(|(d, _)| dx < *d) {
                best = Some((dx, doc_src));
            }
        }
        best.map(|(_, off)| off)
    }

    /// 在当前可见帧的所有 HTML 块中查找纵向距离 `position.y` 最近的块与精确文档字节偏移。
    pub(super) fn nearest_html_hit(&self, position: Point<Pixels>) -> Option<(Pixels, usize)> {
        if self.editor.source {
            return None;
        }
        let epoch = self.render_epoch;
        let layouts = self.html.layouts.borrow();
        let mut best: Option<(Pixels, usize)> = None;
        for (&block_start, (entry_epoch, segments)) in layouts.iter() {
            if epoch > 0 && *entry_epoch != epoch {
                continue;
            }
            let segs = segments.borrow();
            let Some(bounds) = html_segments_bounds(&segs) else {
                continue;
            };
            let dy = if position.y < bounds.top() {
                bounds.top() - position.y
            } else if position.y > bounds.bottom() {
                position.y - bounds.bottom()
            } else {
                px(0.)
            };
            let clamped_y = position.y.clamp(bounds.top(), bounds.bottom());
            let Some((_, _, Some(rel_src))) =
                hit_html_segments(&segs, point(position.x, clamped_y), true)
            else {
                continue;
            };
            let doc_src = self
                .editor
                .doc
                .floor_boundary((block_start + rel_src).min(self.editor.doc.len()));
            if best.as_ref().is_none_or(|(d, _)| dy < *d) {
                best = Some((dy, doc_src));
            }
        }
        best
    }

    /// 合并正文与折叠 HTML 的可见文本，跨块复制时保留原有换行。
    pub(super) fn plain_text_with_rendered_html(
        &self,
        source: &str,
        syntax: &Markdown,
        range: Range<usize>,
    ) -> String {
        if self.editor.source {
            return plain_text_slice(source, syntax, range);
        }
        let layouts = self.html.layouts.borrow();
        let mut out = String::new();
        let mut cursor = range.start;
        for block in &syntax.html_blocks {
            let start = block.range.start;
            let selected = cursor.max(start)..range.end.min(block.range.end);
            if selected.is_empty() || self.html.edit == Some(start) {
                continue;
            }
            let Some(html) = source.get(block.range.clone()) else {
                continue;
            };
            let visible = layouts
                .get(&start)
                .filter(|(epoch, _)| *epoch == self.render_epoch)
                .and_then(|(_, segments)| {
                    extract_html_selection_text(&segments.borrow(), start, selected.clone())
                })
                .or_else(|| {
                    let depth = html_quote_depth(self.editor.view().0, start);
                    let tree =
                        parse_html_fragment(&strip_html_quote_prefixes(html, depth, true)).ok()?;
                    let local = selected.start - start..selected.end - start;
                    Some(html_selection_plain_text(&tree.nodes, &local, ""))
                });
            let Some(visible) = visible else {
                continue;
            };
            if cursor < selected.start {
                out.push_str(&plain_text_slice(source, syntax, cursor..selected.start));
            }
            out.push_str(&visible);
            let raw = &source[selected.clone()];
            let content_end = raw.trim_end_matches(['\r', '\n']).len();
            out.push_str(&raw[content_end..]);
            cursor = selected.end;
        }
        if cursor < range.end {
            out.push_str(&plain_text_slice(source, syntax, cursor..range.end));
        }
        out
    }

    /// 查找本次选区编辑会部分改动的折叠 HTML 块，整块删除仍使用文档编辑路径。
    pub(super) fn collapsed_html_selection_edit(
        &self,
        range: &Range<usize>,
    ) -> Option<Range<usize>> {
        let selected = self.editor.selection.range();
        if self.editor.source
            || selected.is_empty()
            || range.start >= selected.end
            || selected.start >= range.end
        {
            return None;
        }
        self.editor.analysis()?.html_blocks.iter().find_map(|block| {
            let span = &block.range;
            (self.html.edit != Some(span.start)
                && range.start < span.end
                && span.start < range.end
                && (span.start < range.start || range.end < span.end))
                .then(|| span.clone())
        })
    }

    /// 当一次编辑超出渲染文本能安全替换的范围时，保留选区并显示它覆盖的源码。
    pub(super) fn reveal_html_edit_selection(&mut self, start: usize, cx: &mut Context<Self>) {
        self.html.edit = Some(start);
        self.sync_source_reveals_for(RevealKind::Html, Some(start));
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin_html_press(
        &mut self,
        block_start: usize,
        position: Point<Pixels>,
        click_count: usize,
        extend: bool,
        clickable_to_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.cancel_scroll_animations();
        self.typewriter.focus_scroll_suspended = false;
        let pre_press_freeze = self.capture_reveal_snapshot(window);
        cx.emit(super::EditorEvent::Interacted);
        self.clear_composition(cx);
        self.clear_footnote_tip(cx);
        table::grid_leave(self, window, cx);
        code_block::commit_lang_edit(self, None, window, cx);
        if self.html.edit.is_some_and(|start| start != block_start) {
            self.html.edit = None;
            self.sync_source_reveals_for(RevealKind::Html, None);
        }
        self.math.press = None;
        self.suggest.emoji_press = None;
        self.picture.selected = None;
        self.editor.expanded_inline = None;
        self.editor.preferred_x.set(None);

        let detail = self.hit_html_block_detail(block_start, position, true);
        let hit_src = detail
            .and_then(|(_, _, src)| src)
            .unwrap_or(block_start)
            .min(self.editor.doc.len());

        if extend {
            let sel = Selection {
                anchor: self.editor.selection.anchor,
                head: hit_src,
            };
            self.editor.selection = sel;
            if let Some(snapshot) = pre_press_freeze {
                self.retain_picture_for_selection(snapshot.pictures, sel);
            }
            self.editor.text_drag = TextDrag::Idle;
            self.editor.reveal_freeze = None;
            self.html.press = None;
            if self.readonly {
                self.typewriter.preview_focus_range = Some(sel.range());
            } else {
                self.editor.caret_on = true;
            }
            self.editor.focus.focus(window);
            cx.notify();
            return;
        }

        if click_count >= 2 {
            let multi_range = detail.and_then(|(seg_ix, off, _)| {
                let segments = self
                    .html.layouts
                    .borrow()
                    .get(&block_start)
                    .map(|(_, segs)| segs.clone())?;
                let segs = segments.borrow();
                let seg = segs.get(seg_ix)?;
                if click_count >= 3 {
                    html_segment_full_source_range(seg, block_start)
                } else {
                    html_segment_word_source_range(seg, block_start, off)
                }
            });
            let sel = if let Some(r) = multi_range {
                Selection {
                    anchor: self.editor.doc.floor_boundary(r.start.min(self.editor.doc.len())),
                    head: self.editor.doc.floor_boundary(r.end.min(self.editor.doc.len())),
                }
            } else {
                Selection::caret(hit_src)
            };
            self.editor.selection = sel;
            self.editor.text_drag = TextDrag::Idle;
            self.editor.reveal_freeze = None;
            self.html.press = None;
            if self.readonly {
                self.typewriter.preview_focus_range = Some(sel.range());
            } else {
                self.editor.caret_on = true;
            }
            self.editor.focus.focus(window);
            cx.notify();
            return;
        }

        let sel = Selection::caret(hit_src);
        self.editor.selection = sel;
        self.editor.reveal_freeze = pre_press_freeze;
        self.editor.text_drag = TextDrag::Pressed(position);
        self.html.press = Some(HtmlPressPending {
            block_start,
            clickable_to_open,
            anchor_src: Some(hit_src),
        });
        if self.readonly {
            self.typewriter.preview_focus_range = Some(sel.range());
        } else {
            self.editor.caret_on = true;
        }
        self.editor.focus.focus(window);
        cx.notify();
    }

    pub(super) fn finish_html_press(
        &mut self,
        position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.html.press.take() else {
            return;
        };
        let link_url = position.and_then(|pos| {
            self.html.layouts
                .borrow()
                .get(&pending.block_start)
                .and_then(|(_, segments)| hit_html_link(&segments.borrow(), pos))
        });
        if let Some(url) = link_url {
            open_html_link(self, &url, window, cx);
            return;
        }
        if self.readonly {
            let caret = pending.anchor_src.unwrap_or(pending.block_start);
            self.editor.selection = Selection::caret(caret);
            self.typewriter.preview_focus_range = Some(caret..caret);
            self.editor.focus.focus(window);
            cx.notify();
            return;
        }
        if pending.clickable_to_open {
            self.open_html(pending.block_start, window, cx);
        } else if let Some(src) = pending.anchor_src {
            self.html.edit = Some(pending.block_start);
            self.editor.focus.focus(window);
            self.editor.caret_on = true;
            self.editor.selection = Selection::caret(src);
            self.editor.preferred_x.set(None);
            self.sync_source_reveals_for(RevealKind::Html, Some(pending.block_start));
            cx.notify();
        }
    }

    fn html_selection_for(&self, block: &HtmlBlock) -> HtmlSelectionSource {
        let block_start = block.range.start;
        let (_, selection) = self.editor.view();
        let range = selection.range();
        if !range.is_empty() && range.start < block.range.end && block.range.start < range.end {
            let start = range.start.max(block_start).saturating_sub(block_start);
            let end = range.end.min(block.range.end).saturating_sub(block_start);
            if start < end {
                return HtmlSelectionSource::SourceRel(start..end);
            }
        }
        HtmlSelectionSource::None
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_html_card(
        &self,
        block: &HtmlBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        selection_color: Hsla,
        cx: &App,
    ) -> AnyElement {
        let block_start = block.range.start;
        let (doc, _) = self.editor.view();
        let key = HtmlPreviewKey {
            source: doc.slice(block.range.clone()),
            quote_depth: html_quote_depth(doc, block_start),
        };
        let cached_tree = self
            .html
            .previews
            .borrow()
            .get(&block_start)
            .filter(|s| s.last_good_key.as_ref() == Some(&key))
            .and_then(|s| s.last_good.clone());
        let parsed = match cached_tree {
            Some(tree) => Ok(tree),
            None => key.parse(),
        };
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
        let src_copy = key.source.clone();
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
        let selection = self.html_selection_for(block);
        let content = match parsed {
            Ok(tree) => {
                let (el, layout_sink, svg_error) = render_html_tree(
                    self,
                    entity,
                    &tree,
                    &key.source,
                    key.quote_depth,
                    block_start,
                    avail_w,
                    theme,
                    measure_only,
                    selection,
                    selection_color,
                    link_clicked,
                    cx,
                );
                if !measure_only {
                    if svg_error.is_none() {
                        let mut previews = self.html.previews.borrow_mut();
                        let state = previews.entry(block_start).or_default();
                        state.record_key(&key);
                        state.last_good = Some(tree);
                        state.last_good_key = Some(key);
                        state.error = None;
                    }
                    self.html
                        .layouts
                        .borrow_mut()
                        .insert(block_start, (self.render_epoch, layout_sink));
                }
                el
            }
            Err(err) => {
                if !measure_only {
                    self.html.layouts.borrow_mut().remove(&block_start);
                }
                html_error_text(err, theme)
            }
        };

        let press_owner = entity.clone();
        let right_owner = entity.clone();

        let card = div()
            .id(("html-card", block_start))
            .w(width)
            .when(!self.readonly, |el| el.cursor_pointer())
            .on_mouse_down(MouseButton::Left, move |event, win, cx| {
                cx.stop_propagation();
                let pos = event.position;
                let click_count = event.click_count;
                let extend = event.modifiers.shift;
                press_owner.update(cx, |this, cx| {
                    this.begin_html_press(block_start, pos, click_count, extend, true, win, cx);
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
        selection_color: Hsla,
        reveal_progress: f32,
        clickable_to_open: bool,
        cx: &App,
    ) -> AnyElement {
        let block_start = block.range.start;
        let (doc, _) = self.editor.view();
        let key = HtmlPreviewKey {
            source: doc.slice(block.range.clone()),
            quote_depth: html_quote_depth(doc, block_start),
        };
        let empty_source = key.source.trim().is_empty();
        let cached_tree = (!empty_source)
            .then(|| {
                self.html
                    .previews
                    .borrow()
                    .get(&block_start)
                    .filter(|s| s.last_good_key.as_ref() == Some(&key))
                    .and_then(|s| s.last_good.clone())
            })
            .flatten();
        let parsed = match cached_tree {
            Some(tree) => Ok(tree),
            None => key.parse(),
        };
        let avail_w = f32::from(width).max(64.0);
        let rendered = parsed.and_then(|tree| {
            let (element, layouts, svg_error) = render_html_tree(
                self,
                entity,
                &tree,
                &key.source,
                key.quote_depth,
                block_start,
                avail_w,
                theme,
                measure_only,
                self.html_selection_for(block),
                selection_color,
                Rc::new(Cell::new(false)),
                cx,
            );
            match svg_error {
                Some(error) => Err(error),
                None => Ok((tree, element, layouts)),
            }
        });
        let body: AnyElement = match rendered {
            Ok((tree, el, layout_sink)) => {
                if !measure_only {
                    let mut previews = self.html.previews.borrow_mut();
                    let state = previews.entry(block_start).or_default();
                    state.record_key(&key);
                    state.last_good = Some(tree);
                    state.last_good_key = Some(key);
                    state.error = None;
                    self.html
                        .layouts
                        .borrow_mut()
                        .insert(block_start, (self.render_epoch, layout_sink));
                }
                el
            }
            Err(_) if empty_source => {
                if !measure_only {
                    self.html.previews.borrow_mut().remove(&block_start);
                    self.html.layouts.borrow_mut().remove(&block_start);
                }
                div().h_0().into_any_element()
            }
            Err(err) => {
                if !measure_only {
                    self.html.layouts.borrow_mut().remove(&block_start);
                    let mut previews = self.html.previews.borrow_mut();
                    let state = previews.entry(block_start).or_default();
                    state.record_key(&key);
                    if !state.error.as_ref().is_some_and(|(old, _, _)| old == &key) {
                        state.error = Some((key.clone(), err.clone(), Instant::now()));
                    }
                }
                let previews = self.html.previews.borrow();
                let state = previews.get(&block_start);
                let show_error =
                    state
                        .and_then(|s| s.error.as_ref())
                        .is_some_and(|(err_key, _, since)| {
                            err_key == &key && since.elapsed() >= ERROR_GRACE_DELAY
                        });
                if !measure_only && !show_error {
                    self.html.error_wake_pending.set(true);
                }
                let stale_good =
                    state.and_then(|s| s.last_good_key.as_ref().zip(s.last_good.as_ref()));
                if let Some((old_key, tree)) = stale_good {
                    // 旧树的区间只对应旧源码。展示保底帧时也停用旧布局的选区命中。
                    let (el, _, _) = render_html_tree(
                        self,
                        entity,
                        tree,
                        &old_key.source,
                        old_key.quote_depth,
                        block_start,
                        avail_w,
                        theme,
                        true,
                        HtmlSelectionSource::None,
                        selection_color,
                        Rc::new(Cell::new(false)),
                        cx,
                    );
                    let mut container = div().w_full().flex().flex_col().gap(px(6.)).child(el);
                    if show_error {
                        container = container.child(html_error_text(err, theme));
                    }
                    container.into_any_element()
                } else if show_error {
                    html_error_text(err, theme)
                } else {
                    div().h_0().into_any_element()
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
                let pos = event.position;
                let click_count = event.click_count;
                let extend = event.modifiers.shift;
                press_owner.update(cx, |this, cx| {
                    this.begin_html_press(
                        block_start,
                        pos,
                        click_count,
                        extend,
                        clickable_to_open,
                        win,
                        cx,
                    );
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

/// 从块首标签前的 Markdown 容器前缀读取引用层数。
fn html_quote_depth(doc: &Document, start: usize) -> usize {
    let line_start = doc.line_start(doc.line_at(start));
    pumice_core::list::parse_prefix(&doc.slice(line_start..start)).map_or(0, |prefix| {
        prefix.quote.bytes().filter(|&b| b == b'>').count()
    })
}

/// 视口外的 HTML 没有可用的渲染段，此时从解析树提取选中的文本节点。
fn html_selection_plain_text(
    nodes: &[HtmlNode],
    selection: &Range<usize>,
    separator: &str,
) -> String {
    let mut out = String::new();
    for node in nodes {
        let text = match node {
            HtmlNode::Text(text) => {
                let Some(range) = source_range_to_rendered(&text.spans, selection.clone()) else {
                    continue;
                };
                text.text.get(range).unwrap_or_default().to_owned()
            }
            HtmlNode::Element(element) if element.style.display != Some(HtmlDisplay::None) => {
                let child_separator = match element.tag.as_str() {
                    "tr" => "\t",
                    "table" | "thead" | "tbody" | "tfoot" => "\n",
                    _ => "",
                };
                html_selection_plain_text(&element.children, selection, child_separator)
            }
            HtmlNode::Element(_) => continue,
        };
        if text.is_empty() || (!separator.is_empty() && text.trim().is_empty()) {
            continue;
        }
        if !out.is_empty() {
            out.push_str(separator);
        }
        out.push_str(&text);
    }
    out
}

/// 只替换渲染选区覆盖的文本，保留单元格、行和内联元素的 HTML 标签。
pub(super) fn replace_html_selection(
    source: &str,
    selection: Range<usize>,
    replacement: &str,
) -> Option<(String, usize)> {
    fn collect(nodes: &[HtmlNode], selection: &Range<usize>, ranges: &mut Vec<Range<usize>>) {
        for node in nodes {
            match node {
                HtmlNode::Text(text) if !text.text.trim().is_empty() => {
                    for span in &text.spans {
                        let start = span.source.start.max(selection.start);
                        let end = span.source.end.min(selection.end);
                        if start < end {
                            // HTML 实体对应单个渲染字符，按完整实体删除。
                            ranges.push(if span.local.len() == span.source.len() {
                                start..end
                            } else {
                                span.source.clone()
                            });
                        }
                    }
                }
                HtmlNode::Element(element) if element.style.display != Some(HtmlDisplay::None) => {
                    collect(&element.children, selection, ranges);
                }
                _ => {}
            }
        }
    }

    let tree = parse_html_fragment(source).ok()?;
    let mut ranges = Vec::new();
    collect(&tree.nodes, &selection, &mut ranges);
    let first = ranges.first()?.start;
    let mut escaped = String::with_capacity(replacement.len());
    for ch in replacement.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '\r' => {}
            '\n' => escaped.push_str("<br>"),
            _ => escaped.push(ch),
        }
    }
    let mut edited = source.to_owned();
    for (index, range) in ranges.into_iter().enumerate().rev() {
        source.get(range.clone())?;
        edited.replace_range(range, if index == 0 { &escaped } else { "" });
    }
    Some((edited, first + escaped.len()))
}

fn html_block_at_caret(blocks: &[HtmlBlock], offset: usize) -> Option<&HtmlBlock> {
    let index = blocks.partition_point(|block| block.range.start <= offset);
    let block = blocks.get(index.checked_sub(1)?)?;
    (offset <= block.range.end).then_some(block)
}

pub(super) fn html_error_text(message: String, theme: Theme) -> AnyElement {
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

    use super::{
        html_block_at_caret, html_selection_plain_text, parse_html_fragment, replace_html_selection,
    };

    #[test]
    fn svg_cache_evicts_raster_bytes_in_recent_use_order() {
        let state = super::HtmlFeatureState::new();
        let image = std::sync::Arc::new(gpui::RenderImage::new([image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]));
        // 用小图模拟大条目的字节开销，验证缓存预算且避免测试分配大像素图。
        let graphic = super::CachedSvgGraphic {
            image,
            width: 1.0,
            height: 1.0,
            byte_len: super::MAX_HTML_SVG_CACHE_BYTES / 2,
        };
        state.insert_svg_cached(1, 1, Ok(graphic.clone()));
        state.insert_svg_cached(2, 2, Ok(graphic.clone()));
        assert!(state.get_svg_cached(1).is_some());
        state.insert_svg_cached(3, 3, Ok(graphic));
        assert!(state.get_svg_cached(1).is_some());
        assert!(state.get_svg_cached(2).is_none());
        assert!(state.get_svg_cached(3).is_some());
    }

    #[test]
    fn last_good_svg_range_is_sliced_from_its_own_source() {
        let old = super::HtmlPreviewKey {
            source: "<svg>\n> <rect/>\n> </svg>".into(),
            quote_depth: 1,
        };
        let mut state = super::HtmlPreviewState::default();
        state.last_good = Some(old.parse().unwrap());
        state.last_good_key = Some(old.clone());
        let mut incomplete = old.clone();
        incomplete.source.pop();
        assert!(incomplete.parse().is_err());
        let (key, tree) = state
            .last_good_key
            .as_ref()
            .zip(state.last_good.as_ref())
            .unwrap();
        let super::HtmlNode::Element(svg) = &tree.nodes[0] else {
            panic!("保底帧应保留已闭合的 SVG");
        };
        assert!(incomplete.source.get(svg.outer_range.clone()).is_none());
        let xml = super::strip_html_quote_prefixes(
            &key.source[svg.outer_range.clone()],
            key.quote_depth,
            false,
        );
        assert_eq!(xml, "<svg>\n<rect/>\n</svg>");
    }

    #[test]
    fn html_block_at_caret_includes_closing_tag_end() {
        let block = HtmlBlock { range: 10..64 };
        let blocks = [block.clone()];
        assert_eq!(html_block_at_caret(&blocks, 10), Some(&block));
        assert_eq!(html_block_at_caret(&blocks, 64), Some(&block));
        assert_eq!(html_block_at_caret(&blocks, 65), None);
    }

    #[test]
    fn rendered_html_table_edit_preserves_cells_inline_tags_and_entities() {
        let source = "<table><tr><td>Alpha</td><td>Beta</td></tr></table>";
        let start = source.find("pha").unwrap();
        let end = source.find("ta</td>").unwrap();
        let (result, caret) = replace_html_selection(source, start..end, "").unwrap();
        assert_eq!(result, "<table><tr><td>Al</td><td>ta</td></tr></table>");
        assert_eq!(caret, start);

        let source = "<table><tr><td>Al<b>pha</b></td><td>B&amp;ta</td></tr></table>";
        let start = source.find("<b>").unwrap();
        let end = source.find("amp;").unwrap() + 2;
        let (result, caret) = replace_html_selection(source, start..end, "中<").unwrap();
        assert_eq!(
            result,
            "<table><tr><td>Al<b>中&lt;</b></td><td>ta</td></tr></table>"
        );
        assert_eq!(&result[caret..caret + 4], "</b>");
    }

    #[test]
    fn html_clipboard_fallback_extracts_selected_cells_from_an_unlaid_out_table() {
        let source = "<table>\n<tr><td>Alpha</td><td>B&amp;ta</td></tr>\n</table>";
        let tree = parse_html_fragment(source).unwrap();
        let start = source.find("pha").unwrap();
        let end = source.find("ta</td>").unwrap() + 2;
        assert_eq!(
            html_selection_plain_text(&tree.nodes, &(start..end), ""),
            "pha\tB&ta"
        );
    }
}
