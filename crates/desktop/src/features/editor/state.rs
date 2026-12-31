//! 编辑器状态模型：文档、选区、块树、高亮/排版缓存、IME 组合态与拖选快照。

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::*;
use pumice_core::{
    BlockTree, CodeBlock, DocStats, Document, HighlightToken, Markdown, MarkdownOptions, MathKind,
    MathSpan, Rows, Selection, TopBlock, count_doc_stats_from_markdown, highlight_block,
    prefix_boundary,
};

use super::{
    geometry::Geometry, layout::RenderMode, picture_wrap::CachedPictureWrap, projection::RowLayout,
};
use crate::{
    features::outline::Entry as OutlineEntry,
    ui::{
        SmoothScroller,
        anim::{self, Tween},
    },
};

pub const SYNC_PARSE_LIMIT: usize = 64 * 1024;
pub const FAST_OPEN_BYTES: usize = 256 * 1024;
pub const FAST_OPEN_LINES: usize = 4_000;
pub const FULL_PARSE_MAX_BYTES: usize = 4 * 1024 * 1024;
pub const FULL_PARSE_MAX_LINES: usize = 120_000;
pub const MEASURE_ALL_MAX_ITEMS: usize = 1000;
pub const MEASURE_ALL_MAX_BYTES: usize = 256 * 1024;
pub const MEASURE_FRAME_BUDGET: Duration = Duration::from_millis(4);
/// 窗口缩放/最大化/还原后的防抖稳定窗口，期间仅实时重排可见区，暂停离屏全量测高。
pub const RESIZE_SETTLE_DELAY: Duration = Duration::from_millis(120);
/// 缩放稳定后每帧推进离屏高度表重估的时间预算（2.5ms，确保 60–144Hz 不掉帧）。
pub const HEIGHT_RECOMPUTE_BUDGET: Duration = Duration::from_micros(2500);
pub const SCROLLBAR_HOLD: Duration = Duration::from_millis(1200);
pub const SCROLLBAR_MIN_THUMB: f32 = 28.0;
/// 对标 Typora 1.14.18 `scrollAdjust` 默认上下缓冲边距（矮视口在 `viewport.rs` 按比例钳制防震荡）。
pub(super) const SCROLL_ADJUST_MARGIN: f32 = 140.0;
/// 对标 Typora `isScrolling()`：手动滚动后 60ms 内跳过自动滚屏且不补跳。
pub(super) const MANUAL_SCROLL_GUARD: Duration = Duration::from_millis(60);
/// 对标 Typora `lockNativeScroll()`：自动瞬跳真实改变视口后的滚轮屏蔽时长。
pub(super) const NATIVE_SCROLL_LOCK: Duration = Duration::from_millis(100);

/// 后台线程预构建完成的文档快照，供切文件时 O(1) 移交主线程，避免首帧同步解析。
pub struct PrebuiltDocument {
    pub doc: Document,
    pub parsed: Markdown,
    pub block_tree: BlockTree,
    pub rows: Rows,
    pub outline: Vec<OutlineEntry>,
    pub stats: DocStats,
    pub(super) heights: HeightTable,
    pub(super) initial_width: f32,
    pub parsed_complete: bool,
    pub has_prefix_parse: bool,
}

impl PrebuiltDocument {
    /// 在后台线程构建文档模型（使用默认栏宽，主要供单测调用）。
    #[cfg(test)]
    pub fn build(text: &str, options: MarkdownOptions) -> Self {
        let initial_width = 860.0 - crate::ui::theme::metrics::DOC_PAD_X * 2.0;
        Self::build_with_width(text, options, initial_width)
    }

    /// 在后台线程按当前编辑器实际栏宽构建文档模型，避免主线程 `can_reuse_heights` 失败触发双倍高度重建。
    pub fn build_with_width(text: &str, options: MarkdownOptions, initial_width: f32) -> Self {
        let doc = Document::new(text);
        let rows = Rows::new(&doc);
        let open_details = BTreeSet::new();
        let metrics = pumice_core::blocks::BlockMetrics::default();
        let is_small = text.len() <= FAST_OPEN_BYTES && doc.line_count() <= FAST_OPEN_LINES;
        let (parsed, outline, stats, block_tree, parsed_complete, has_prefix_parse) = if is_small {
            let parsed = Markdown::parse_with(text, options);
            let outline = parsed
                .headings
                .iter()
                .map(|heading| OutlineEntry {
                    level: heading.level,
                    title: heading.title.clone(),
                    start: heading.range.start,
                })
                .collect();
            let stats = count_doc_stats_from_markdown(text, &parsed);
            let block_tree =
                BlockTree::build_with_open_details(text, &parsed, &metrics, &open_details);
            (parsed, outline, stats, block_tree, true, true)
        } else {
            let cut = prefix_boundary(text, SYNC_PARSE_LIMIT);
            let (parsed, outline, has_prefix_parse) = if cut > 0 {
                let parsed = Markdown::parse_with(&text[..cut], options);
                let outline = parsed
                    .headings
                    .iter()
                    .map(|heading| OutlineEntry {
                        level: heading.level,
                        title: heading.title.clone(),
                        start: heading.range.start,
                    })
                    .collect();
                (parsed, outline, true)
            } else {
                (Markdown::default(), Vec::new(), false)
            };
            let prefix = has_prefix_parse.then_some((&parsed, cut));
            let block_tree = BlockTree::build_fast_plain(text, prefix, &metrics, &open_details);
            // 大文件首开先用 O(N) 字符计数占位，完整词数由后台任务补齐，不阻塞打开。
            let stats = DocStats {
                words: 0,
                chars: pumice_core::count_markdown_chars(text),
            };
            (parsed, outline, stats, block_tree, false, has_prefix_parse)
        };

        let syntax = has_prefix_parse.then_some(&parsed);
        let len = block_tree.items.len();
        let mut estimates = Vec::with_capacity(len);
        for (ix, block) in block_tree.items.iter().enumerate() {
            estimates.push(super::layout::estimate_live_block_height(
                block,
                ix,
                len,
                &doc,
                syntax,
                initial_width,
                crate::ui::theme::EditorScale::default(),
                &open_details,
                &|_, _| 200.0,
                &|_, _| None,
                &|_, _| None,
                &|_, _| None,
            ));
        }
        let heights = HeightTable::from_estimates(estimates);

        Self {
            doc,
            parsed,
            block_tree,
            rows,
            outline,
            stats,
            heights,
            initial_width,
            parsed_complete,
            has_prefix_parse,
        }
    }
}

const HEIGHT_BLOCK_SIZE: usize = 64;

/// 统一条目高度表：采用 64 项分块汇总加速高度测量与滚动映射（写入 $O(1)$、查询 $O(N/64)$），
/// 彻底消除大文档滚动测高时每帧 $O(N)$ 重建前缀和的瓶颈。
#[derive(Clone, Debug, Default)]
pub(super) struct HeightTable {
    heights: Vec<f32>,
    measured: Vec<bool>,
    block_sums: Vec<f32>,
    total: f32,
    unmeasured_count: usize,
    next_probe_cursor: usize,
}

impl HeightTable {
    pub fn from_estimates(mut estimates: Vec<f32>) -> Self {
        for h in &mut estimates {
            *h = h.max(0.0);
        }
        let len = estimates.len();
        let mut table = Self {
            heights: estimates,
            measured: vec![false; len],
            block_sums: Vec::new(),
            total: 0.0,
            unmeasured_count: len,
            next_probe_cursor: 0,
        };
        table.rebuild_blocks_from(0);
        table
    }

    fn rebuild_blocks_from(&mut self, start_block: usize) {
        let block_count = self.heights.len().div_ceil(HEIGHT_BLOCK_SIZE);
        let start_block = start_block.min(block_count);
        self.block_sums.resize(block_count, 0.0);
        for b in start_block..block_count {
            let lo = b * HEIGHT_BLOCK_SIZE;
            let hi = (lo + HEIGHT_BLOCK_SIZE).min(self.heights.len());
            let mut sum = 0.0f32;
            for &h in &self.heights[lo..hi] {
                sum += h.max(0.0);
            }
            self.block_sums[b] = sum;
        }
        self.total = self.block_sums.iter().copied().sum();
    }

    #[inline]
    fn recompute_block(&mut self, block_ix: usize) {
        let lo = block_ix * HEIGHT_BLOCK_SIZE;
        let hi = (lo + HEIGHT_BLOCK_SIZE).min(self.heights.len());
        let mut sum = 0.0f32;
        for &h in &self.heights[lo..hi] {
            sum += h.max(0.0);
        }
        let old = self.block_sums[block_ix];
        self.block_sums[block_ix] = sum;
        self.total = (self.total + (sum - old)).max(0.0);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.heights.len()
    }

    pub fn unmeasured_count(&self) -> usize {
        self.unmeasured_count
    }

    #[cfg(test)]
    pub fn is_measured(&self, ix: usize) -> bool {
        self.measured.get(ix).copied().unwrap_or(false)
    }

    pub fn height(&self, ix: usize) -> Option<f32> {
        self.heights.get(ix).copied()
    }

    /// 仅在滚动条开始拖拽锁定偏移表或单测校验时按需导出完整前缀和数组。
    pub fn snapshot_offsets(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.heights.len() + 1);
        out.push(0.0);
        let mut acc = 0.0f32;
        for &h in &self.heights {
            acc += h.max(0.0);
            out.push(acc);
        }
        out
    }

    pub fn total_height(&self) -> f32 {
        self.total
    }

    pub fn item_top(&self, item: usize) -> Option<f32> {
        if item >= self.heights.len() {
            return None;
        }
        let b = item / HEIGHT_BLOCK_SIZE;
        let mut acc: f32 = self.block_sums[..b].iter().copied().sum();
        let lo = b * HEIGHT_BLOCK_SIZE;
        for &h in &self.heights[lo..item] {
            acc += h.max(0.0);
        }
        Some(acc)
    }

    pub fn scroll_y_for(&self, scroll: ListOffset) -> f32 {
        let count = self.heights.len();
        if count == 0 {
            return 0.0;
        }
        let ix = scroll.item_ix.min(count - 1);
        let top = self.item_top(ix).unwrap_or(0.0);
        let item_h = self.heights[ix].max(0.0);
        let in_item = f32::from(scroll.offset_in_item).clamp(0.0, item_h);
        top + in_item
    }

    pub fn list_offset_for_y(&self, y: f32) -> ListOffset {
        let count = self.heights.len();
        if count == 0 {
            return top_aligned(0);
        }
        let clamped = y.clamp(0.0, self.total);
        let mut acc = 0.0f32;
        let mut target_block = self.block_sums.len().saturating_sub(1);
        for (b, &sum) in self.block_sums.iter().enumerate() {
            if clamped < acc + sum || b + 1 == self.block_sums.len() {
                target_block = b;
                break;
            }
            acc += sum;
        }
        let lo = target_block * HEIGHT_BLOCK_SIZE;
        let hi = (lo + HEIGHT_BLOCK_SIZE).min(count);
        for ix in lo..hi {
            let h = self.heights[ix].max(0.0);
            if clamped < acc + h || ix + 1 == count {
                return ListOffset {
                    item_ix: ix,
                    offset_in_item: px((clamped - acc).max(0.0)),
                };
            }
            acc += h;
        }
        ListOffset {
            item_ix: count - 1,
            offset_in_item: px(0.0),
        }
    }

    /// 批量写入实测高度，仅 $O(1)$ 更新受影响的 64 项块汇总（彻底告别每帧 $O(N)$ 重建）。
    pub fn set_measured_batch(&mut self, updates: &[(usize, f32)]) -> bool {
        let mut changed = false;
        let mut dirty_blocks: Vec<usize> = Vec::new();
        for &(ix, raw_h) in updates {
            if ix >= self.heights.len() {
                continue;
            }
            let h = raw_h.max(0.0);
            if !self.measured[ix] {
                self.measured[ix] = true;
                self.unmeasured_count = self.unmeasured_count.saturating_sub(1);
            }
            if (self.heights[ix] - h).abs() > 0.05 {
                self.heights[ix] = h;
                let b = ix / HEIGHT_BLOCK_SIZE;
                if !dirty_blocks.contains(&b) {
                    dirty_blocks.push(b);
                }
                changed = true;
            }
        }
        for b in dirty_blocks {
            self.recompute_block(b);
        }
        changed
    }

    /// 将全表标记为未实测（保留现有高度值，微秒级 `fill(false)`），供宽度变化后按需重测。
    pub fn mark_all_unmeasured(&mut self) {
        self.measured.fill(false);
        self.unmeasured_count = self.heights.len();
        self.next_probe_cursor = 0;
    }

    /// 按区间 `[start..start + estimates.len()]` 批量更新估算高度，仅 $O(1)$ 重算受影响的 64 项块汇总。
    /// 当 `keep_measured` 为真时跳过已实测条目，避免覆写视口内刚回写的精确高度。
    pub fn set_estimates_range(
        &mut self,
        start: usize,
        estimates: &[f32],
        keep_measured: bool,
    ) {
        if estimates.is_empty() || start >= self.heights.len() {
            return;
        }
        let end = (start + estimates.len()).min(self.heights.len());
        let mut first_dirty: Option<usize> = None;
        let mut last_dirty = 0usize;
        for (offset, &raw_h) in estimates[..end - start].iter().enumerate() {
            let ix = start + offset;
            if keep_measured && self.measured[ix] {
                continue;
            }
            let h = raw_h.max(0.0);
            if (self.heights[ix] - h).abs() > 0.05 {
                self.heights[ix] = h;
                let b = ix / HEIGHT_BLOCK_SIZE;
                first_dirty = Some(first_dirty.map_or(b, |f| f.min(b)));
                last_dirty = last_dirty.max(b);
            }
        }
        if let Some(first_b) = first_dirty {
            for b in first_b..=last_dirty.min(self.block_sums.len().saturating_sub(1)) {
                self.recompute_block(b);
            }
        }
    }

    /// 将指定条目重新标为未实测并回填新的估算高度，用于异步图片加载导致高度变更时重测。
    pub fn invalidate(&mut self, ix: usize, new_estimate: Option<f32>) {
        if ix >= self.heights.len() {
            return;
        }
        if self.measured[ix] {
            self.measured[ix] = false;
            self.unmeasured_count += 1;
        }
        if let Some(est) = new_estimate {
            let h = est.max(0.0);
            if (self.heights[ix] - h).abs() > 0.05 {
                self.heights[ix] = h;
                self.recompute_block(ix / HEIGHT_BLOCK_SIZE);
            }
        }
    }

    /// 局部替换 `[old_range]` 为新估算序列，保留未触及前缀与后缀的实测缓存。
    pub fn splice(&mut self, old_range: Range<usize>, mut new_estimates: Vec<f32>) {
        for h in &mut new_estimates {
            *h = h.max(0.0);
        }
        let start = old_range.start.min(self.heights.len());
        let end = old_range.end.clamp(start, self.heights.len());
        let removed_count = end - start;
        let removed_unmeasured = self.measured[start..end].iter().filter(|&&m| !m).count();
        let added_count = new_estimates.len();
        self.unmeasured_count = self.unmeasured_count - removed_unmeasured + added_count;
        self.heights.splice(start..end, new_estimates);
        self.measured
            .splice(start..end, std::iter::repeat_n(false, added_count));
        self.next_probe_cursor = self.next_probe_cursor.min(self.heights.len());
        if removed_count == added_count {
            let first_b = start / HEIGHT_BLOCK_SIZE;
            let last_b = (start + added_count.saturating_sub(1)) / HEIGHT_BLOCK_SIZE;
            for b in first_b..=last_b.min(self.block_sums.len().saturating_sub(1)) {
                self.recompute_block(b);
            }
        } else {
            self.rebuild_blocks_from(start / HEIGHT_BLOCK_SIZE);
        }
    }

    /// 优先从当前视口中心附近挑选待测条目；当 `full_scan` 为真时顺序补全其余全篇条目。
    pub fn next_unmeasured_batch_with_scope(
        &mut self,
        center: usize,
        max_count: usize,
        full_scan: bool,
    ) -> Vec<usize> {
        let len = self.heights.len();
        if self.unmeasured_count == 0 || len == 0 || max_count == 0 {
            return Vec::new();
        }
        let target = max_count.min(self.unmeasured_count);
        let mut batch = Vec::with_capacity(target);
        let center = center.min(len - 1);
        let radius = 48usize;
        for d in 0..=radius {
            if batch.len() >= target {
                break;
            }
            if let Some(ix) = center.checked_add(d).filter(|&ix| ix < len)
                && !self.measured[ix]
            {
                batch.push(ix);
            }
            if batch.len() >= target {
                break;
            }
            if d > 0
                && let Some(ix) = center.checked_sub(d)
                && !self.measured[ix]
            {
                batch.push(ix);
            }
        }
        if full_scan && batch.len() < target {
            let win_lo = center.saturating_sub(radius);
            let win_hi = (center + radius).min(len - 1);
            let start = self.next_probe_cursor % len;
            for step in 0..len {
                if batch.len() >= target {
                    break;
                }
                let ix = (start + step) % len;
                if !(win_lo..=win_hi).contains(&ix) && !self.measured[ix] {
                    batch.push(ix);
                    self.next_probe_cursor = (ix + 1) % len;
                }
            }
        }
        batch
    }

    pub fn has_unmeasured_near(&self, center: usize, radius: usize) -> bool {
        let len = self.heights.len();
        if self.unmeasured_count == 0 || len == 0 {
            return false;
        }
        let center = center.min(len - 1);
        let lo = center.saturating_sub(radius);
        let hi = (center + radius).min(len - 1);
        self.measured[lo..=hi].iter().any(|&m| !m)
    }
}

/// 将像素坐标二分映射为 `ListOffset`。
pub(super) fn list_offset_for_y(offsets: &[f32], y: f32) -> ListOffset {
    if offsets.len() <= 1 {
        return top_aligned(0);
    }
    let count = offsets.len() - 1;
    let total = offsets[count];
    let clamped = y.clamp(0.0, total);
    let pos = offsets.partition_point(|&top| top <= clamped);
    let item_ix = pos.saturating_sub(1).min(count - 1);
    let offset_in_item = (clamped - offsets[item_ix]).max(0.0);
    ListOffset {
        item_ix,
        offset_in_item: px(offset_in_item),
    }
}

pub(super) struct Composition {
    pub original: Range<usize>,
    pub view: Document,
    pub rows: Rows,
    pub block_tree: BlockTree,
    pub marked: Range<usize>,
    pub selection: Selection,
    pub syntax: Option<Markdown>,
}

#[derive(Default)]
pub(super) enum TextDrag {
    #[default]
    Idle,
    Pressed(Point<Pixels>),
    Selecting,
}

impl TextDrag {
    pub fn should_extend(&mut self, position: Point<Pixels>) -> bool {
        match self {
            Self::Idle => false,
            Self::Pressed(origin) if (position - *origin).magnitude() <= 2. => false,
            Self::Pressed(_) | Self::Selecting => {
                *self = Self::Selecting;
                true
            }
        }
    }
}

pub(super) fn emoji_click_selection(range: &Range<usize>) -> Selection {
    Selection::caret(range.start + 1)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShapeKey {
    pub generation: u64,
    pub parsed_revision: u64,
    pub parsed_generation: u64,
    pub width: u32,
    pub text_scale_bits: u32,
    pub end: usize,
    pub row_hash: u64,
    pub source: bool,
    pub in_code: bool,
    pub segmented: bool,
    pub composing: bool,
    pub dark: bool,
}

pub(crate) struct ShapeEntry {
    pub key: ShapeKey,
    pub layout: RowLayout,
    pub projection: super::projection::Projection,
    pub bg_spans: Vec<(Range<usize>, Hsla)>,
}

pub(super) const MAX_HIGHLIGHT_CACHE: usize = 64;
pub(super) const MAX_SHAPES_CACHE: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct HighlightCacheKey {
    pub content_hash: u64,
    pub content_len: usize,
    pub fenced: bool,
    pub language: Option<String>,
}

pub(super) struct CachedHighlight {
    pub last_use: u64,
    pub lines: Rc<Vec<Vec<HighlightToken>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ToolbarCacheKey {
    pub doc_revision: u64,
    pub parsed_revision: u64,
    pub generation: u64,
    pub selection: Selection,
    pub source: bool,
    pub readonly: bool,
    pub table_selected_start: Option<usize>,
    pub line_wise_copy_cut: bool,
    pub composing: bool,
}

/// 源码卡片行信息的语言标签：围栏代码块可编辑，mermaid / 公式只读。
pub(super) enum SourceLabel {
    Editable {
        language: Option<String>,
        info_span: Range<usize>,
    },
    ReadOnly(&'static str),
}

/// 源码卡片语法高亮来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum SourceCardHighlight {
    CodeBlock(usize),
    HtmlBlock(usize),
    Plain,
}

/// 统一源码卡片容器的块级描述（覆盖普通代码块、超长分片 CodeChunk、Mermaid/公式/HTML 展开源码卡）。
pub(super) struct SourceCardSpec {
    pub block_start: usize,
    pub chunk_key: usize,
    pub first_body_line: usize,
    pub last_body_line: usize,
    pub block_first_body_line: usize,
    pub total_lines: usize,
    pub empty_placeholder: bool,
    pub show_top: bool,
    pub show_bottom: bool,
    pub fenced: bool,
    pub label: Option<SourceLabel>,
    pub copy_range: Range<usize>,
    pub show_line_numbers: bool,
    pub wrap_lines: bool,
    pub highlight: SourceCardHighlight,
}

/// 源码卡片内部单行渲染的轻量上下文（仅承载行级数据，不绘制卡片外壳）。
#[derive(Clone, Copy)]
pub(super) struct CodeLineContext {
    pub line_number: Option<usize>,
    pub no_wrap: bool,
    pub empty_placeholder: bool,
    pub highlight: SourceCardHighlight,
}

/// 空行收拢/空段展开/输字向下截取时的轻量垂直间距过渡动画（160ms ease_out_quint，可随时打断）。
#[derive(Clone, Copy, Debug)]
pub(super) struct LayoutGapAnim {
    /// 动画所附着的目标行号（该行顶部段前距叠加从 `start_delta` 归零的插值偏移）。
    pub line: usize,
    /// 相对目标 `gap_before` 的起始附加像素（正值表示收拢，负值表示展开）。
    pub start_delta: f32,
    pub started: Instant,
    pub duration: Duration,
}

impl LayoutGapAnim {
    pub fn sample(&self, now: Instant) -> (f32, bool) {
        let total = self.duration.as_secs_f32();
        let progress = if total <= f32::EPSILON {
            1.0
        } else {
            (now.saturating_duration_since(self.started).as_secs_f32() / total).clamp(0.0, 1.0)
        };
        let eased = anim::ease_out(progress);
        let delta = self.start_delta * (1.0 - eased);
        if progress >= 1.0 || delta.abs() <= 0.15 {
            (0.0, false)
        } else {
            (delta, true)
        }
    }
}

/// 扁平提取块树叶子节点 `(first_line, kind, gap_before)`，用于计算空行收拢与段距展开的精确动画差值。
fn collect_leaf_gaps(nodes: &[TopBlock], out: &mut Vec<(usize, pumice_core::blocks::TopBlockKind, f32)>) {
    for n in nodes {
        if n.children.is_empty() {
            out.push((n.first_line, n.kind, n.gap_before));
        } else {
            collect_leaf_gaps(&n.children, out);
        }
    }
}

/// 对比编辑或光标离开前后的 `BlockTree`，在空行收拢/展开/输字截取时生成 160ms 可中断垂直过渡动画。
pub(super) fn detect_layout_gap_anim(
    old_items: &[TopBlock],
    new_items: &[TopBlock],
    anchor_line: usize,
    line_delta: isize,
    line_h: f32,
    prev_anim: Option<LayoutGapAnim>,
    now: Instant,
) -> Option<LayoutGapAnim> {
    use pumice_core::blocks::TopBlockKind as K;
    let mut old_leaves = Vec::new();
    let mut new_leaves = Vec::new();
    collect_leaf_gaps(old_items, &mut old_leaves);
    collect_leaf_gaps(new_items, &mut new_leaves);

    let target_ix = new_leaves
        .iter()
        .position(|&(fl, kind, _)| fl > anchor_line && kind != K::Empty)?;
    let (target_line, _, new_target_gap) = new_leaves[target_ix];
    let old_target_line = target_line.checked_add_signed(-line_delta)?;
    let old_ix = old_leaves
        .iter()
        .position(|&(fl, kind, _)| fl == old_target_line && kind != K::Empty)?;

    let anchor_still_present = new_leaves.iter().any(|&(fl, _, _)| fl == anchor_line);
    let min_empty_line = if anchor_still_present {
        anchor_line + 1
    } else {
        anchor_line
    };

    let sum_space = |leaves: &[(usize, K, f32)], ix: usize, min_line: usize| -> f32 {
        let mut space = leaves[ix].2;
        let mut i = ix;
        while i > 0 {
            i -= 1;
            let (fl, kind, gap) = leaves[i];
            if kind == K::Empty && fl >= min_line {
                space += gap + line_h;
            } else {
                break;
            }
        }
        space
    };

    let mut old_space = sum_space(&old_leaves, old_ix, min_empty_line);
    if let Some(prev) = prev_anim
        && prev.line == old_target_line
    {
        old_space += prev.sample(now).0;
    }
    let new_space = sum_space(&new_leaves, target_ix, min_empty_line);
    let raw_delta = old_space - new_space;
    if raw_delta.abs() < 1.0 {
        return None;
    }
    // 展开方向钳制在 `-new_target_gap` 以内，保证首帧即刻从 0px 起步无死区。
    let start_delta = raw_delta.clamp(-new_target_gap, line_h * 2.5);
    if start_delta.abs() < 1.0 {
        return None;
    }
    Some(LayoutGapAnim {
        line: target_line,
        start_delta,
        started: now,
        duration: anim::HOVER,
    })
}

#[derive(Clone, Debug)]
pub(super) struct ScrollAnim {
    pub start_y: f32,
    pub target_y: f32,
    pub target_item: Option<usize>,
    pub target_bias_y: f32,
    /// 可选精确居中目标字节偏移（用于查找跳转在目标行进入视口实测后无缝微调到精确垂直中心）。
    pub target_center_offset: Option<usize>,
    pub started: Instant,
    pub duration: Duration,
}

impl ScrollAnim {
    pub fn sample_to(&self, now: Instant, target_y: f32) -> (f32, bool) {
        let total = self.duration.as_secs_f32();
        let progress = if total <= f32::EPSILON {
            1.0
        } else {
            (now.saturating_duration_since(self.started).as_secs_f32() / total).clamp(0.0, 1.0)
        };
        let eased = anim::ease_out(progress);
        let y = anim::lerp(self.start_y, target_y, eased);
        (y, progress < 1.0)
    }
}

#[derive(Clone, Debug)]
pub(super) struct ScrollbarDrag {
    pub start_mouse_y: Pixels,
    pub start_scroll_y: f32,
    pub track_height: f32,
    pub thumb_height: f32,
    pub locked_max_scroll: f32,
    pub locked_offsets: Vec<f32>,
    pub current_scroll_y: f32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ViewportAnchor {
    pub top_offset: usize,
    pub screen_dy: Option<f32>,
    pub fallback_scroll: ListOffset,
}

/// 窗口缩放稳定后的离屏高度表增量重建状态（按 2.5ms 帧预算分片推进，彻底告别 $O(N)$ 主线程阻塞）。
#[derive(Clone, Copy, Debug)]
pub(super) struct HeightRecomputeState {
    pub width: f32,
    pub next_ix: usize,
    pub generation: u64,
    pub revision: u64,
    pub source: bool,
    pub text_scale_bits: u32,
    pub zoom_bits: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollbarMetrics {
    pub track_height: f32,
    pub thumb_height: f32,
    pub thumb_top: f32,
    pub max_scroll: f32,
    pub scroll_y: f32,
}

/// 根据视口高度、最大可滚动距离、当前滚动位置与轨道高度计算滚动条滑块几何参数。
pub(super) fn compute_scrollbar_metrics(
    viewport_h: f32,
    max_scroll: f32,
    scroll_y: f32,
    track_h: f32,
) -> Option<ScrollbarMetrics> {
    if !viewport_h.is_finite()
        || !max_scroll.is_finite()
        || !track_h.is_finite()
        || viewport_h <= 1.0
        || max_scroll <= 1.0
        || track_h <= 1.0
    {
        return None;
    }
    let total_h = viewport_h + max_scroll;
    let thumb_height = ((viewport_h / total_h) * track_h).clamp(SCROLLBAR_MIN_THUMB.min(track_h), track_h);
    let scroll_y = scroll_y.clamp(0.0, max_scroll);
    let travel = (track_h - thumb_height).max(0.0);
    let thumb_top = if max_scroll > 0.0 {
        (scroll_y / max_scroll) * travel
    } else {
        0.0
    };
    Some(ScrollbarMetrics {
        track_height: track_h,
        thumb_height,
        thumb_top,
        max_scroll,
        scroll_y,
    })
}

/// 比较编辑前后的顶层块列表，返回可增量 `splice` 的旧区间与新条目数。
pub(super) fn diff_block_splice(
    old: &[TopBlock],
    new: &[TopBlock],
    edit_range: &Range<usize>,
    inserted_len: usize,
) -> (Range<usize>, usize) {
    let common_cap = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < common_cap {
        let a = &old[prefix];
        let b = &new[prefix];
        if a.range.end >= edit_range.start
            || a.range != b.range
            || a.kind != b.kind
            || (a.gap_before - b.gap_before).abs() >= 0.01
        {
            break;
        }
        prefix += 1;
    }
    let delta = inserted_len as isize - edit_range.len() as isize;
    let remain = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0;
    while suffix < remain {
        let a = &old[old.len() - 1 - suffix];
        let b = &new[new.len() - 1 - suffix];
        if a.range.start <= edit_range.end
            || a.range.start.checked_add_signed(delta) != Some(b.range.start)
            || a.range.end.checked_add_signed(delta) != Some(b.range.end)
            || a.kind != b.kind
            || (a.gap_before - b.gap_before).abs() >= 0.01
        {
            break;
        }
        suffix += 1;
    }
    let old_end = old.len() - suffix;
    let new_count = new.len() - prefix - suffix;
    (prefix..old_end, new_count)
}

pub struct EditorState {
    pub doc: Document,
    pub selection: Selection,
    pub source: bool,
    pub focus: FocusHandle,
    pub list: ListState,
    pub rows: Rows,
    pub block_tree: BlockTree,
    pub parsed: Markdown,
    pub open_details: BTreeSet<usize>,
    pub outline: Vec<OutlineEntry>,
    pub stats: DocStats,
    pub hits: Vec<Range<usize>>,
    pub hit: Option<usize>,
    pub parsed_revision: u64,
    pub parsed_generation: u64,
    pub(super) block_tree_generation: u64,
    pub(super) block_tree_revision: u64,
    pub(super) block_tree_parsed_revision: u64,
    pub generation: u64,
    pub parsing: bool,
    pub queued: Option<Task<()>>,
    pub(super) parse_cancel: Arc<AtomicBool>,
    pub(super) composition: Option<Composition>,
    pub(super) layouts: Rc<RefCell<BTreeMap<usize, Geometry>>>,
    pub(super) highlights: RefCell<HashMap<HighlightCacheKey, CachedHighlight>>,
    pub(super) highlight_clock: Cell<u64>,
    pub(super) toolbar_cache: RefCell<Option<(ToolbarCacheKey, super::toolbar::EditorToolbarSnapshot)>>,
    pub(super) shapes: RefCell<BTreeMap<usize, Rc<ShapeEntry>>>,
    pub(super) picture_wraps: RefCell<BTreeMap<usize, CachedPictureWrap>>,
    pub(super) active_picture_wraps: RefCell<BTreeMap<usize, CachedPictureWrap>>,
    pub expanded_inline: Option<Range<usize>>,
    pub(super) reveal_freeze: Option<super::reveal::RevealSnapshot>,
    pub preferred_x: Cell<Option<Pixels>>,
    pub(super) text_drag: TextDrag,
    pub caret_on: bool,
    pub task_toggle_seq: u64,
    pub task_anim: Option<(usize, bool, u64)>,
    pub(super) caret_reveal: Option<CaretReveal>,
    /// `Shift+Enter` 软换行后光标停留的临时空续行号（尚未输入首字符前保持可见且零段距）。
    pub(super) soft_break_line: Option<usize>,
    /// 空行收拢/段距展开/输字向下截取的轻量垂直过渡动画。
    pub(super) layout_gap_anim: Option<LayoutGapAnim>,
    pub(super) scroll_anim: Option<ScrollAnim>,
    pub(super) wheel_scroll: SmoothScroller,
    pub(super) last_scroll_probe: Option<(ListOffset, f32)>,
    pub(super) last_manual_scroll_at: Option<Instant>,
    pub(super) native_scroll_lock_until: Option<Instant>,
    pub(super) scrollbar_hovered: bool,
    pub(super) scrollbar_drag: Option<ScrollbarDrag>,
    pub(super) scrollbar_hold_until: Option<Instant>,
    pub(super) scrollbar_opacity: Tween,
    pub(super) scrollbar_fade_task: Option<Task<()>>,
    pub(super) scrollbar_track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) heights: HeightTable,
    pub(super) measured_width_bits: Option<u32>,
    pub(super) measured_dark: Option<bool>,
    pub(super) measured_source: Option<bool>,
    pub(super) measured_text_scale_bits: Option<u32>,
    pub(super) measured_zoom_bits: Option<u32>,
    pub(super) pending_anchor: Option<ViewportAnchor>,
    pub(super) resize_settle_until: Option<Instant>,
    pub(super) resize_settle_task: Option<Task<()>>,
    pub(super) resize_anchor: Option<ViewportAnchor>,
    pub(super) height_recompute: Option<HeightRecomputeState>,
}

impl EditorState {
    pub fn new(cx: &mut Context<super::EditorView>) -> Self {
        let doc = Document::new("");
        let initial_rev = doc.revision();
        let parsed = Markdown::default();
        // 新建标签页不经过 `load_document`，必须预先构建空文档的 `Empty` 块，
        // 否则实时模式下 `tree().items.get(0)` 为空，点击后也无法绘制光标。
        let block_tree = BlockTree::build("", &parsed);
        let list = Self::build_list(block_tree.items.len(), cx);
        Self {
            doc,
            selection: Selection::default(),
            source: false,
            focus: cx.focus_handle(),
            list,
            rows: Rows::default(),
            block_tree,
            parsed,
            open_details: Default::default(),
            outline: Vec::new(),
            stats: DocStats::default(),
            hits: Vec::new(),
            hit: None,
            parsed_revision: 0,
            parsed_generation: 0,
            block_tree_generation: 0,
            block_tree_revision: initial_rev,
            block_tree_parsed_revision: 0,
            generation: 0,
            parsing: false,
            queued: None,
            parse_cancel: Arc::new(AtomicBool::new(false)),
            composition: None,
            layouts: Rc::default(),
            highlights: RefCell::default(),
            highlight_clock: Cell::new(0),
            toolbar_cache: RefCell::default(),
            shapes: RefCell::default(),
            picture_wraps: RefCell::default(),
            active_picture_wraps: RefCell::default(),
            expanded_inline: None,
            reveal_freeze: None,
            preferred_x: Cell::new(None),
            text_drag: TextDrag::Idle,
            caret_on: true,
            task_toggle_seq: 0,
            task_anim: None,
            caret_reveal: None,
            soft_break_line: None,
            layout_gap_anim: None,
            scroll_anim: None,
            wheel_scroll: SmoothScroller::default(),
            last_scroll_probe: None,
            last_manual_scroll_at: None,
            native_scroll_lock_until: None,
            scrollbar_hovered: false,
            scrollbar_drag: None,
            scrollbar_hold_until: None,
            scrollbar_opacity: Tween::settled(0.0, anim::SCROLLBAR_OUT),
            scrollbar_fade_task: None,
            scrollbar_track_bounds: Rc::new(Cell::new(None)),
            heights: HeightTable::default(),
            measured_width_bits: None,
            measured_dark: None,
            measured_source: None,
            measured_text_scale_bits: None,
            measured_zoom_bits: None,
            pending_anchor: None,
            resize_settle_until: None,
            resize_settle_task: None,
            resize_anchor: None,
            height_recompute: None,
        }
    }

    /// 清理进行中的窗口缩放防抖与分片高度重建状态。
    pub(super) fn clear_resize_state(&mut self) {
        self.resize_settle_until = None;
        self.resize_settle_task = None;
        self.resize_anchor = None;
        self.height_recompute = None;
    }

    pub(super) fn mark_block_tree_synced(&mut self) {
        self.block_tree_generation = self.generation;
        self.block_tree_revision = self.doc.revision();
        self.block_tree_parsed_revision = self.parsed_revision;
    }

    pub(super) fn block_tree_synced(&self) -> bool {
        self.block_tree_generation == self.generation
            && self.block_tree_revision == self.doc.revision()
            && self.block_tree_parsed_revision == self.parsed_revision
    }

    /// 判断文档是否超出全量 Markdown 解析预算，需保持轻量纯文本增量模式以避免卡顿与高内存占用。
    pub(super) fn is_large_plain_mode(&self) -> bool {
        self.doc.len() > FULL_PARSE_MAX_BYTES || self.doc.line_count() > FULL_PARSE_MAX_LINES
    }

    pub(super) fn is_tier1_full_measure(&self) -> bool {
        self.list_len() <= MEASURE_ALL_MAX_ITEMS && self.doc.len() <= MEASURE_ALL_MAX_BYTES
    }

    pub(super) fn build_list(count: usize, cx: &mut Context<super::EditorView>) -> ListState {
        Self::build_list_mode(count, false, cx)
    }

    pub(super) fn build_list_mode(
        count: usize,
        _full_measure: bool,
        cx: &mut Context<super::EditorView>,
    ) -> ListState {
        // 严禁启用 GPUI `ListState::measure_all()`：它在窗口缩放/最大化/还原时会同步 layout+shape 全部项导致主线程冻结；
        // 离屏测高统一交由 4ms 帧预算后台测量与增量 `HeightTable` 承担。
        let list = ListState::new(count, ListAlignment::Top, px(360.));
        let weak = cx.weak_entity();
        list.set_scroll_handler(move |_, _, cx| {
            let _ = weak.update(cx, |ed, cx| {
                ed.on_list_scrolled(cx);
            });
        });
        list
    }

    pub(super) fn cancel_scroll_animations(&mut self) {
        self.scroll_anim = None;
        self.wheel_scroll.cancel();
        self.last_scroll_probe = None;
    }

    pub(super) fn note_manual_scroll(&mut self, now: Instant) {
        self.last_manual_scroll_at = Some(now);
    }

    pub(super) fn is_manual_scrolling(&self, now: Instant) -> bool {
        self.scrollbar_drag.is_some()
            || self.wheel_scroll.is_active()
            || self
                .last_manual_scroll_at
                .is_some_and(|at| now.saturating_duration_since(at) < MANUAL_SCROLL_GUARD)
    }

    pub(super) fn is_native_scroll_locked(&self, now: Instant) -> bool {
        self.native_scroll_lock_until
            .is_some_and(|until| now < until)
    }

    pub(super) fn lock_native_scroll(&mut self, now: Instant) {
        self.native_scroll_lock_until = Some(now + NATIVE_SCROLL_LOCK);
    }

    pub(super) fn estimated_total_height(&self) -> f32 {
        self.heights.total_height()
    }

    pub(super) fn estimated_max_scroll(&self, viewport_h: f32) -> f32 {
        if self.list_len() == 0 || viewport_h <= 1.0 {
            return 0.0;
        }
        let est_max = (self.estimated_total_height() - viewport_h).max(0.0);
        let measured_max = f32::from(self.list.max_offset_for_scrollbar().height).max(0.0);
        if est_max > 1.0 {
            est_max.max(measured_max)
        } else {
            measured_max
        }
    }

    pub(super) fn estimated_scroll_y(&self) -> f32 {
        self.heights.scroll_y_for(self.list.logical_scroll_top())
    }

    pub(super) fn estimated_item_top(&self, item: usize) -> Option<f32> {
        self.heights.item_top(item)
    }

    pub(super) fn list_offset_for_estimated_y(&self, y: f32) -> ListOffset {
        self.heights.list_offset_for_y(y)
    }

    pub(super) fn clamped_top_scroll_offset(
        &self,
        target_item: usize,
        viewport_h: f32,
    ) -> ListOffset {
        let max_scroll = self.estimated_max_scroll(viewport_h);
        clamped_top_scroll_offset(&self.heights, target_item, viewport_h, max_scroll)
    }

    pub fn top_offset(&self) -> usize {
        let scroll = self.list.logical_scroll_top();
        let row = scroll.item_ix;
        if let Some(bounds) = self.list.bounds_for_item(row) {
            let top = bounds.top() + scroll.offset_in_item;
            // 折叠态块级图片不再注册 0 高度文本 Geometry，直接以项外框高度作为锚点防跳过到下一块。
            if !self.source
                && let Some(node) = self.tree().items.get(row)
                && node.kind == pumice_core::TopBlockKind::ImageBlock
                && bounds.bottom() > top
            {
                return node.range.start;
            }
            if let Some(g) = self
                .layouts
                .borrow()
                .values()
                .find(|g| g.bounds.bottom() > top && g.bounds.top() >= bounds.top())
            {
                return g.byte_at(point(g.bounds.left(), top.max(g.bounds.top())));
            }
        }
        if self.source {
            self.rows
                .range(
                    &self.doc,
                    row.min(self.rows.count(&self.doc).saturating_sub(1)),
                )
                .1
                .start
        } else {
            self.tree().items.get(row).map_or(0, |n| n.range.start)
        }
    }

    pub fn current_hit(&self) -> Option<Range<usize>> {
        self.hit.and_then(|index| self.hits.get(index).cloned())
    }

    pub fn current_hit_overlaps(&self, range: &Range<usize>) -> bool {
        hit_overlaps(
            self.hit.and_then(|index| self.hits.get(index)),
            range,
        )
    }

    pub fn load(
        &mut self,
        text: &str,
        recovered: bool,
        caret: usize,
        options: MarkdownOptions,
        metrics: &pumice_core::blocks::BlockMetrics,
    ) {
        self.expanded_inline = None;
        self.reveal_freeze = None;
        self.soft_break_line = None;
        self.layout_gap_anim = None;
        self.text_drag = TextDrag::Idle;
        self.open_details.clear();
        self.doc = Document::new(text);
        if recovered {
            self.doc.mark_recovered();
        }
        let mut caret = caret.min(text.len());
        while !text.is_char_boundary(caret) {
            caret -= 1;
        }
        self.selection = Selection::caret(caret);
        self.generation += 1;
        let cut = if text.len() <= SYNC_PARSE_LIMIT {
            self.parsed = Markdown::parse_with(text, options);
            self.parsed_generation = self.generation;
            self.parsed_revision = self.doc.revision();
            text.len()
        } else {
            let cut = prefix_boundary(text, SYNC_PARSE_LIMIT);
            if cut > 0 {
                self.parsed = Markdown::parse_with(&text[..cut], options);
                self.parsed_generation = self.generation;
            } else {
                self.parsed = Markdown::default();
                self.parsed_generation = u64::MAX;
            }
            self.parsed_revision = u64::MAX;
            cut
        };
        self.parse_cancel.store(true, Ordering::Relaxed);
        self.parse_cancel = Arc::new(AtomicBool::new(false));
        self.highlights.borrow_mut().clear();
        self.toolbar_cache.borrow_mut().take();
        self.shapes.borrow_mut().clear();
        self.outline.clear();
        self.hits.clear();
        self.hit = None;
        self.stats = if self.parsed_revision == self.doc.revision() {
            count_doc_stats_from_markdown(text, &self.parsed)
        } else {
            DocStats {
                words: 0,
                chars: pumice_core::count_markdown_chars(text),
            }
        };
        self.composition = None;
        self.task_anim = None;
        self.caret_reveal = None;
        self.cancel_scroll_animations();
        self.last_manual_scroll_at = None;
        self.native_scroll_lock_until = None;
        self.scrollbar_drag = None;
        self.clear_resize_state();
        self.rows = Rows::new(&self.doc);
        self.block_tree = if text.len() <= FAST_OPEN_BYTES && self.doc.line_count() <= FAST_OPEN_LINES
        {
            BlockTree::build_with_open_details(text, &self.parsed, metrics, &self.open_details)
        } else {
            let prefix = (self.parsed_generation == self.generation).then_some((&self.parsed, cut));
            BlockTree::build_fast_plain(text, prefix, metrics, &self.open_details)
        };
        self.mark_block_tree_synced();
        self.reset_items();
        self.reveal(caret);
    }

    /// 直接移交后台线程预构建完成的文档模型，主线程零解析、零建树、零统计。
    pub fn load_prebuilt(&mut self, prebuilt: PrebuiltDocument, caret: usize) {
        self.expanded_inline = None;
        self.reveal_freeze = None;
        self.soft_break_line = None;
        self.layout_gap_anim = None;
        self.text_drag = TextDrag::Idle;
        self.open_details.clear();
        self.doc = prebuilt.doc;
        let caret = self.doc.floor_boundary(caret.min(self.doc.len()));
        self.selection = Selection::caret(caret);
        self.generation += 1;
        self.parsed = prebuilt.parsed;
        self.parsed_generation = if prebuilt.has_prefix_parse {
            self.generation
        } else {
            u64::MAX
        };
        self.parsed_revision = if prebuilt.parsed_complete {
            self.doc.revision()
        } else {
            u64::MAX
        };
        self.parsing = false;
        self.queued = None;
        self.parse_cancel.store(true, Ordering::Relaxed);
        self.parse_cancel = Arc::new(AtomicBool::new(false));
        self.highlights.borrow_mut().clear();
        self.toolbar_cache.borrow_mut().take();
        self.shapes.borrow_mut().clear();
        self.outline = prebuilt.outline;
        self.hits.clear();
        self.hit = None;
        self.stats = prebuilt.stats;
        self.composition = None;
        self.task_anim = None;
        self.caret_reveal = None;
        self.cancel_scroll_animations();
        self.last_manual_scroll_at = None;
        self.native_scroll_lock_until = None;
        self.scrollbar_drag = None;
        self.clear_resize_state();
        self.rows = prebuilt.rows;
        self.block_tree = prebuilt.block_tree;
        self.heights = prebuilt.heights;
        self.mark_block_tree_synced();
    }

    pub fn clear_shape_cache(&self) {
        self.shapes.borrow_mut().clear();
        self.picture_wraps.borrow_mut().clear();
        self.active_picture_wraps.borrow_mut().clear();
    }

    /// 仅失效 `from_offset` 及之后的排版缓存，保留编辑点上方未受影响行的 `ShapedLine`。
    pub fn invalidate_shapes_from(&self, from_offset: usize) {
        let mut shapes = self.shapes.borrow_mut();
        if from_offset == 0 {
            shapes.clear();
        } else {
            let _ = shapes.split_off(&from_offset);
        }
    }

    fn hash_doc_range(doc: &Document, range: Range<usize>) -> u64 {
        let mut hasher = DefaultHasher::new();
        let start = range.start.min(doc.len());
        let end = range.end.min(doc.len()).max(start);
        for chunk in doc.rope().byte_slice(start..end).chunks() {
            chunk.hash(&mut hasher);
        }
        hasher.finish()
    }

    fn insert_highlight_lru(&self, key: HighlightCacheKey, lines: Rc<Vec<Vec<HighlightToken>>>) {
        let mut cache = self.highlights.borrow_mut();
        let tick = self.highlight_clock.get().wrapping_add(1);
        self.highlight_clock.set(tick);
        if cache.len() >= MAX_HIGHLIGHT_CACHE
            && !cache.contains_key(&key)
            && let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest_key);
        }
        cache.insert(key, CachedHighlight { last_use: tick, lines });
    }

    /// 缓存 HTML 展开源码块的词法高亮结果，根除逐行重复调用 `highlight_block` 的 $O(L^2)$ 退化。
    pub fn html_highlight(&self, range: Range<usize>) -> Rc<Vec<Vec<HighlightToken>>> {
        let (doc, _) = self.view();
        let start = range.start.min(doc.len());
        let end = range.end.min(doc.len()).max(start);
        let key = HighlightCacheKey {
            content_hash: Self::hash_doc_range(doc, start..end),
            content_len: end - start,
            fenced: false,
            language: Some("html".to_owned()),
        };
        if let Some(entry) = self.highlights.borrow_mut().get_mut(&key) {
            let tick = self.highlight_clock.get().wrapping_add(1);
            self.highlight_clock.set(tick);
            entry.last_use = tick;
            return entry.lines.clone();
        }
        let content = doc.slice(start..end);
        let lines = Rc::new(highlight_block(Some("html"), &content));
        self.insert_highlight_lru(key, lines.clone());
        lines
    }

    /// 判断指定 `<details>` 块起点是否被用户切换（与 HTML `open` 属性异或得当前展开态）。
    pub fn is_details_toggled(&self, block_start: usize) -> bool {
        self.open_details.contains(&block_start)
    }

    pub fn code_highlight(&self, block: &CodeBlock) -> Rc<Vec<Vec<HighlightToken>>> {
        let highlight_content = |content: &str| -> Vec<Vec<HighlightToken>> {
            if !block.fenced || !content.trim_start().starts_with('>') {
                return highlight_block(block.language.as_deref(), content);
            }
            // 嵌套在引用块内的围栏代码块：先剥离行首引用标记与前导空白再做语法高亮，最后把字节区间平移回原始行。
            let mut stripped = String::with_capacity(content.len());
            let mut shifts = Vec::new();
            for raw_line in content.split_inclusive('\n') {
                let mut pos = 0usize;
                let bytes = raw_line.as_bytes();
                let mut saw_quote = false;
                while pos < bytes.len() {
                    let ws = bytes[pos..].iter().take_while(|&&b| b == b' ').count();
                    if ws <= 3 && bytes.get(pos + ws) == Some(&b'>') {
                        saw_quote = true;
                        pos += ws + 1;
                        if matches!(bytes.get(pos), Some(b' ' | b'\t')) {
                            pos += 1;
                        }
                        continue;
                    }
                    if saw_quote {
                        pos += ws;
                    }
                    break;
                }
                shifts.push(pos);
                stripped.push_str(&raw_line[pos..]);
            }
            let mut lines = highlight_block(block.language.as_deref(), &stripped);
            for (tokens, &shift) in lines.iter_mut().zip(&shifts) {
                if shift > 0 {
                    for token in tokens {
                        token.range.start += shift;
                        token.range.end += shift;
                    }
                }
            }
            lines
        };
        let (doc, _) = self.view();
        let start = block.content.start.min(doc.len());
        let end = block.content.end.min(doc.len()).max(start);
        let key = HighlightCacheKey {
            content_hash: Self::hash_doc_range(doc, start..end),
            content_len: end - start,
            fenced: block.fenced,
            language: block.language.clone(),
        };
        if let Some(entry) = self.highlights.borrow_mut().get_mut(&key) {
            let tick = self.highlight_clock.get().wrapping_add(1);
            self.highlight_clock.set(tick);
            entry.last_use = tick;
            return entry.lines.clone();
        }
        let content = doc.slice(start..end);
        let lines = Rc::new(highlight_content(&content));
        self.insert_highlight_lru(key, lines.clone());
        lines
    }

    pub fn analysis(&self) -> Option<&Markdown> {
        (self.parsed_generation == self.generation).then_some(&self.parsed)
    }

    /// 仅返回覆盖当前文档全文的语法结果，排除增量解析中的旧版本和大文档的前缀解析。
    pub fn complete_analysis(&self) -> Option<&Markdown> {
        if self.parsed_revision != self.doc.revision() || self.is_large_plain_mode() {
            return None;
        }
        self.analysis()
    }

    pub fn mode(&self) -> RenderMode {
        if self.source {
            RenderMode::Source
        } else {
            RenderMode::Live
        }
    }

    pub fn view_syntax(&self) -> Option<&Markdown> {
        match self.composition.as_ref() {
            Some(ime) => ime.syntax.as_ref().or_else(|| self.analysis()),
            None => self.analysis(),
        }
    }

    pub fn view(&self) -> (&Document, Selection) {
        self.composition
            .as_ref()
            .map_or((&self.doc, self.selection), |ime| (&ime.view, ime.selection))
    }

    pub fn view_rows(&self) -> &Rows {
        self.composition
            .as_ref()
            .map_or(&self.rows, |ime| &ime.rows)
    }

    pub fn tree(&self) -> &BlockTree {
        self.composition
            .as_ref()
            .map_or(&self.block_tree, |ime| &ime.block_tree)
    }

    pub fn item_at(&self, offset: usize) -> usize {
        if self.source {
            self.view_rows().row(self.view().0, offset)
        } else {
            self.tree().item_for_offset(offset)
        }
    }

    /// 视觉行跨越源码分页时，滚动应揭示该视觉行的起始页。
    pub(super) fn item_for_caret(&self, offset: usize) -> usize {
        let owner = self
            .active_picture_wrap(offset)
            .and_then(|wrap| wrap.caret_row_start(offset));
        self.item_at(owner.unwrap_or(offset))
    }

    pub(super) fn active_picture_wrap(&self, offset: usize) -> Option<CachedPictureWrap> {
        if self.source || self.composition.is_some() {
            return None;
        }
        let line_start = self.doc.line_start(self.doc.line_at(offset));
        self.active_picture_wraps
            .borrow()
            .get(&line_start)
            .filter(|wrap| {
                wrap.key.generation == self.generation
                    && wrap.key.revision == self.doc.revision()
                    && wrap.key.parsed_revision == self.parsed_revision
                    && wrap.key.parsed_generation == self.parsed_generation
            })
            .cloned()
    }

    pub fn list_len(&self) -> usize {
        if self.source {
            self.view_rows().count(self.view().0)
        } else {
            self.tree().items.len()
        }
    }

    pub fn reset_items(&self) {
        self.list.reset(self.list_len());
    }

    pub(super) fn caret_reveal_for_current(&self) -> Option<CaretReveal> {
        self.caret_reveal.filter(|request| {
            let (doc, selection) = self.view();
            let composing = self.composition.is_some();
            let head_ok = if request.match_head {
                request.head == selection.head
            } else {
                request.head <= doc.len()
            };
            request.composing == composing
                && head_ok
                && request.generation == self.generation
                && request.revision == self.doc.revision()
                && request.source == self.source
        })
    }

    pub(super) fn request_caret_reveal(
        &mut self,
        cell: Option<(usize, crate::features::table::Cell)>,
    ) {
        let head = self.view().1.head;
        self.request_caret_reveal_inner(head, cell, true);
    }

    pub(super) fn request_caret_reveal_at(
        &mut self,
        offset: usize,
        cell: Option<(usize, crate::features::table::Cell)>,
    ) {
        let clamped = offset.min(self.view().0.len());
        let match_head = clamped == self.view().1.head;
        self.request_caret_reveal_inner(clamped, cell, match_head);
    }

    pub(super) fn request_keyboard_reveal(
        &mut self,
        cell: Option<(usize, crate::features::table::Cell)>,
    ) {
        self.request_caret_reveal(cell);
    }

    fn request_caret_reveal_inner(
        &mut self,
        head: usize,
        cell: Option<(usize, crate::features::table::Cell)>,
        match_head: bool,
    ) {
        let mut request = CaretReveal::new(self, head, cell, match_head);
        // 连续按键可能发生在一次临时定位之后，仍从定位前的视口计算最小滚动量。
        if let Some(previous) = self.caret_reveal
            && previous.generation == request.generation
            && previous.revision == request.revision
            && previous.source == request.source
            && previous.composing == request.composing
        {
            request.original_top = previous.original_top;
        }
        self.caret_reveal = Some(request);
    }

    pub fn reveal(&self, offset: usize) {
        let item = self.item_for_caret(offset);
        match reveal_scroll(&self.list, item) {
            Some(top) => self.list.scroll_to(top),
            None => self.list.scroll_to_reveal_item(item),
        }
    }

    pub fn move_to(&mut self, offset: usize, extend: bool) {
        self.place_caret(offset, extend);
        self.reveal(offset);
    }

    pub fn place_caret(&mut self, offset: usize, extend: bool) {
        self.expanded_inline = None;
        self.reveal_freeze = None;
        self.selection.head = offset;
        if !extend {
            self.selection.anchor = offset;
        }
        self.caret_on = true;
    }
}

pub(super) struct LiveSyncOutcome {
    pub parsed_updated: bool,
    pub tree_rebuilt: bool,
    pub needs_async_parse: bool,
}

/// 从源码模式切回实时模式前同步解析结果与块树，确保字节区间与行号匹配当前文档版本，
/// 彻底避免旧 `block_tree` 配合新文档导致全篇错位与 UTF-8 切片越界 panic。
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_block_tree_for_live_mode(
    doc: &Document,
    generation: u64,
    options: MarkdownOptions,
    metrics: &pumice_core::blocks::BlockMetrics,
    open_details: &BTreeSet<usize>,
    soft_break_line: Option<usize>,
    large_plain: bool,
    parsed: &mut Markdown,
    parsed_revision: &mut u64,
    parsed_generation: &mut u64,
    outline: &mut Vec<OutlineEntry>,
    stats: &mut DocStats,
    block_tree: &mut BlockTree,
    block_tree_generation: &mut u64,
    block_tree_revision: &mut u64,
    block_tree_parsed_revision: &mut u64,
) -> LiveSyncOutcome {
    let rev = doc.revision();
    let tree_rev_stale = *block_tree_generation != generation || *block_tree_revision != rev;
    let parsed_stale = *parsed_generation != generation || *parsed_revision != rev;

    if large_plain {
        let prefix_rebuilt = tree_rev_stale || *parsed_generation != generation;
        if prefix_rebuilt {
            let text = doc.snapshot().to_string();
            // 用当前文档重新解析有界前缀，让前缀内的编辑和后面的纯行部分都使用新偏移。
            let cut = prefix_boundary(&text, SYNC_PARSE_LIMIT);
            *parsed = Markdown::parse_with(&text[..cut], options);
            *parsed_generation = generation;
            *outline = parsed
                .headings
                .iter()
                .map(|heading| OutlineEntry {
                    level: heading.level,
                    title: heading.title.clone(),
                    start: heading.range.start,
                })
                .collect();
            let prefix = (cut > 0).then_some((&*parsed, cut));
            *block_tree = BlockTree::build_fast_plain(&text, prefix, metrics, open_details);
            *block_tree_generation = generation;
            *block_tree_revision = rev;
            *block_tree_parsed_revision = *parsed_revision;
        }
        return LiveSyncOutcome {
            parsed_updated: prefix_rebuilt,
            tree_rebuilt: prefix_rebuilt,
            needs_async_parse: *parsed_revision != rev,
        };
    }

    if doc.len() <= SYNC_PARSE_LIMIT {
        let mut parsed_updated = false;
        let mut text_opt = None;
        if parsed_stale {
            let text = doc.snapshot().to_string();
            let next_parsed = Markdown::parse_live(&text, options, None);
            *outline = next_parsed
                .headings
                .iter()
                .map(|heading| OutlineEntry {
                    level: heading.level,
                    title: heading.title.clone(),
                    start: heading.range.start,
                })
                .collect();
            *stats = count_doc_stats_from_markdown(&text, &next_parsed);
            *parsed = next_parsed;
            *parsed_generation = generation;
            *parsed_revision = rev;
            text_opt = Some(text);
            parsed_updated = true;
        }
        let tree_stale =
            parsed_updated || tree_rev_stale || *block_tree_parsed_revision != *parsed_revision;
        let mut tree_rebuilt = false;
        if tree_stale {
            let text = text_opt.unwrap_or_else(|| doc.snapshot().to_string());
            *block_tree = BlockTree::build_with_active_blank(
                &text,
                parsed,
                metrics,
                open_details,
                soft_break_line,
            );
            *block_tree_generation = generation;
            *block_tree_revision = rev;
            *block_tree_parsed_revision = *parsed_revision;
            tree_rebuilt = true;
        }
        return LiveSyncOutcome {
            parsed_updated,
            tree_rebuilt,
            needs_async_parse: false,
        };
    }

    // 超出同步解析预算（64 KiB..=4 MiB）：若后台全量解析未完成，先用纯行块树避免旧偏移错位/崩溃，
    // 再触发异步解析在完成后无感切回完整 Markdown 块树。
    if parsed_stale {
        let text = doc.snapshot().to_string();
        *block_tree = BlockTree::build_fast_plain(&text, None, metrics, open_details);
        *block_tree_generation = generation;
        *block_tree_revision = rev;
        *block_tree_parsed_revision = *parsed_revision;
        return LiveSyncOutcome {
            parsed_updated: false,
            tree_rebuilt: true,
            needs_async_parse: true,
        };
    }

    let mut tree_rebuilt = false;
    if tree_rev_stale || *block_tree_parsed_revision != *parsed_revision {
        let text = doc.snapshot().to_string();
        *block_tree = BlockTree::build_with_active_blank(
            &text,
            parsed,
            metrics,
            open_details,
            soft_break_line,
        );
        *block_tree_generation = generation;
        *block_tree_revision = rev;
        *block_tree_parsed_revision = *parsed_revision;
        tree_rebuilt = true;
    }
    LiveSyncOutcome {
        parsed_updated: false,
        tree_rebuilt,
        needs_async_parse: false,
    }
}

#[derive(Clone, Copy)]
pub(super) struct CaretReveal {
    pub head: usize,
    pub cell: Option<(usize, crate::features::table::Cell)>,
    pub original_top: ListOffset,
    pub attempts: u8,
    match_head: bool,
    composing: bool,
    generation: u64,
    revision: u64,
    source: bool,
}

impl CaretReveal {
    pub(super) fn new(
        editor: &EditorState,
        head: usize,
        cell: Option<(usize, crate::features::table::Cell)>,
        match_head: bool,
    ) -> Self {
        Self {
            head,
            cell,
            original_top: editor.list.logical_scroll_top(),
            attempts: 0,
            match_head,
            composing: editor.composition.is_some(),
            generation: editor.generation,
            revision: editor.doc.revision(),
            source: editor.source,
        }
    }
}

pub(super) fn top_aligned(item: usize) -> ListOffset {
    ListOffset {
        item_ix: item,
        offset_in_item: px(0.),
    }
}

/// 计算目标条目顶对齐后的钳制滚动位置：短文档归零，文末区域钳制到 `max_scroll`。
pub(super) fn clamped_top_scroll_offset(
    heights: &HeightTable,
    target_item: usize,
    viewport_h: f32,
    max_scroll: f32,
) -> ListOffset {
    if viewport_h <= 1.0 {
        return top_aligned(target_item);
    }
    if max_scroll <= 1.0 {
        return top_aligned(0);
    }
    match heights.item_top(target_item) {
        Some(target_y) if target_y >= max_scroll - 0.5 => heights.list_offset_for_y(max_scroll),
        _ => top_aligned(target_item),
    }
}

/// 计算 `ListState::splice` 后需要显式修正的视口顶部滚动偏移；仅在视口首行受影响时返回修正值。
/// 顶部行被删除/覆盖时回落到 `restored_top_item`，不强制把光标行顶到视口最上方。
pub(super) fn spliced_top_scroll(
    old_splice: &Range<usize>,
    prev_scroll: ListOffset,
    top_was_deleted: bool,
    restored_top_item: usize,
    _after_head_item: usize,
) -> Option<ListOffset> {
    if top_was_deleted {
        Some(top_aligned(restored_top_item))
    } else if old_splice.contains(&prev_scroll.item_ix) {
        Some(ListOffset {
            item_ix: restored_top_item,
            offset_in_item: prev_scroll.offset_in_item,
        })
    } else {
        None
    }
}

pub(super) fn reveal_scroll(list: &ListState, item: usize) -> Option<ListOffset> {
    list.bounds_for_item(item)
        .is_none()
        .then(|| top_aligned(item))
}

pub(super) fn code_block_body_lines(doc: &Document, block: &CodeBlock) -> (usize, usize) {
    if !block.fenced {
        return (
            doc.line_at(block.range.start),
            doc.line_at(block.range.end.saturating_sub(1).max(block.range.start)),
        );
    }
    if !block.content.is_empty() {
        let first = doc.line_at(block.content.start);
        let last = if let Some(close) = &block.close_line {
            doc.line_at(close.start).saturating_sub(1).max(first)
        } else {
            doc.line_at(block.content.end.saturating_sub(1).max(block.content.start))
        };
        return (first, last);
    }
    if let Some(close) = &block.close_line {
        let line = doc.line_at(close.start);
        return (line, line);
    }
    let line = doc.line_at(block.open_line.start);
    (line, line)
}

pub(super) fn code_block_copy_range(doc: &Document, block: &CodeBlock) -> Range<usize> {
    if !block.fenced {
        return block.range.clone();
    }
    if block.content.is_empty() {
        return block.content.clone();
    }
    let (_, last) = code_block_body_lines(doc, block);
    block.content.start..doc.line_end(last).max(block.content.start)
}

/// 返回代码块指定行前导受保护前缀（容器前缀 / 缩进代码 4 列语法缩进）的字节长度。
pub(super) fn code_line_protected_prefix_len(
    doc: &Document,
    syntax: &pumice_core::Markdown,
    block: &CodeBlock,
    line_idx: usize,
) -> usize {
    let ls = doc.line_start(line_idx);
    let le = doc.line_end(line_idx);
    if !block.fenced && ls < block.range.start && block.range.start <= le {
        return block.range.start - ls;
    }
    syntax
        .code_line_content_start(block, ls, le)
        .saturating_sub(ls)
}

pub(super) fn is_hidden_fence_line(doc: &Document, block: &CodeBlock, line: usize) -> bool {
    if !block.fenced {
        return false;
    }
    let open = doc.line_at(block.open_line.start);
    if !block.content.is_empty() {
        return line == open
            || block
                .close_line
                .as_ref()
                .is_some_and(|close| line == doc.line_at(close.start));
    }
    block.close_line.is_some() && line == open
}

/// 多行块级公式的 `$$` / `\[` / `\]` 定界行在源码面板中隐藏；独立单行 `\[ ... \]` 保留可见以便编辑。
pub(super) fn is_hidden_math_fence_line(doc: &Document, formula: &MathSpan, line: usize) -> bool {
    if formula.kind != MathKind::Display {
        return false;
    }
    let open_line = doc.line_at(formula.open.start);
    let close_line = doc.line_at(formula.close.start);
    if open_line == close_line {
        return false;
    }
    line == open_line || line == close_line
}

fn hit_overlaps(hit: Option<&Range<usize>>, range: &Range<usize>) -> bool {
    !range.is_empty() && hit.is_some_and(|hit| hit.start < range.end && range.start < hit.end)
}

#[cfg(test)]
mod tests {
    use gpui::{ListAlignment, ListState, point, px};
    use pumice_core::{Document, Markdown};

    use super::{TextDrag, emoji_click_selection, reveal_scroll, top_aligned};

    #[test]
    fn marker_reflow_does_not_start_a_text_drag() {
        let origin = point(px(20.), px(40.));
        let mut drag = TextDrag::Pressed(origin);
        assert!(!drag.should_extend(origin));
        assert!(!drag.should_extend(point(px(21.), px(41.))));
        assert!(drag.should_extend(point(px(24.), px(40.))));
        assert!(drag.should_extend(origin));
        assert!(!TextDrag::Idle.should_extend(origin));
    }

    #[test]
    fn top_aligned_scroll_reaches_unmeasured_blocks() {
        let list = ListState::new(8, ListAlignment::Top, px(160.));
        list.scroll_to(top_aligned(2));
        let scroll = list.logical_scroll_top();
        assert_eq!(scroll.item_ix, 2);
        assert_eq!(scroll.offset_in_item, px(0.));

        list.scroll_to_reveal_item(6);
        assert_eq!(list.logical_scroll_top().item_ix, 2);
        assert_eq!(reveal_scroll(&list, 6).map(|top| top.item_ix), Some(6));

        list.scroll_to(top_aligned(6));
        let scroll = list.logical_scroll_top();
        assert_eq!(scroll.item_ix, 6);
        assert_eq!(scroll.offset_in_item, px(0.));
    }

    #[test]
    fn emoji_click_selection_selects_nothing_and_expands() {
        let text = "前 :smile: 后";
        let md = Markdown::parse(text);
        assert_eq!(md.emojis.len(), 1);
        let smile = md.emojis[0].range.clone();

        let sel = emoji_click_selection(&smile);
        assert_eq!(sel.anchor, smile.start + 1);
        assert_eq!(sel.head, smile.start + 1);
        assert!(sel.range().is_empty());
        assert!(md.emoji_at(sel.head).is_some());
    }

    #[test]
    fn scrollbar_metrics_handles_fit_clamp_and_min_thumb() {
        assert_eq!(super::compute_scrollbar_metrics(600., 0., 0., 560.), None);
        assert_eq!(super::compute_scrollbar_metrics(600., 1., 0., 560.), None);

        let m = super::compute_scrollbar_metrics(600., 600., 300., 560.).unwrap();
        assert!((m.thumb_height - 280.).abs() < 0.01);
        assert!((m.thumb_top - 140.).abs() < 0.01);

        let tiny = super::compute_scrollbar_metrics(500., 50_000., 50_000., 460.).unwrap();
        assert_eq!(tiny.thumb_height, super::SCROLLBAR_MIN_THUMB);
        assert!((tiny.thumb_top - (460. - super::SCROLLBAR_MIN_THUMB)).abs() < 0.01);
    }

    #[test]
    fn diff_block_splice_keeps_untouched_prefix_and_suffix() {
        use pumice_core::{BlockTree, Markdown};
        let before_src = "第一段\n\n第二段甲\n\n第三段\n\n第四段";
        let after_src = "第一段\n\n第二段乙丙丁\n\n第三段\n\n第四段";
        let old_tree = BlockTree::build(before_src, &Markdown::parse(before_src));
        let new_tree = BlockTree::build(after_src, &Markdown::parse(after_src));
        let edit_start = before_src.find("甲").unwrap();
        let (old_range, new_count) = super::diff_block_splice(
            &old_tree.items,
            &new_tree.items,
            &(edit_start..edit_start + "甲".len()),
            "乙丙丁".len(),
        );
        assert_eq!(old_range, 1..2);
        assert_eq!(new_count, 1);

        // 跨段删除触及第四段起点时，安全重编排受触及区间并保留前置段落
        let del_src = "第一段\n\n第四段";
        let del_tree = BlockTree::build(del_src, &Markdown::parse(del_src));
        let del_start = before_src.find("第二段").unwrap();
        let del_end = before_src.find("第四段").unwrap();
        let (old_range, new_count) = super::diff_block_splice(
            &old_tree.items,
            &del_tree.items,
            &(del_start..del_end),
            0,
        );
        assert_eq!(old_range, 1..4);
        assert_eq!(new_count, 1);

        // 仅编辑第二、三段内部区间时，前后未触及段落全部保留
        let mid_src = "第一段\n\n合并段\n\n第四段";
        let mid_tree = BlockTree::build(mid_src, &Markdown::parse(mid_src));
        let mid_start = before_src.find("第二段").unwrap();
        let mid_end = before_src.find("第三段").unwrap() + "第三段".len();
        let (old_range, new_count) = super::diff_block_splice(
            &old_tree.items,
            &mid_tree.items,
            &(mid_start..mid_end),
            "合并段".len(),
        );
        assert_eq!(old_range, 1..3);
        assert_eq!(new_count, 1);
    }

    #[test]
    fn scroll_anim_interpolates_with_ease_out_and_finishes() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let anim = super::ScrollAnim {
            start_y: 100.0,
            target_y: 500.0,
            target_item: Some(8),
            target_bias_y: 0.0,
            target_center_offset: None,
            started: t0,
            duration: Duration::from_millis(240),
        };
        let (y0, r0) = anim.sample_to(t0, anim.target_y);
        assert_eq!(y0, 100.0);
        assert!(r0);

        let (ymid, rmid) = anim.sample_to(t0 + Duration::from_millis(120), anim.target_y);
        assert!(ymid > 300.0 && ymid < 500.0);
        assert!(rmid);

        let (yend, rend) = anim.sample_to(t0 + Duration::from_millis(240), anim.target_y);
        assert_eq!(yend, 500.0);
        assert!(!rend);

        // 动态跟踪更新后的目标高度：中途顺滑趋近新目标，终点精确收敛。
        let (ymid_live, rmid_live) = anim.sample_to(t0 + Duration::from_millis(120), 650.0);
        assert!(ymid_live > ymid && ymid_live < 650.0);
        assert!(rmid_live);

        let (yend_live, rend_live) = anim.sample_to(t0 + Duration::from_millis(240), 650.0);
        assert_eq!(yend_live, 650.0);
        assert!(!rend_live);
    }

    #[test]
    fn clamped_top_scroll_offset_guards_short_and_bottom_targets() {
        let heights = super::HeightTable::from_estimates(vec![100.0, 100.0, 100.0, 100.0]);
        let assert_offset = |actual: gpui::ListOffset, item_ix: usize, offset_px: f32| {
            assert_eq!(actual.item_ix, item_ix);
            assert_eq!(actual.offset_in_item, px(offset_px));
        };

        // 视口尚未完成首次排版时，仍保留目标项顶对齐。
        let pre_layout = super::clamped_top_scroll_offset(&heights, 2, 0.0, 0.0);
        assert_offset(pre_layout, 2, 0.0);

        // 整篇文档不超过视口高度时归零，避免底部留出空白。
        let short_doc = super::clamped_top_scroll_offset(&heights, 2, 500.0, 0.0);
        assert_offset(short_doc, 0, 0.0);

        // 目标位于可滚动区间内时顶对齐目标块。
        let mid_target = super::clamped_top_scroll_offset(&heights, 1, 150.0, 250.0);
        assert_offset(mid_target, 1, 0.0);

        // 目标靠近末尾时钳制到 max_scroll（第 2 项偏移 50px，总顶高 250px）。
        let bottom_target = super::clamped_top_scroll_offset(&heights, 3, 150.0, 250.0);
        assert_offset(bottom_target, 2, 50.0);
    }

    #[test]
    fn details_toggle_splice_stays_local() {
        use std::collections::BTreeSet;
        use pumice_core::{BlockMetrics, BlockTree, Markdown};

        let mut src = String::from("前段\n\n<details>\n<summary>标题</summary>\n\n");
        let details_start = src.find("<details>").unwrap();
        for i in 0..40 {
            src.push_str(&format!("子段 {i}\n\n"));
        }
        src.push_str("</details>\n\n后段");
        let md = Markdown::parse(&src);
        let collapsed = BlockTree::build(&src, &md);
        let mut open = BTreeSet::new();
        open.insert(details_start);
        let expanded = BlockTree::build_with_open_details(&src, &md, &BlockMetrics::default(), &open);
        let (old_range, new_count) = super::diff_block_splice(
            &collapsed.items,
            &expanded.items,
            &(details_start..details_start),
            0,
        );
        assert_eq!(old_range, 1..2);
        assert!(new_count > 20);
    }

    #[test]
    fn est_offsets_are_monotonic_and_round_trip_scroll_positions() {
        use gpui::px;

        // 空列表边界
        let empty = super::HeightTable::from_estimates(Vec::new());
        assert_eq!(empty.snapshot_offsets(), vec![0.0]);
        let empty_mapped = empty.list_offset_for_y(100.0);
        assert_eq!(empty_mapped.item_ix, 0);
        assert_eq!(empty_mapped.offset_in_item, px(0.));

        // 前缀和单调性与双向映射
        let mut table = super::HeightTable::from_estimates(vec![60.0, 40.0, 110.0, 90.0]);
        let offsets = table.snapshot_offsets();
        assert_eq!(offsets, vec![0.0, 60.0, 100.0, 210.0, 300.0]);

        // 负值与超界值均安全钳制，中间值精确回映射
        let neg_mapped = table.list_offset_for_y(-20.0);
        assert_eq!(neg_mapped.item_ix, 0);
        assert_eq!(neg_mapped.offset_in_item, px(0.));
        let mid_y = offsets[2] + 5.0;
        let mapped = table.list_offset_for_y(mid_y);
        assert_eq!(mapped.item_ix, 2);
        assert!((f32::from(mapped.offset_in_item) - 5.0).abs() < 1e-3);
        let recovered = table.scroll_y_for(mapped);
        assert!((recovered - mid_y).abs() < 1e-3);

        let end_mapped = table.list_offset_for_y(table.total_height() + 500.0);
        assert_eq!(end_mapped.item_ix, table.len() - 1);

        // 实测更新与局部 splice 均保持前缀和严格单调且保留未触及项缓存
        assert!(table.set_measured_batch(&[(1, 320.0), (2, 180.0)]));
        assert!(table.is_measured(1));
        assert!(!table.is_measured(0));
        assert_eq!(table.height(1), Some(320.0));
        table.splice(0..1, vec![90.0, 45.0]);
        assert!(!table.is_measured(0));
        assert!(!table.is_measured(1));
        assert!(table.is_measured(2));
        assert_eq!(table.height(2), Some(320.0));
        for w in table.snapshot_offsets().windows(2) {
            assert!(w[1] >= w[0]);
        }

        // invalidate 后清除实测状态、更新估算高度并重新计入待测队列
        table.invalidate(2, Some(480.0));
        assert!(!table.is_measured(2));
        assert_eq!(table.height(2), Some(480.0));
        let batch = table.next_unmeasured_batch_with_scope(2, 4, true);
        assert_eq!(batch.first().copied(), Some(2));
    }

    #[test]
    fn prebuilt_document_matches_parsed_headings_and_stats() {
        use pumice_core::MarkdownOptions;

        let src = "# 一级标题\n\n正文内容 Hello World\n\n## 二级标题\n\n- 列表项\n";
        let prebuilt = super::PrebuiltDocument::build(src, MarkdownOptions::default());
        assert_eq!(prebuilt.doc.len(), src.len());
        assert_eq!(prebuilt.outline.len(), 2);
        assert_eq!(prebuilt.outline[0].title, "一级标题");
        assert_eq!(prebuilt.outline[1].title, "二级标题");
        assert!(!prebuilt.block_tree.items.is_empty());
        assert!(prebuilt.stats.words > 0);
    }

    #[test]
    fn source_splice_preserves_scroll_instead_of_top_aligning_edited_row() {
        use gpui::{ListAlignment, ListOffset, ListState, px};

        let list = ListState::new(20, ListAlignment::Top, px(160.));
        let prev_scroll = ListOffset {
            item_ix: 3,
            offset_in_item: px(8.),
        };
        list.scroll_to(prev_scroll);

        // 编辑视口中部第 10 行：splice 后该行变为未测量，若同步调用 reveal_scroll 会误将第 10 行顶到视口顶部
        let edited = 10..11;
        list.splice(edited.clone(), 1);
        assert_eq!(reveal_scroll(&list, 10).map(|top| top.item_ix), Some(10));
        assert_eq!(
            super::spliced_top_scroll(&edited, prev_scroll, false, 3, 10).map(|top| top.item_ix),
            None
        );
        // 保持当前视口顶部第 3 行及其子行偏移不变
        assert_eq!(list.logical_scroll_top().item_ix, 3);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(8.));

        // 在第 3 行上方插入 2 行时，logical_scroll_top 自动顺移到第 5 行且子行偏移不丢失
        let above = 1..2;
        list.splice(above.clone(), 3);
        assert_eq!(
            super::spliced_top_scroll(&above, prev_scroll, false, 5, 1).map(|top| top.item_ix),
            None
        );
        assert_eq!(list.logical_scroll_top().item_ix, 5);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(8.));
    }

    #[test]
    fn spliced_top_scroll_restores_partial_top_row_or_tracks_deleted_top() {
        use gpui::{ListAlignment, ListOffset, ListState, px};

        let list = ListState::new(12, ListAlignment::Top, px(160.));
        let prev_scroll = ListOffset {
            item_ix: 4,
            offset_in_item: px(12.),
        };
        list.scroll_to(prev_scroll);

        // 编辑当前视口顶部所在的折行时，splice 会把 offset_in_item 清零，需恢复原偏移
        let top_edit = 4..5;
        list.splice(top_edit.clone(), 1);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(0.));
        let restored = super::spliced_top_scroll(&top_edit, prev_scroll, false, 4, 4).unwrap();
        list.scroll_to(restored);
        assert_eq!(list.logical_scroll_top().item_ix, 4);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(12.));

        // 若视口顶部所在行本身被删除合并，则回落到原顶偏移映射的块，不强制把远端光标顶到视口最上方
        let deleted = super::spliced_top_scroll(&(3..5), prev_scroll, true, 3, 9).unwrap();
        assert_eq!(deleted.item_ix, 3);
        assert_eq!(deleted.offset_in_item, px(0.));
    }

    #[test]
    fn manual_scroll_guard_and_native_scroll_lock_timing() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut last_manual: Option<Instant> = None;
        let mut lock_until: Option<Instant> = None;
        let is_manual = |at: Option<Instant>, now: Instant| {
            at.is_some_and(|prev| now.saturating_duration_since(prev) < super::MANUAL_SCROLL_GUARD)
        };
        let is_locked = |until: Option<Instant>, now: Instant| {
            until.is_some_and(|u| now < u)
        };

        assert!(!is_manual(last_manual, t0));
        assert!(!is_locked(lock_until, t0));

        // 60ms 手动滚动保护窗口
        last_manual = Some(t0);
        assert!(is_manual(last_manual, t0 + Duration::from_millis(59)));
        assert!(!is_manual(last_manual, t0 + Duration::from_millis(60)));

        // 100ms 滚轮屏蔽窗口
        lock_until = Some(t0 + super::NATIVE_SCROLL_LOCK);
        assert!(is_locked(lock_until, t0 + Duration::from_millis(99)));
        assert!(!is_locked(lock_until, t0 + Duration::from_millis(100)));
    }

    #[test]
    fn large_prebuilt_and_local_measurement_scope_stay_bounded() {
        use pumice_core::MarkdownOptions;

        let mut big = String::new();
        for i in 0..5000 {
            big.push_str(&format!("{i}\n"));
        }
        let prebuilt = super::PrebuiltDocument::build(&big, MarkdownOptions::default());
        assert!(!prebuilt.parsed_complete);
        assert_eq!(prebuilt.doc.line_count(), 5001);
        assert_eq!(prebuilt.block_tree.items.len(), 5000);
        assert_eq!(prebuilt.heights.len(), 5000);

        let mut table = super::HeightTable::from_estimates(vec![24.0; 5000]);
        let local = table.next_unmeasured_batch_with_scope(1000, 64, false);
        assert!(!local.is_empty());
        assert!(local.iter().all(|&ix| (952..=1048).contains(&ix)));
        let updates: Vec<(usize, f32)> = local.iter().map(|&ix| (ix, 26.0)).collect();
        table.set_measured_batch(&updates);
        assert!(table.has_unmeasured_near(1000, 48));
    }

    #[test]
    fn code_block_single_empty_and_body_lines_cover_all_blank_shapes() {
        // 紧凑空块 ` ```\n``` `：单行空块，body lines 指向闭围栏占位行。
        let compact = "```java\n```";
        let doc_c = Document::new(compact);
        let md_c = Markdown::parse(compact);
        let block = &md_c.code_blocks[0];
        assert!(md_c.is_single_empty_code_body(block, &compact[block.content.clone()]));
        assert_eq!(super::code_block_body_lines(&doc_c, &md_c.code_blocks[0]), (1, 1));

        // 单空行块 ` ```\n\n``` `：单行空块，body lines = (1, 1)。
        let single = "```java\n\n```";
        let doc_s = Document::new(single);
        let md_s = Markdown::parse(single);
        let block = &md_s.code_blocks[0];
        assert!(md_s.is_single_empty_code_body(block, &single[block.content.clone()]));
        assert_eq!(super::code_block_body_lines(&doc_s, &md_s.code_blocks[0]), (1, 1));

        // 多行空块 ` ```\n\n\n``` `：非单行空块，body lines = (1, 2)。
        let multi = "```java\n\n\n```";
        let doc_m = Document::new(multi);
        let md_m = Markdown::parse(multi);
        let block = &md_m.code_blocks[0];
        assert!(!md_m.is_single_empty_code_body(block, &multi[block.content.clone()]));
        assert_eq!(super::code_block_body_lines(&doc_m, &md_m.code_blocks[0]), (1, 2));

        // 含首末空行的代码块：body lines 完整覆盖首空行与末空行。
        let edged = "```java\n\nqwe\n\n```";
        let doc_e = Document::new(edged);
        let md_e = Markdown::parse(edged);
        let block = &md_e.code_blocks[0];
        assert!(!md_e.is_single_empty_code_body(block, &edged[block.content.clone()]));
        assert_eq!(super::code_block_body_lines(&doc_e, &md_e.code_blocks[0]), (1, 3));

        // 嵌套在空列表项同行的空代码块视为单行空块；顶层含用户键入空格的代码块不误判为空块。
        let nested_empty = "- ```rust\n  \n  ```";
        let md_ne = Markdown::parse(nested_empty);
        let block = &md_ne.code_blocks[0];
        assert!(md_ne.is_single_empty_code_body(block, &nested_empty[block.content.clone()]));

        let top_spaces = "```rust\n  \n```";
        let md_ts = Markdown::parse(top_spaces);
        let block = &md_ts.code_blocks[0];
        assert!(!md_ts.is_single_empty_code_body(block, &top_spaces[block.content.clone()]));
    }

    #[test]
    fn sync_block_tree_for_live_mode_covers_small_medium_and_large_plain_docs() {
        use std::collections::BTreeSet;
        use pumice_core::{
            BlockTree, DocStats, MarkdownOptions, Selection, TopBlockKind, blocks::BlockMetrics,
        };

        let metrics = BlockMetrics::default();
        let opts = MarkdownOptions::all();
        let open = BTreeSet::new();

        // 1. <= 64 KiB：模拟源码模式在 HTML/video/table/script/comment 前插入 `\r\n` 与 `\n`，
        //    且 `parsed_revision == doc.revision()`（复现旧 schedule_parse 早退 Bug）。
        let base = "前文\r\n<video controls src=\"a.mp4\"></video>\r\n\r\n<div align=\"center\">盒</div>\r\n\r\n<script>\r\nconst x = 1;\r\n</script>\r\n\r\n<!-- 单行注释 -->\r\n\r\n<table><tr><td>甲</td></tr></table>\r\n";
        for (needle, nl) in [
            ("<video controls", "\r\n"),
            ("<div align=\"center\"", "\r\n"),
            ("<script>", "\r\n"),
            ("<!-- 单行注释 -->", "\r\n"),
            ("<table>", "\r\n"),
            ("<video controls", "\n"),
        ] {
            let mut doc = Document::new(base);
            let mut block_tree = BlockTree::build(base, &Markdown::parse_live(base, opts, None));
            let mut parsed_gen = 1u64;
            let mut bt_gen = 1u64;
            let mut bt_rev = doc.revision();
            let mut bt_parsed_rev = doc.revision();
            let mut outline = Vec::new();
            let mut stats = DocStats::default();

            let pos = base.find(needle).unwrap();
            doc.edit(pos..pos, nl, Selection::caret(pos), Selection::caret(pos + nl.len()));
            // 模拟源码模式下 sync_parse_after_edit 更新了 parsed 与 parsed_revision，却未重建 block_tree。
            let after_text = doc.snapshot().to_string();
            let mut parsed = Markdown::parse_live(&after_text, opts, None);
            let mut parsed_rev = doc.revision();

            let outcome = super::sync_block_tree_for_live_mode(
                &doc,
                1,
                opts,
                &metrics,
                &open,
                None,
                false,
                &mut parsed,
                &mut parsed_rev,
                &mut parsed_gen,
                &mut outline,
                &mut stats,
                &mut block_tree,
                &mut bt_gen,
                &mut bt_rev,
                &mut bt_parsed_rev,
            );
            assert!(outcome.tree_rebuilt);
            assert!(!outcome.needs_async_parse);
            assert_eq!(bt_rev, doc.revision());
            assert_eq!(bt_parsed_rev, parsed_rev);
            for item in &block_tree.items {
                assert!(after_text.is_char_boundary(item.range.start));
                assert!(after_text.is_char_boundary(item.range.end));
                if item.kind == TopBlockKind::Html {
                    assert!(
                        parsed.html_blocks.iter().any(|b| b.range.start == item.range.start),
                        "HTML 块起点应与最新 parsed 完全一致: {needle}"
                    );
                }
            }
        }

        // 2. > 64 KiB 且后台异步解析尚未完成：先切换为安全的纯行块树并要求触发异步解析。
        let medium = "段落正文内容。\n".repeat(4500); // > 64 KiB
        assert!(medium.len() > super::SYNC_PARSE_LIMIT);
        let mut doc_m = Document::new(&medium);
        let mut parsed_m = Markdown::parse_live(&medium, opts, None);
        let mut bt_m = BlockTree::build(&medium, &parsed_m);
        let mut pr_m = doc_m.revision();
        let mut pg_m = 2u64;
        let mut btg_m = 2u64;
        let mut btr_m = doc_m.revision();
        let mut btp_m = doc_m.revision();
        let mut outline_m = Vec::new();
        let mut stats_m = DocStats::default();
        doc_m.edit(0..0, "\r\n", Selection::caret(0), Selection::caret(2));
        let outcome_m = super::sync_block_tree_for_live_mode(
            &doc_m,
            2,
            opts,
            &metrics,
            &open,
            None,
            false,
            &mut parsed_m,
            &mut pr_m,
            &mut pg_m,
            &mut outline_m,
            &mut stats_m,
            &mut bt_m,
            &mut btg_m,
            &mut btr_m,
            &mut btp_m,
        );
        assert!(outcome_m.tree_rebuilt);
        assert!(outcome_m.needs_async_parse);
        assert_eq!(btr_m, doc_m.revision());
        assert_eq!(btp_m, pr_m);

        // 3. large_plain 模式：在解析前缀之后编辑，前缀中的标题和 HTML 卡片仍可见。
        let large = format!(
            "# 前缀标题\n\n<div>预览</div>\n\n{}",
            "尾\n".repeat(super::FULL_PARSE_MAX_LINES)
        );
        let cut = pumice_core::prefix_boundary(&large, super::SYNC_PARSE_LIMIT);
        let mut doc_l = Document::new(&large);
        assert!(doc_l.line_count() > super::FULL_PARSE_MAX_LINES);
        let mut parsed_l = Markdown::parse_with(&large[..cut], opts);
        let mut bt_l = BlockTree::build_fast_plain(&large, Some((&parsed_l, cut)), &metrics, &open);
        let mut pr_l = u64::MAX;
        let mut pg_l = 3;
        let mut btg_l = 3u64;
        let mut btr_l = doc_l.revision();
        let mut btp_l = u64::MAX;
        let mut outline_l = Vec::new();
        let mut stats_l = DocStats::default();
        let tail = doc_l.len();
        assert!(tail > cut);
        doc_l.edit(
            tail..tail,
            "新增\n",
            Selection::caret(tail),
            Selection::caret(tail + "新增\n".len()),
        );
        let outcome_l = super::sync_block_tree_for_live_mode(
            &doc_l,
            3,
            opts,
            &metrics,
            &open,
            None,
            true,
            &mut parsed_l,
            &mut pr_l,
            &mut pg_l,
            &mut outline_l,
            &mut stats_l,
            &mut bt_l,
            &mut btg_l,
            &mut btr_l,
            &mut btp_l,
        );
        assert!(outcome_l.tree_rebuilt);
        assert!(outcome_l.parsed_updated);
        assert_eq!(btr_l, doc_l.revision());
        assert_eq!(outline_l[0].title, "前缀标题");
        assert!(
            bt_l.items
                .iter()
                .any(|item| item.kind == TopBlockKind::Html)
        );
    }

    #[test]
    fn layout_gap_anim_detects_collapse_expand_consume_and_pad_transitions() {
        use std::collections::BTreeSet;
        use std::time::Instant;
        use pumice_core::{BlockMetrics, BlockTree, Markdown, PARAGRAPH_GAP};

        let metrics = BlockMetrics::default();
        let details = BTreeSet::new();
        let line_h = 26.0_f32;
        let now = Instant::now();

        // 1. k=1 离开光标：活跃占位行 L1 从 H 收拢为 PARAGRAPH_GAP（start_delta = H - G > 0）。
        let s1 = "a\n\na";
        let md1 = Markdown::parse(s1);
        let old1 = BlockTree::build_with_active_blank(s1, &md1, &metrics, &details, Some(1));
        let new1 = BlockTree::build_with_active_blank(s1, &md1, &metrics, &details, None);
        let anim1 = super::detect_layout_gap_anim(
            &old1.items,
            &new1.items,
            1,
            0,
            line_h,
            None,
            now,
        )
        .expect("k=1 离开光标应生成收拢动画");
        assert_eq!(anim1.line, 2);
        assert!((anim1.start_delta - (line_h - PARAGRAPH_GAP)).abs() < 0.05);

        // 2. k=2 离开光标：L3 段前距从 0 平滑展开至 PARAGRAPH_GAP（start_delta = -G < 0）。
        let s2 = "a\n\n\na";
        let md2 = Markdown::parse(s2);
        let old2 = BlockTree::build_with_active_blank(s2, &md2, &metrics, &details, Some(2));
        let new2 = BlockTree::build_with_active_blank(s2, &md2, &metrics, &details, None);
        let anim2 = super::detect_layout_gap_anim(
            &old2.items,
            &new2.items,
            2,
            0,
            line_h,
            None,
            now,
        )
        .expect("k=2 离开光标应生成展开动画");
        assert_eq!(anim2.line, 3);
        assert!((anim2.start_delta + PARAGRAPH_GAP).abs() < 0.05);

        // 3. k=3 在空段 1（L2）输字向下截取 L3：L4 平滑上移收拢（start_delta = H + G）。
        let before_consume = "a\n\n\n\na";
        let after_consume = "a\n\nx\n\na";
        let old3 = BlockTree::build(before_consume, &Markdown::parse(before_consume));
        let new3 = BlockTree::build(after_consume, &Markdown::parse(after_consume));
        let anim3 = super::detect_layout_gap_anim(
            &old3.items,
            &new3.items,
            2,
            0,
            line_h,
            None,
            now,
        )
        .expect("空段输字向下截取应生成平滑收拢动画");
        assert_eq!(anim3.line, 4);
        assert!((anim3.start_delta - (line_h + PARAGRAPH_GAP)).abs() < 0.05);

        // 4. 引用块内 k=2 离开光标：同样对子段 L3 生成 0 -> PARAGRAPH_GAP 展开动画。
        let q2 = "> a\n> \n> \n> a";
        let md_q2 = Markdown::parse(q2);
        let old_q = BlockTree::build_with_active_blank(q2, &md_q2, &metrics, &details, Some(2));
        let new_q = BlockTree::build_with_active_blank(q2, &md_q2, &metrics, &details, None);
        let anim_q = super::detect_layout_gap_anim(
            &old_q.items,
            &new_q.items,
            2,
            0,
            line_h,
            None,
            now,
        )
        .expect("引用块内 k=2 离开光标应生成展开动画");
        assert_eq!(anim_q.line, 3);
        assert!((anim_q.start_delta + PARAGRAPH_GAP).abs() < 0.05);
    }

    #[test]
    fn height_table_incremental_range_estimates_preserve_measured_and_block_sums() {
        let mut table = super::HeightTable::from_estimates(vec![20.0; 200]);
        assert!((table.total_height() - 4000.0).abs() < 0.01);
        assert_eq!(table.unmeasured_count(), 200);

        // 模拟视口内 60..70 已实测为 40px。
        let measured: Vec<(usize, f32)> = (60..70).map(|i| (i, 40.0)).collect();
        table.set_measured_batch(&measured);
        assert_eq!(table.unmeasured_count(), 190);
        assert!((table.total_height() - 4200.0).abs() < 0.01);

        // 增量更新 50..130 为 30px 且 keep_measured=true：60..70 仍保留 40px，其余 70 项变为 30px。
        table.set_estimates_range(50, &vec![30.0; 80], true);
        assert_eq!(table.height(50), Some(30.0));
        assert_eq!(table.height(65), Some(40.0));
        assert_eq!(table.height(129), Some(30.0));
        assert_eq!(table.height(130), Some(20.0));
        let expected_total = 120.0 * 20.0 + 70.0 * 30.0 + 10.0 * 40.0;
        assert!((table.total_height() - expected_total).abs() < 0.05);
        assert!((table.item_top(130).unwrap() - (50.0 * 20.0 + 70.0 * 30.0 + 10.0 * 40.0)).abs() < 0.05);

        // mark_all_unmeasured 仅清空实测标志而不破坏高度汇总。
        table.mark_all_unmeasured();
        assert_eq!(table.unmeasured_count(), 200);
        assert!((table.total_height() - expected_total).abs() < 0.05);
        assert!(!table.is_measured(65));

        // keep_measured=false 时覆盖全部指定区间。
        table.set_estimates_range(60, &vec![25.0; 10], false);
        assert_eq!(table.height(65), Some(25.0));
        let expected_after = expected_total - 10.0 * 15.0;
        assert!((table.total_height() - expected_after).abs() < 0.05);
    }

    #[test]
    fn current_hit_overlaps_checks_only_active_hit() {
        let hits = [0..5, 12..18];
        assert!(super::hit_overlaps(hits.first(), &(0..11)));
        assert!(!super::hit_overlaps(hits.first(), &(12..24)));
        assert!(!super::hit_overlaps(hits.first(), &(5..12)));
        assert!(!super::hit_overlaps(hits.first(), &(0..0)));

        assert!(!super::hit_overlaps(hits.get(1), &(0..11)));
        assert!(super::hit_overlaps(hits.get(1), &(12..24)));
        assert!(!super::hit_overlaps(None, &(0..24)));
    }
}
