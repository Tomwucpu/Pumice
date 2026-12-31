//! 原始 HTML 与多媒体块交互及上方源码/下方实时渲染状态管理。

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    rc::Rc,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use pumice_core::{Document, HtmlBlock, Markdown, Selection, plain_text_slice};

use super::{
    EditorView, code_block,
    html_parse::{
        HTML_MAX_NESTING_DEPTH, HtmlDisplay, HtmlNode, HtmlTree, parse_html_fragment,
        strip_html_quote_prefixes,
    },
    html_render::{
        HtmlBlockSegments, HtmlSelectionSource, extract_html_selection_text, hit_html_link,
        hit_html_segments, html_segment_full_source_range, html_segment_word_source_range,
        html_segments_bounds, open_html_link, render_html_tree, source_range_to_rendered,
    },
    layout,
    live_render::{
        DEFAULT_DISPLAY_SCALE, LiveMailbox, NextJob, RenderNotify, SendResult,
        normalize_display_scale,
    },
    offset::{ShiftRule, remap_offset_map, shift_offset_map, shift_option_offset},
    preview_state::{ERROR_GRACE_DELAY, PreviewState},
    source_reveal::{PREVIEW_GAP, RevealKind},
    state::TextDrag,
    svg_raster::{self, FontState, RasterBounds},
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
const MAX_HTML_SVG_CACHE_BYTES: usize = 32 * 1024 * 1024;
const HTML_SVG_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// 已光栅化的裸 `<svg>` 图形缓存条目（自然逻辑尺寸，绘制时按栏宽与上限等比缩放）。
#[derive(Clone)]
pub(super) struct CachedSvgGraphic {
    pub(super) image: Arc<RenderImage>,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) byte_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HtmlSvgKey {
    pub(super) raw_hash: u64,
    pub(super) raw_xml: Arc<str>,
    pub(super) fg_hex: String,
    pub(super) raster_edge: u16,
}

impl Hash for HtmlSvgKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // 多处缓存共用源码哈希；相等比较仍校验完整源码。
        self.raw_hash.hash(state);
        self.fg_hex.hash(state);
        self.raster_edge.hash(state);
    }
}

pub(super) fn hash_raw_svg(raw_xml: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    raw_xml.hash(&mut hasher);
    hasher.finish()
}

type HtmlSvgVersion = (u64, u64);

enum HtmlSvgEntry {
    Pending {
        version: HtmlSvgVersion,
        job_id: Option<u64>,
    },
    Finished(Result<CachedSvgGraphic, String>),
}

#[derive(Clone, PartialEq)]
struct HtmlSvgRequest {
    key: HtmlSvgKey,
    version: HtmlSvgVersion,
}

struct HtmlSvgReply {
    request: HtmlSvgRequest,
    job_id: Option<u64>,
    result: Result<CachedSvgGraphic, String>,
}

struct HtmlSvgWorker {
    mailbox: Arc<LiveMailbox<HtmlSvgRequest>>,
    replies: mpsc::Receiver<HtmlSvgReply>,
}

impl Drop for HtmlSvgWorker {
    fn drop(&mut self) {
        self.mailbox.close();
    }
}

struct HtmlSvgCache {
    values: HashMap<HtmlSvgKey, HtmlSvgEntry>,
    order: VecDeque<HtmlSvgKey>,
    total_bytes: usize,
    /// 即使纹理被 LRU 淘汰或隐藏标签回收，仍保留逻辑尺寸以防止滚动跳动。
    size_hints: HashMap<u64, (f32, f32)>,
    visible_frame: u64,
    seen: HashMap<HtmlSvgKey, u64>,
    refused: HashMap<HtmlSvgKey, usize>,
    worker: Option<HtmlSvgWorker>,
    notify: RenderNotify,
    next_job_id: u64,
    display_scale: f32,
}

impl Default for HtmlSvgCache {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            size_hints: HashMap::new(),
            visible_frame: 0,
            seen: HashMap::new(),
            refused: HashMap::new(),
            worker: None,
            notify: RenderNotify::default(),
            next_job_id: 0,
            display_scale: DEFAULT_DISPLAY_SCALE,
        }
    }
}

impl HtmlSvgCache {
    fn touch(&mut self, key: &HtmlSvgKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn mark_visible(&mut self, key: &HtmlSvgKey, frame: u64) {
        if frame != self.visible_frame {
            self.visible_frame = frame;
            self.seen.retain(|_, seen| frame.wrapping_sub(*seen) <= 1);
            self.refused.retain(|key, _| self.seen.contains_key(key));
        }
        self.seen.insert(key.clone(), frame);
    }

    fn ensure_worker(&mut self) -> Result<&HtmlSvgWorker, String> {
        if self.worker.is_none() {
            let mailbox = Arc::new(LiveMailbox::<HtmlSvgRequest>::new());
            let worker_mailbox = Arc::clone(&mailbox);
            // 限制等待主线程接收的位图数量，避免后台快于绘制时积压大图。
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let notify = self.notify.clone();
            std::thread::Builder::new()
                .name("pumice-html-svg".to_owned())
                .spawn(move || {
                    let mut fonts = FontState::new_sandboxed();
                    while let Some(job) = worker_mailbox.recv_timeout(HTML_SVG_IDLE_TIMEOUT) {
                        let (request, job_id) = match job {
                            NextJob::Live { key, job_id, .. } => (key, Some(job_id)),
                            NextJob::Card { key, .. } => (key, None),
                        };
                        let bounds = html_svg_raster_bounds(request.key.raster_edge);
                        let result = svg_raster::rasterize_sandboxed_svg_bytes(
                            request.key.raw_xml.as_bytes(),
                            Some(&request.key.fg_hex),
                            bounds,
                            &mut fonts,
                        )
                        .map(|(raster, (width, height))| CachedSvgGraphic {
                            image: raster.image,
                            width,
                            height,
                            byte_len: raster.byte_len,
                        });
                        if reply_tx
                            .send(HtmlSvgReply {
                                request,
                                job_id,
                                result,
                            })
                            .is_err()
                        {
                            break;
                        }
                        notify.wake();
                    }
                })
                .map_err(|err| format!("无法启动 SVG 光栅线程：{err}"))?;
            self.worker = Some(HtmlSvgWorker {
                mailbox,
                replies: reply_rx,
            });
        }
        Ok(self.worker.as_ref().expect("worker initialized"))
    }

    fn submit(
        &mut self,
        key: &HtmlSvgKey,
        version: HtmlSvgVersion,
        editing: bool,
    ) -> Option<Result<CachedSvgGraphic, String>> {
        let job_id = editing.then(|| {
            self.next_job_id = self.next_job_id.wrapping_add(1);
            self.next_job_id
        });
        let request = HtmlSvgRequest {
            key: key.clone(),
            version,
        };
        for _ in 0..2 {
            let sent = match self.ensure_worker() {
                Ok(worker) => worker.mailbox.send(request.clone(), job_id, 1.0),
                Err(err) => return Some(Err(err)),
            };
            match sent {
                SendResult::Queued { superseded } => {
                    if let Some((old, id)) = superseded
                        && self.is_pending(&old, Some(id))
                    {
                        self.values.remove(&old.key);
                    }
                    self.values
                        .insert(key.clone(), HtmlSvgEntry::Pending { version, job_id });
                    return None;
                }
                SendResult::Closed => {
                    self.worker = None;
                    self.values
                        .retain(|_, entry| !matches!(entry, HtmlSvgEntry::Pending { .. }));
                }
            }
        }
        Some(Err("SVG 后台光栅通道已关闭".to_owned()))
    }

    fn is_pending(&self, request: &HtmlSvgRequest, job_id: Option<u64>) -> bool {
        matches!(
            self.values.get(&request.key),
            Some(HtmlSvgEntry::Pending { version, job_id: id })
                if *version == request.version && *id == job_id
        )
    }

    fn recently_visible(&self, key: &HtmlSvgKey) -> bool {
        self.seen.contains_key(key)
    }

    fn can_admit(&self, bytes: usize) -> bool {
        let mut pinned_items = 0;
        let mut pinned_bytes = 0;
        for key in &self.order {
            if self.recently_visible(key) {
                pinned_items += 1;
                if let Some(HtmlSvgEntry::Finished(Ok(graphic))) = self.values.get(key) {
                    pinned_bytes += graphic.byte_len;
                }
            }
        }
        pinned_items < MAX_HTML_SVG_CACHE && pinned_bytes + bytes <= MAX_HTML_SVG_CACHE_BYTES
    }

    fn admit(
        &mut self,
        key: HtmlSvgKey,
        result: Result<CachedSvgGraphic, String>,
        retired: &mut Vec<Arc<RenderImage>>,
    ) {
        let bytes = result.as_ref().map_or(0, |graphic| {
            self.size_hints
                .insert(key.raw_hash, (graphic.width, graphic.height));
            graphic.byte_len
        });
        // 只淘汰离开视口的位图；预算满时保留尺寸占位，避免可见图轮流重排队。
        if !self.can_admit(bytes) {
            if self.recently_visible(&key) {
                self.refused.insert(key, bytes);
            }
            return;
        }
        while self.order.len() >= MAX_HTML_SVG_CACHE
            || self.total_bytes + bytes > MAX_HTML_SVG_CACHE_BYTES
        {
            let Some(pos) = self
                .order
                .iter()
                .position(|key| !self.recently_visible(key))
            else {
                return;
            };
            if let Some(old) = self.order.remove(pos)
                && let Some(HtmlSvgEntry::Finished(Ok(graphic))) = self.values.remove(&old)
            {
                self.total_bytes -= graphic.byte_len;
                retired.push(graphic.image);
            }
        }
        self.refused.remove(&key);
        self.touch(&key);
        self.values.insert(key, HtmlSvgEntry::Finished(result));
        self.total_bytes += bytes;
    }

    fn accept_reply(
        &mut self,
        reply: HtmlSvgReply,
        version: HtmlSvgVersion,
        retired: &mut Vec<Arc<RenderImage>>,
    ) -> bool {
        if !self.is_pending(&reply.request, reply.job_id) {
            return false;
        }
        self.values.remove(&reply.request.key);
        if reply.request.version != version {
            return false;
        }
        self.admit(reply.request.key, reply.result, retired);
        true
    }

    fn take_rasters(&mut self) -> Vec<Arc<RenderImage>> {
        // 丢弃回复通道并关闭队列，旧任务无法把结果带入重载后的文档。
        self.worker = None;
        self.order.clear();
        self.seen.clear();
        self.refused.clear();
        self.total_bytes = 0;
        self.values
            .drain()
            .filter_map(|(_, entry)| match entry {
                HtmlSvgEntry::Finished(Ok(graphic)) => Some(graphic.image),
                _ => None,
            })
            .collect()
    }
}

fn html_svg_raster_bounds(edge: u16) -> RasterBounds {
    let mut bounds = RasterBounds::picture_svg_for_dpi(DEFAULT_DISPLAY_SCALE);
    // 裸 SVG 是矢量图，绘制精度由当前显示框的物理尺寸决定。
    bounds.target_scale = f32::MAX;
    bounds.max_edge_px = f32::from(edge);
    bounds
}

/// HTML 裸 SVG 后台光栅器，预算同时约束缓存条目和像素字节。
pub(super) struct HtmlSvgRenderer {
    cache: RefCell<HtmlSvgCache>,
}

impl HtmlSvgRenderer {
    pub(super) fn new() -> Self {
        Self {
            cache: RefCell::new(HtmlSvgCache::default()),
        }
    }

    pub(super) fn set_scale_factor(&self, scale_factor: f32) {
        self.cache.borrow_mut().display_scale = normalize_display_scale(scale_factor);
    }

    pub(super) fn raster_edge(&self, width: f32, height: f32) -> u16 {
        let edge = width.max(height) * self.cache.borrow().display_scale;
        // 合并接近的视口尺寸，避免因几像素变化重新光栅化。
        ((edge / 64.0).ceil() * 64.0).clamp(64.0, 4096.0) as u16
    }

    pub(super) fn get(
        &self,
        key: &HtmlSvgKey,
        frame: Option<u64>,
        editing: bool,
        version: HtmlSvgVersion,
    ) -> Option<Result<CachedSvgGraphic, String>> {
        let mut cache = self.cache.borrow_mut();
        if let Some(frame) = frame {
            cache.mark_visible(key, frame);
        }
        match cache.values.get(key) {
            Some(HtmlSvgEntry::Finished(result)) => {
                let result = result.clone();
                cache.touch(key);
                return Some(result);
            }
            Some(HtmlSvgEntry::Pending {
                version: pending, ..
            }) if *pending == version => return None,
            _ => {}
        }
        if key.raw_xml.len() > pumice_storage::MAX_SVG_SOURCE_BYTES {
            return Some(Err("SVG 内容过大".to_owned()));
        }
        frame?;
        if cache
            .refused
            .get(key)
            .is_some_and(|&bytes| !cache.can_admit(bytes))
        {
            return None;
        }
        cache.submit(key, version, editing)
    }

    pub(super) fn size_hint_for_raw(&self, raw_xml: &str) -> Option<(f32, f32)> {
        let raw_hash = hash_raw_svg(raw_xml);
        self.cache.borrow().size_hints.get(&raw_hash).copied()
    }

    pub(super) fn pending(&self) -> bool {
        self.cache
            .borrow()
            .values
            .values()
            .any(|entry| matches!(entry, HtmlSvgEntry::Pending { .. }))
    }

    pub(super) fn notifier(&self) -> RenderNotify {
        self.cache.borrow().notify.clone()
    }

    pub(super) fn poll(&self, version: HtmlSvgVersion, cx: &mut App) -> bool {
        let mut cache = self.cache.borrow_mut();
        let mut changed = false;
        let mut retired = Vec::new();
        while let Some(reply) = cache
            .worker
            .as_ref()
            .map(|worker| worker.replies.try_recv())
        {
            match reply {
                Ok(reply) => changed |= cache.accept_reply(reply, version, &mut retired),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    cache.worker = None;
                    cache
                        .values
                        .retain(|_, entry| !matches!(entry, HtmlSvgEntry::Pending { .. }));
                }
            }
        }
        drop(cache);
        for image in retired {
            cx.drop_image(image, None);
        }
        changed
    }

    /// 回收纹理并保留尺寸提示，供隐藏或关闭标签调用。
    pub(super) fn take_rasters(&self) -> Vec<Arc<RenderImage>> {
        self.cache.borrow_mut().take_rasters()
    }

    pub(super) fn clear_for_document(&self) -> Vec<Arc<RenderImage>> {
        let mut cache = self.cache.borrow_mut();
        cache.size_hints.clear();
        cache.take_rasters()
    }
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
    /// 非空时表示光标显示在该 HTML `<table>` 的下方渲染预览内（而非上方源码卡内）。
    pub(super) caret_in_preview: Option<usize>,
    pub(super) previews: RefCell<HashMap<usize, HtmlPreviewState>>,
    pub(super) layouts: RefCell<HashMap<usize, (u64, HtmlBlockSegments)>>,
    pub(super) table_scrolls:
        RefCell<HashMap<(usize, usize), (ScrollHandle, Rc<RefCell<crate::ui::HorizontalScrollbarState>>)>>,
    pub(super) press: Option<HtmlPressPending>,
    pub(super) error_wake_pending: Cell<bool>,
    pub(super) error_timer: Option<Task<()>>,
    pub(super) svg_renderer: Rc<HtmlSvgRenderer>,
    pub(super) svg_watch: Option<Task<()>>,
}

impl HtmlFeatureState {
    pub(super) fn new() -> Self {
        Self {
            edit: None,
            caret_in_preview: None,
            previews: RefCell::new(HashMap::new()),
            layouts: RefCell::new(HashMap::new()),
            table_scrolls: RefCell::new(HashMap::new()),
            press: None,
            error_wake_pending: Cell::new(false),
            error_timer: None,
            svg_renderer: Rc::new(HtmlSvgRenderer::new()),
            svg_watch: None,
        }
    }

    pub(super) fn html_table_scroll(
        &self,
        block_start: usize,
        table_index: usize,
    ) -> (ScrollHandle, Rc<RefCell<crate::ui::HorizontalScrollbarState>>) {
        self.table_scrolls
            .borrow_mut()
            .entry((block_start, table_index))
            .or_insert_with(|| {
                (
                    ScrollHandle::new(),
                    Rc::new(RefCell::new(crate::ui::HorizontalScrollbarState::default())),
                )
            })
            .clone()
    }

    /// 文档替换编辑后按 `StickyLeft` 规则平移 HTML 编辑态与预览缓存偏移。
    pub(super) fn on_edit(&mut self, range: &Range<usize>, inserted_len: usize) {
        shift_option_offset(&mut self.edit, range, inserted_len, ShiftRule::StickyLeft);
        shift_option_offset(
            &mut self.caret_in_preview,
            range,
            inserted_len,
            ShiftRule::StickyLeft,
        );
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
        self.caret_in_preview = None;
        if clear_press {
            self.press = None;
        }
    }

    /// 切换/重载文档时清空全部文档级 HTML 编辑与缓存态。
    pub(super) fn reset_for_document(&mut self, window: &mut Window, cx: &mut App) {
        self.edit = None;
        self.caret_in_preview = None;
        self.previews.borrow_mut().clear();
        self.layouts.borrow_mut().clear();
        self.table_scrolls.borrow_mut().clear();
        self.press = None;
        self.error_wake_pending.set(false);
        self.error_timer = None;
        self.svg_watch = None;
        for image in self.svg_renderer.clear_for_document() {
            cx.drop_image(image, Some(window));
        }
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
        if self.editor.source {
            return false;
        }
        if focused && self.html.edit == Some(block.range.start) {
            return true;
        }
        // 鼠标按下待判定或拖选进行中，不自动展开 HTML 源码卡片。
        if self.html.press.is_some() || !matches!(self.editor.text_drag, TextDrag::Idle) {
            return false;
        }
        if self.editor.current_hit_overlaps(&block.range) {
            return true;
        }
        if !focused {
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
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("<table"))
        {
            let tr_count = count_html_table_rows(&trimmed_src).max(1) as f32;
            let row_h = (self.scale.grid_row_line_h() + self.scale.cell_pad_y() * 2.0).max(28.0);
            (tr_count * row_h + 4.0).clamp(32.0, 960.0 * self.scale.text_scale.max(1.0))
        } else if trimmed_src
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("<svg"))
            && let Some((w, h)) = self.html.svg_renderer.size_hint_for_raw(
                strip_html_quote_prefixes(
                    trimmed_src,
                    html_quote_depth(doc, block.range.start),
                    false,
                )
                .trim(),
            )
        {
            let zoom = self.scale.zoom_scale.max(0.25);
            let max_w = content_width.max(64.0);
            let max_h = (layout::PICTURE_BLOCK_MAX_H * zoom).max(64.0);
            let scaled_w = (w.max(1.0) * zoom).max(1.0);
            let scaled_h = (h.max(1.0) * zoom).max(1.0);
            let scale = (max_w / scaled_w).min(max_h / scaled_h).min(1.0);
            (scaled_h * scale).max(20.0)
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
        self.html.caret_in_preview = None;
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
            self.html.caret_in_preview = None;
        }
        Some(target.unwrap_or(head))
    }

    pub(super) fn finish_html(&mut self, block_start: usize, cx: &mut Context<Self>) {
        let Some(block) = self.html_block_by_start(block_start).cloned() else {
            self.html.edit = None;
            self.html.caret_in_preview = None;
            return;
        };
        self.html.edit = None;
        self.html.caret_in_preview = None;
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

    /// 监听后台裸 `<svg>` 光栅任务完成事件，仅局部重排包含 SVG 的 HTML 块并刷新视图。
    pub(super) fn watch_html_svgs(&mut self, cx: &mut Context<Self>) {
        if self.html.svg_watch.is_some() || !self.html.svg_renderer.pending() {
            return;
        }
        let notify = self.html.svg_renderer.notifier();
        self.html.svg_watch = Some(cx.spawn(async move |weak, cx| {
            loop {
                let notified = notify.notified();
                let still_pending = weak
                    .update(cx, |this, cx| {
                        let version = (this.editor.generation, this.editor.doc.revision());
                        let changed = this.html.svg_renderer.poll(version, cx);
                        if changed && !this.editor.source {
                            let offsets = this.editor.view_syntax().map_or_else(Vec::new, |md| {
                                let (doc, _) = this.editor.view();
                                md.html_blocks
                                    .iter()
                                    .filter(|block| {
                                        let slice = doc.slice(block.range.clone());
                                        slice.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"<svg"))
                                    })
                                    .map(|block| block.range.start)
                                    .collect::<Vec<_>>()
                            });
                            if offsets.is_empty() {
                                cx.notify();
                            } else {
                                this.relayout_html_blocks(offsets, cx);
                            }
                        }
                        let pending = this.html.svg_renderer.pending();
                        if !pending {
                            this.html.svg_watch = None;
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

    fn relayout_html_blocks(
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

    /// 只拦截单个折叠 HTML 块内的部分选区，跨块编辑交给文档规划器。
    pub(super) fn collapsed_html_selection_edit(
        &self,
        range: &Range<usize>,
    ) -> Option<Range<usize>> {
        let selected = self.editor.selection.range();
        if self.editor.source || range.start >= selected.end || selected.start >= range.end {
            return None;
        }
        self.editor.analysis()?.html_blocks.iter().find_map(|block| {
            let span = &block.range;
            (self.html.edit != Some(span.start)
                && is_partial_html_selection(span, &selected)
                && is_partial_html_selection(span, range))
                .then(|| span.clone())
        })
    }

    pub(super) fn html_block_left_empty(&self, start: usize, source: &str) -> bool {
        let depth = html_quote_depth(&self.editor.doc, start);
        html_has_only_empty_tags(&strip_html_quote_prefixes(source, depth, true))
    }

    /// 当一次编辑超出渲染文本能安全替换的范围时，保留选区并显示它覆盖的源码。
    pub(super) fn reveal_html_edit_selection(&mut self, start: usize, cx: &mut Context<Self>) {
        self.html.edit = Some(start);
        self.html.caret_in_preview = None;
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
            self.html.caret_in_preview = None;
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
        let is_table = self
            .html_block_by_start(pending.block_start)
            .is_some_and(|b| is_html_table_block(&self.editor.doc.slice(b.range.clone())));
        if is_table {
            self.math.edit = None;
            self.diagram.edit = None;
            self.suggest.emoji_edit = None;
            self.html.edit = Some(pending.block_start);
            self.html.caret_in_preview = Some(pending.block_start);
            let caret = pending.anchor_src.unwrap_or(pending.block_start);
            self.editor.selection = Selection::caret(caret);
            self.editor.preferred_x.set(None);
            self.editor.caret_on = true;
            self.editor.focus.focus(window);
            self.sync_source_reveals_for(RevealKind::Html, Some(pending.block_start));
            cx.notify();
            return;
        }
        if pending.clickable_to_open {
            self.open_html(pending.block_start, window, cx);
        } else if let Some(src) = pending.anchor_src {
            self.html.edit = Some(pending.block_start);
            self.html.caret_in_preview = None;
            self.editor.focus.focus(window);
            self.editor.caret_on = true;
            self.editor.selection = Selection::caret(src);
            self.editor.preferred_x.set(None);
            self.sync_source_reveals_for(RevealKind::Html, Some(pending.block_start));
            cx.notify();
        }
    }

    fn html_caret_rel_for(&self, block: &HtmlBlock, window: &Window) -> Option<usize> {
        if self.readonly
            || self.editor.source
            || !self.editor.caret_on
            || self.html.caret_in_preview != Some(block.range.start)
            || !self.should_show_caret(window)
        {
            return None;
        }
        let (_, selection) = self.editor.view();
        html_caret_relative_offset(&block.range, selection.range())
    }

    /// 返回当前光标驻留于下方渲染态 HTML `<table>` 单元格内时的文档块区间。
    pub(in super::super) fn active_html_preview_table_block(&self) -> Option<Range<usize>> {
        if self.readonly || self.editor.source {
            return None;
        }
        let start = self.html.caret_in_preview?;
        if self.html.edit != Some(start) {
            return None;
        }
        let block = self.html_block_by_start(start)?;
        let sel = self.editor.selection.range();
        if sel.start < block.range.start || sel.end > block.range.end {
            return None;
        }
        let slice = self.editor.doc.slice(block.range.clone());
        is_html_table_block(&slice).then(|| block.range.clone())
    }

    /// 在渲染态 HTML `<table>` 内就地执行安全文本编辑（自动转义 `< > &` 与 `\n -> <br>`），保持光标留在表格内。
    pub(in super::super) fn replace_html_preview_edit(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(block) = self.active_html_preview_table_block() else {
            return false;
        };
        let block_start = block.start;
        let doc_slice = self.editor.doc.slice(block.clone());
        if range.is_empty() {
            if replacement.is_empty() {
                return true;
            }
            let rel = range.start.saturating_sub(block_start);
            if !is_safe_html_text_offset(&doc_slice, rel) {
                self.html.caret_in_preview = None;
                cx.notify();
                return false;
            }
            let escaped = html_escape_text(replacement);
            let after = Selection::caret(range.start + escaped.len());
            self.replace_with_inner(
                range,
                &escaped,
                None,
                Some(after),
                false,
                false,
                true,
                cx,
            );
            self.html.caret_in_preview = Some(block_start);
            return true;
        }
        let local = range.start.saturating_sub(block_start)..range.end.saturating_sub(block_start);
        if let Some((edited, caret)) = replace_html_selection(&doc_slice, local, replacement) {
            let after = Selection::caret(block_start + caret);
            self.replace_with_inner(
                block,
                &edited,
                None,
                Some(after),
                false,
                false,
                true,
                cx,
            );
            self.html.caret_in_preview = Some(block_start);
            return true;
        }
        self.html.caret_in_preview = None;
        cx.notify();
        false
    }

    /// 在渲染态 HTML `<table>` 内执行单字符/实体/换行或选区删除，禁止越界吞掉 `<td>`/`</td>` 等结构标签。
    pub(in super::super) fn erase_in_html_preview(
        &mut self,
        forward: bool,
        word_mode: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(block) = self.active_html_preview_table_block() else {
            return false;
        };
        let range = self.editor.selection.range();
        if !range.is_empty() {
            return self.replace_html_preview_edit(range, "", cx);
        }
        let block_start = block.start;
        let doc_slice = self.editor.doc.slice(block.clone());
        let rel_head = range.start.saturating_sub(block_start);
        let Some(del_abs) = find_html_preview_delete_range(
            &doc_slice,
            &self.editor.doc,
            block_start,
            rel_head,
            forward,
            word_mode,
        ) else {
            return true;
        };
        let after = Selection::caret(del_abs.start);
        self.replace_with_inner(del_abs, "", None, Some(after), false, false, true, cx);
        self.html.caret_in_preview = Some(block_start);
        true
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
        window: &mut Window,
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
        let caret_rel = self.html_caret_rel_for(block, window);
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
                    false,
                    selection,
                    selection_color,
                    caret_rel,
                    link_clicked,
                    window,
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
        window: &mut Window,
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
                true,
                self.html_selection_for(block),
                selection_color,
                self.html_caret_rel_for(block, window),
                Rc::new(Cell::new(false)),
                window,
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
                        false,
                        HtmlSelectionSource::None,
                        selection_color,
                        None,
                        Rc::new(Cell::new(false)),
                        window,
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

/// 粗略统计 HTML `<table>` 中的 `<tr>` 数量，用于高度估算（大小写不敏感）。
fn count_html_table_rows(src: &str) -> usize {
    let bytes = src.as_bytes();
    let mut count = 0usize;
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1].eq_ignore_ascii_case(&b't')
            && bytes[i + 2].eq_ignore_ascii_case(&b'r')
            && bytes
                .get(i + 3)
                .is_some_and(|&b| b == b'>' || b == b'/' || b.is_ascii_whitespace())
        {
            count += 1;
            i += 3;
            continue;
        }
        i += 1;
    }
    count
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
    html_selection_plain_text_inner(nodes, selection, separator, 0)
}

fn html_selection_plain_text_inner(
    nodes: &[HtmlNode],
    selection: &Range<usize>,
    separator: &str,
    depth: usize,
) -> String {
    if depth >= HTML_MAX_NESTING_DEPTH {
        return String::new();
    }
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
                html_selection_plain_text_inner(
                    &element.children,
                    selection,
                    child_separator,
                    depth + 1,
                )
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

fn is_html_table_block(src: &str) -> bool {
    let trimmed = src.trim_start();
    trimmed
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("<table"))
        && trimmed
            .as_bytes()
            .get(6)
            .is_none_or(|&b| b == b'>' || b == b'/' || b.is_ascii_whitespace())
}

fn html_escape_text(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '\r' => {}
            '\n' => escaped.push_str("<br>"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn is_safe_html_text_offset(source: &str, rel_off: usize) -> bool {
    let Ok(tree) = parse_html_fragment(source) else {
        return false;
    };
    fn walk(nodes: &[HtmlNode], rel_off: usize, depth: usize) -> bool {
        if depth >= HTML_MAX_NESTING_DEPTH {
            return false;
        }
        for node in nodes {
            match node {
                HtmlNode::Text(text) => {
                    for span in &text.spans {
                        if span.local.len() == span.source.len() {
                            if rel_off >= span.source.start && rel_off <= span.source.end {
                                return true;
                            }
                        } else if rel_off == span.source.start || rel_off == span.source.end {
                            return true;
                        }
                    }
                }
                HtmlNode::Element(el) if el.style.display != Some(HtmlDisplay::None) => {
                    if el.tag == "br" && rel_off == el.source.end {
                        return true;
                    }
                    if matches!(el.tag.as_str(), "td" | "th")
                        && el.children.is_empty()
                        && rel_off == el.source.end
                    {
                        return true;
                    }
                    if walk(&el.children, rel_off, depth + 1) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }
    walk(&tree.nodes, rel_off, 0)
}

fn find_html_preview_delete_range(
    source: &str,
    doc: &Document,
    block_start: usize,
    rel_head: usize,
    forward: bool,
    word_mode: bool,
) -> Option<Range<usize>> {
    let tree = parse_html_fragment(source).ok()?;
    fn walk(
        nodes: &[HtmlNode],
        doc: &Document,
        block_start: usize,
        rel_head: usize,
        forward: bool,
        word_mode: bool,
        depth: usize,
    ) -> Option<Range<usize>> {
        if depth >= HTML_MAX_NESTING_DEPTH {
            return None;
        }
        for node in nodes {
            match node {
                HtmlNode::Text(text) => {
                    for span in &text.spans {
                        let hit = if forward {
                            rel_head >= span.source.start && rel_head < span.source.end
                        } else {
                            rel_head > span.source.start && rel_head <= span.source.end
                        };
                        if !hit {
                            continue;
                        }
                        if span.local.len() != span.source.len() {
                            return Some(
                                (block_start + span.source.start)..(block_start + span.source.end),
                            );
                        }
                        let lo = block_start + span.source.start;
                        let hi = block_start + span.source.end;
                        let head = (block_start + rel_head).clamp(lo, hi);
                        let other = if word_mode {
                            doc.word_boundary(head, forward).clamp(lo, hi)
                        } else {
                            doc.grapheme(head, forward).clamp(lo, hi)
                        };
                        let del = head.min(other)..head.max(other);
                        return (!del.is_empty()).then_some(del);
                    }
                }
                HtmlNode::Element(el) if el.style.display != Some(HtmlDisplay::None) => {
                    if el.tag == "br"
                        && ((forward && rel_head == el.source.start)
                            || (!forward && rel_head == el.source.end))
                    {
                        return Some((block_start + el.source.start)..(block_start + el.source.end));
                    }
                    if let Some(found) = walk(
                        &el.children,
                        doc,
                        block_start,
                        rel_head,
                        forward,
                        word_mode,
                        depth + 1,
                    ) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }
    walk(&tree.nodes, doc, block_start, rel_head, forward, word_mode, 0)
}

/// 只替换渲染选区覆盖的文本，保留单元格、行和内联元素的 HTML 标签。
pub(super) fn replace_html_selection(
    source: &str,
    selection: Range<usize>,
    replacement: &str,
) -> Option<(String, usize)> {
    fn collect(
        nodes: &[HtmlNode],
        selection: &Range<usize>,
        ranges: &mut Vec<Range<usize>>,
        depth: usize,
    ) {
        if depth >= HTML_MAX_NESTING_DEPTH {
            return;
        }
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
                    collect(&element.children, selection, ranges, depth + 1);
                }
                _ => {}
            }
        }
    }

    let tree = parse_html_fragment(source).ok()?;
    let mut ranges = Vec::new();
    collect(&tree.nodes, &selection, &mut ranges, 0);
    let first = ranges.first()?.start;
    let escaped = html_escape_text(replacement);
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

fn is_partial_html_selection(span: &Range<usize>, selection: &Range<usize>) -> bool {
    !selection.is_empty()
        && span.start <= selection.start
        && selection.end <= span.end
        && selection != span
}

/// 删除可见文本后仍有媒体、分割线或源码文本的 HTML 块需要保留。
fn html_has_only_empty_tags(source: &str) -> bool {
    fn empty(nodes: &[HtmlNode]) -> bool {
        nodes.iter().all(|node| match node {
            HtmlNode::Text(text) => text.text.trim().is_empty(),
            HtmlNode::Element(element) => {
                !pumice_core::html_tag_has_own_content(&element.tag) && empty(&element.children)
            }
        })
    }
    parse_html_fragment(source).is_ok_and(|tree| empty(&tree.nodes))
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
        html_block_at_caret, html_has_only_empty_tags, html_selection_plain_text,
        is_partial_html_selection, parse_html_fragment, replace_html_selection,
    };

    #[test]
    fn collapsed_html_guard_only_accepts_partial_selections_inside_one_block() {
        let block = 5..40;
        assert!(is_partial_html_selection(&block, &(5..20)));
        assert!(is_partial_html_selection(&block, &(20..40)));
        for range in [4..20, 20..41, 4..41, 5..40, 20..20] {
            assert!(!is_partial_html_selection(&block, &range));
        }
    }

    #[test]
    fn removing_last_rendered_html_text_distinguishes_empty_tags_and_media() {
        for (source, empty) in [
            ("<div><strong>正文</strong></div>", true),
            ("<div><strong>正文</strong><img src='a.png'></div>", false),
            ("<div><strong>正文</strong><hr></div>", false),
        ] {
            let start = source.find("正文").unwrap();
            let (after, _) = replace_html_selection(source, start..start + "正文".len(), "").unwrap();
            assert_eq!(html_has_only_empty_tags(&after), empty, "{after}");
        }
    }

    fn svg_key(raw: &str) -> super::HtmlSvgKey {
        super::HtmlSvgKey {
            raw_hash: super::hash_raw_svg(raw),
            raw_xml: std::sync::Arc::from(raw),
            fg_hex: "#000000".into(),
            raster_edge: 128,
        }
    }

    fn svg_graphic(byte_len: usize) -> super::CachedSvgGraphic {
        // 用小图模拟大条目的字节开销，验证缓存预算与 size_hints 保留且避免测试分配大像素图。
        super::CachedSvgGraphic {
            image: std::sync::Arc::new(gpui::RenderImage::new([image::Frame::new(
                image::RgbaImage::new(1, 1),
            )])),
            width: 120.0,
            height: 60.0,
            byte_len,
        }
    }

    #[test]
    fn svg_cache_evicts_raster_bytes_in_recent_use_order() {
        let renderer = super::HtmlSvgRenderer::new();
        let k1 = svg_key("<svg id='1'/>");
        let k2 = svg_key("<svg id='2'/>");
        let k3 = svg_key("<svg id='3'/>");
        let graphic = || svg_graphic(super::MAX_HTML_SVG_CACHE_BYTES / 2);
        let mut retired = Vec::new();
        renderer
            .cache
            .borrow_mut()
            .admit(k1.clone(), Ok(graphic()), &mut retired);
        let second = graphic();
        let second_image = second.image.clone();
        renderer
            .cache
            .borrow_mut()
            .admit(k2.clone(), Ok(second), &mut retired);
        assert!(renderer.get(&k1, None, false, (1, 0)).is_some());
        renderer
            .cache
            .borrow_mut()
            .admit(k3.clone(), Ok(graphic()), &mut retired);
        assert!(renderer.get(&k1, None, false, (1, 0)).is_some());
        assert!(renderer.get(&k2, None, false, (1, 0)).is_none());
        assert!(renderer.get(&k3, None, false, (1, 0)).is_some());
        assert_eq!(retired.len(), 1);
        assert!(std::sync::Arc::ptr_eq(&retired[0], &second_image));
        assert_eq!(renderer.take_rasters().len(), 2);
        assert_eq!(
            renderer.size_hint_for_raw("<svg id='1'/>"),
            Some((120.0, 60.0))
        );
    }

    #[test]
    fn visible_svg_keeps_its_raster_when_another_visible_result_exceeds_budget() {
        let renderer = super::HtmlSvgRenderer::new();
        let first = svg_key("<svg id='first'/>");
        let next = svg_key("<svg id='next'/>");
        let graphic = || svg_graphic(super::MAX_HTML_SVG_CACHE_BYTES * 3 / 4);
        let mut retired = Vec::new();
        {
            let mut cache = renderer.cache.borrow_mut();
            cache.mark_visible(&first, 1);
            cache.mark_visible(&next, 1);
            cache.admit(first.clone(), Ok(graphic()), &mut retired);
            cache.admit(next.clone(), Ok(graphic()), &mut retired);
        }
        assert!(retired.is_empty());
        assert!(renderer.get(&first, Some(2), false, (1, 0)).is_some());
        assert!(renderer.get(&next, Some(2), false, (1, 0)).is_none());
        assert!(!renderer.pending());
        let mut cache = renderer.cache.borrow_mut();
        cache.mark_visible(&next, 4);
        cache.admit(next.clone(), Ok(graphic()), &mut retired);
        assert_eq!(retired.len(), 1);
        assert!(cache.values.contains_key(&next));
    }

    #[test]
    fn svg_preview_raster_uses_display_edge_and_discards_stale_replies() {
        let renderer = super::HtmlSvgRenderer::new();
        let edge = renderer.raster_edge(48.0, 48.0);
        let mut fonts = super::FontState::new_sandboxed();
        let xml = br#"<svg width="2000" height="2000"><rect width="2000" height="2000"/></svg>"#;
        let (raster, logical) = super::svg_raster::rasterize_sandboxed_svg_bytes(
            xml,
            None,
            super::html_svg_raster_bounds(edge),
            &mut fonts,
        )
        .unwrap();
        assert_eq!(logical, (2000.0, 2000.0));
        assert_eq!(raster.image.size(0).width.0, i32::from(edge));

        let key = svg_key("<svg id='old'/>");
        let mut cache = renderer.cache.borrow_mut();
        cache.values.insert(
            key.clone(),
            super::HtmlSvgEntry::Pending {
                version: (1, 0),
                job_id: None,
            },
        );
        let reply = super::HtmlSvgReply {
            request: super::HtmlSvgRequest {
                key: key.clone(),
                version: (1, 0),
            },
            job_id: None,
            result: Ok(svg_graphic(4096)),
        };
        assert!(!cache.accept_reply(reply, (1, 1), &mut Vec::new()));
        assert!(!cache.values.contains_key(&key));
        assert!(cache.size_hints.is_empty());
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

    #[test]
    fn rendered_html_table_edit_preserves_blank_lines_and_span_attrs() {
        let source = "<table>\n  <thead>\n    <tr>\n      <th>模块</th>\n      <th colspan=\"2\">跨列合并表头</th>\n      <th colspan=\"3\">跨列合并表头</th>\n    </tr>\n  </thead>\n\n  <tbody>\n    <tr>\n      <td rowspan=\"2\">跨行合并</td>\n      <td>单元格 A</td>\n      <td>单元格 B</td>\n    </tr>\n    <tr>\n      <td>单元格 C</td>\n      <td>单元格 D</td>\n    </tr>\n  </tbody>\n</table>";
        let start = source.find("单元格 A").unwrap();
        let end = start + "单元格 A".len();
        let (edited, _) = replace_html_selection(source, start..end, "新值").unwrap();
        assert!(edited.contains("</thead>\n\n  <tbody>"));
        assert!(edited.contains("colspan=\"2\""));
        assert!(edited.contains("colspan=\"3\""));
        assert!(edited.contains("rowspan=\"2\""));
        assert!(edited.contains("<td>新值</td>"));
        assert_eq!(super::count_html_table_rows(source), 3);
    }

    #[test]
    fn html_preview_table_safe_offset_and_atomic_entity_delete() {
        assert!(super::is_html_table_block("<table><tr><td>A</td></tr></table>"));
        assert!(super::is_html_table_block("\n  <TABLE class='x'></table>"));
        assert!(!super::is_html_table_block("<div><table></table></div>"));
        assert!(!super::is_html_table_block("<tablex></tablex>"));

        let empty = "<table><tr><td class=\"c\"></td></tr></table>";
        let empty_caret = empty.find("></td>").unwrap() + 1;
        let attr_pos = empty.find("class").unwrap();
        assert!(super::is_safe_html_text_offset(empty, empty_caret));
        assert!(!super::is_safe_html_text_offset(empty, attr_pos));

        let with_entity = "<table><tr><td>A&amp;B</td></tr></table>";
        let doc = pumice_core::Document::new(with_entity);
        let after_entity = with_entity.find('B').unwrap();
        let del = super::find_html_preview_delete_range(
            with_entity,
            &doc,
            0,
            after_entity,
            false,
            false,
        )
        .unwrap();
        assert_eq!(&with_entity[del], "&amp;");

        // 紧贴 `<td>` 左侧退格不破坏结构标签。
        let at_td_start = with_entity.find('A').unwrap();
        assert!(
            super::find_html_preview_delete_range(
                with_entity,
                &doc,
                0,
                at_td_start,
                false,
                false
            )
            .is_none()
        );
    }

    #[test]
    fn html_caret_relative_offset_handles_selection_before_or_outside_block_without_underflow() {
        let block = 200..320;
        // 回归：展开下方 HTML 表格源码后点击上方 GFM 表格，`selection.start < block.start` 不得发生无符号减法下溢。
        assert_eq!(super::html_caret_relative_offset(&block, 120..120), None);
        assert_eq!(super::html_caret_relative_offset(&block, 350..350), None);
        assert_eq!(super::html_caret_relative_offset(&block, 210..220), None);
        assert_eq!(super::html_caret_relative_offset(&block, 200..200), Some(0));
        assert_eq!(super::html_caret_relative_offset(&block, 245..245), Some(45));
        assert_eq!(super::html_caret_relative_offset(&block, 320..320), Some(120));
    }
}

/// 将文档绝对光标区间安全换算为 HTML 块内相对偏移（仅当为空选区且落在块内时返回 `Some`）。
fn html_caret_relative_offset(block_range: &Range<usize>, selection: Range<usize>) -> Option<usize> {
    if !selection.is_empty() || selection.end > block_range.end {
        return None;
    }
    selection.start.checked_sub(block_range.start)
}
