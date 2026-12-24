//! 编辑器状态模型：文档、选区、块树、高亮/排版缓存、IME 组合态与拖选快照。

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::*;
use pumice_core::{
    BlockTree, CodeBlock, DocStats, Document, HighlightToken, Markdown, MarkdownOptions, MathKind,
    MathSpan, Rows, Selection, TopBlock, count_doc_stats, highlight_block,
    prefix_boundary,
};
#[cfg(test)]
use pumice_core::TopBlockKind;

use super::{
    geometry::Geometry,
    layout::RenderMode,
    projection::RowLayout,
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
pub const SCROLLBAR_HOLD: Duration = Duration::from_millis(1200);
pub const SCROLLBAR_MIN_THUMB: f32 = 28.0;
#[cfg(test)]
const EST_LIVE_LINE_H: f32 = 27.2;
#[cfg(test)]
const EST_SOURCE_LINE_H: f32 = 24.0;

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
    /// 在后台线程构建文档模型：小文档全量解析；大文档走渐进式首开（仅解析首屏前缀并按 `\n` 快速建树），同时预计算初始高度表。
    pub fn build(text: &str, options: MarkdownOptions) -> Self {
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
            let stats = count_doc_stats(text, options);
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

        let initial_width = 860.0 - crate::ui::theme::metrics::DOC_PAD_X * 2.0;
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

/// 根据顶层块列表生成默认估算高度序列（无窗口宽度上下文时的基准回退）。
#[cfg(test)]
pub(super) fn build_est_heights_live(items: &[TopBlock]) -> Vec<f32> {
    let len = items.len();
    let mut heights = Vec::with_capacity(len);
    for (ix, block) in items.iter().enumerate() {
        let top_pad = if ix == 0 {
            crate::ui::theme::metrics::DOC_PAD_TOP
        } else {
            0.0
        };
        let bottom_pad = if ix + 1 == len {
            super::layout::LIVE_BOTTOM_PAD
        } else {
            0.0
        };
        let h = if block.kind == TopBlockKind::DetailsFooter {
            top_pad + bottom_pad
        } else {
            let lines = (block.last_line.saturating_sub(block.first_line) + 1) as f32;
            let body = match block.kind {
                TopBlockKind::Heading(1) => lines * 43.2,
                TopBlockKind::Heading(2) => lines * 34.3,
                TopBlockKind::Heading(3) => lines * 34.3,
                TopBlockKind::Heading(4) => lines * 28.0,
                TopBlockKind::Heading(_) => lines * 22.4,
                TopBlockKind::Code | TopBlockKind::CodeChunk { .. } => lines * 24.0 + 38.0,
                TopBlockKind::Table => lines * 34.0 + 16.0,
                TopBlockKind::Rule => EST_LIVE_LINE_H,
                TopBlockKind::Math => 42.0,
                _ => lines * EST_LIVE_LINE_H,
            };
            (top_pad + block.gap_before + body + bottom_pad).max(1.0)
        };
        heights.push(h);
    }
    heights
}

/// 根据源码模式总显示行数生成默认估算高度序列。
#[cfg(test)]
pub(super) fn build_est_heights_source(count: usize) -> Vec<f32> {
    let mut heights = Vec::with_capacity(count);
    for i in 0..count {
        let top_pad = if i == 0 {
            crate::ui::theme::metrics::DOC_PAD_TOP
        } else {
            0.0
        };
        let bottom_pad = if i + 1 == count {
            super::layout::SOURCE_BOTTOM_PAD
        } else {
            0.0
        };
        heights.push(top_pad + EST_SOURCE_LINE_H + bottom_pad);
    }
    heights
}

/// 统一条目高度表：支持从初始估算平滑升级为真实像素高度，并维护前缀和以供滚动条与锚点映射。
#[derive(Clone, Debug, Default)]
pub(super) struct HeightTable {
    heights: Vec<f32>,
    measured: Vec<bool>,
    offsets: Vec<f32>,
    unmeasured_count: usize,
    next_probe_cursor: usize,
}

impl HeightTable {
    pub fn from_estimates(estimates: Vec<f32>) -> Self {
        let len = estimates.len();
        let mut table = Self {
            heights: estimates,
            measured: vec![false; len],
            offsets: Vec::with_capacity(len + 1),
            unmeasured_count: len,
            next_probe_cursor: 0,
        };
        table.rebuild_offsets_from(0);
        table
    }

    fn rebuild_offsets_from(&mut self, start: usize) {
        let len = self.heights.len();
        if self.offsets.len() != len + 1 {
            self.offsets.resize(len + 1, 0.0);
        }
        let start = start.min(len);
        if start == 0 {
            self.offsets[0] = 0.0;
        }
        let mut acc = self.offsets[start];
        for i in start..len {
            acc += self.heights[i].max(0.0);
            self.offsets[i + 1] = acc;
        }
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

    pub fn offsets(&self) -> &[f32] {
        &self.offsets
    }

    pub fn total_height(&self) -> f32 {
        self.offsets.last().copied().unwrap_or(0.0)
    }

    pub fn item_top(&self, item: usize) -> Option<f32> {
        if item >= self.heights.len() {
            return None;
        }
        self.offsets.get(item).copied()
    }

    pub fn scroll_y_for(&self, scroll: ListOffset) -> f32 {
        estimated_scroll_y_from(&self.offsets, scroll)
    }

    pub fn list_offset_for_y(&self, y: f32) -> ListOffset {
        list_offset_for_y(&self.offsets, y)
    }

    /// 批量写入实测高度，仅从最小变更下标起重建一次前缀和。
    pub fn set_measured_batch(&mut self, updates: &[(usize, f32)]) -> bool {
        let mut min_dirty = usize::MAX;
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
                min_dirty = min_dirty.min(ix);
            }
        }
        if min_dirty < self.heights.len() {
            self.rebuild_offsets_from(min_dirty);
            true
        } else {
            false
        }
    }

    /// 更新尚未实测条目的估算高度（例如后台图片头尺寸探测完成）。
    #[cfg(test)]
    pub fn update_estimates(&mut self, updates: &[(usize, f32)]) -> bool {
        let mut min_dirty = usize::MAX;
        for &(ix, raw_h) in updates {
            if ix >= self.heights.len() || self.measured[ix] {
                continue;
            }
            let h = raw_h.max(0.0);
            if (self.heights[ix] - h).abs() > 0.05 {
                self.heights[ix] = h;
                min_dirty = min_dirty.min(ix);
            }
        }
        if min_dirty < self.heights.len() {
            self.rebuild_offsets_from(min_dirty);
            true
        } else {
            false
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
                self.rebuild_offsets_from(ix);
            }
        }
    }

    /// 局部替换 `[old_range]` 为新估算序列，保留未触及前缀与后缀的实测缓存。
    pub fn splice(&mut self, old_range: Range<usize>, new_estimates: Vec<f32>) {
        let start = old_range.start.min(self.heights.len());
        let end = old_range.end.clamp(start, self.heights.len());
        let removed_unmeasured = self.measured[start..end].iter().filter(|&&m| !m).count();
        let added_count = new_estimates.len();
        self.unmeasured_count = self.unmeasured_count - removed_unmeasured + added_count;
        self.heights.splice(start..end, new_estimates);
        self.measured
            .splice(start..end, std::iter::repeat_n(false, added_count));
        self.next_probe_cursor = self.next_probe_cursor.min(self.heights.len());
        self.rebuild_offsets_from(start);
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

    #[cfg(test)]
    pub fn next_unmeasured_batch(&mut self, center: usize, max_count: usize) -> Vec<usize> {
        self.next_unmeasured_batch_with_scope(center, max_count, true)
    }
}

/// 将列表逻辑滚动位置映射为像素坐标。
pub(super) fn estimated_scroll_y_from(offsets: &[f32], scroll: ListOffset) -> f32 {
    if offsets.len() <= 1 {
        return 0.0;
    }
    let count = offsets.len() - 1;
    let ix = scroll.item_ix.min(count - 1);
    let item_h = (offsets[ix + 1] - offsets[ix]).max(0.0);
    let in_item = f32::from(scroll.offset_in_item).clamp(0.0, item_h);
    offsets[ix] + in_item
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

pub(super) fn drag_frozen<'a>(
    text_drag: &TextDrag,
    frozen: Option<&'a [Range<usize>]>,
) -> Option<&'a [Range<usize>]> {
    match text_drag {
        TextDrag::Idle => None,
        TextDrag::Pressed(_) | TextDrag::Selecting => frozen,
    }
}

pub(super) fn frozen_at_press(
    syntax: &Markdown,
    doc: &Document,
    selection: Selection,
    focused: bool,
    expand_simple_block: bool,
) -> Vec<Range<usize>> {
    let mut frozen = revealed_inline_at(syntax, doc, selection, None);
    if focused {
        for range in revealed_replacements_at(syntax, doc, selection) {
            if !frozen.contains(&range) {
                frozen.push(range);
            }
        }
        for emoji in revealed_emojis_at(syntax, doc, selection) {
            if !frozen.contains(&emoji) {
                frozen.push(emoji);
            }
        }
        if expand_simple_block
            && selection.range().is_empty()
            && let Some(prefix) = heading_prefix_at(syntax, doc, selection.head)
            && !frozen.contains(&prefix)
        {
            frozen.push(prefix);
        }
    }
    frozen
}

pub(super) fn heading_prefix_at(
    syntax: &Markdown,
    doc: &Document,
    offset: usize,
) -> Option<Range<usize>> {
    let line = doc.line_at(offset.min(doc.len()));
    let start = doc.line_start(line);
    let text = doc.slice(start..doc.line_end(line));
    syntax.heading_prefix_range(start, &text)
}

/// 单击折叠 Emoji 字形后的选区：光标落在起始冒号之后（严格内部），只放置光标、不选中短码文本。
pub(super) fn emoji_click_selection(range: &Range<usize>) -> Selection {
    Selection::caret(range.start + 1)
}

/// 由选区推导应展开的 Emoji 源区间（与 `Projection` 的 `revealed` 键一致）。
///
/// 空选区时与 `emoji_at` 一致，光标须严格落在 `:code:` 内部（边界折叠）；
/// 非空选区与 `inline_owner_revealed` 对称，只看首/末字符起点是否命中
/// `[start, end)`（含两端冒号），被选区完整包住的中间 Emoji 不展开。
pub(super) fn revealed_emojis_at(
    syntax: &Markdown,
    doc: &Document,
    selection: Selection,
) -> Vec<Range<usize>> {
    let range = selection.range();
    if range.is_empty() {
        return syntax
            .emoji_at(selection.head)
            .map(|emoji| vec![emoji.range.clone()])
            .unwrap_or_default();
    }
    let last = last_char_start(doc, range.end, range.start);
    syntax
        .emojis
        .iter()
        .filter(|emoji| {
            let touched = |offset: usize| emoji.range.start <= offset && offset < emoji.range.end;
            touched(range.start) || touched(last)
        })
        .map(|emoji| emoji.range.clone())
        .collect()
}

/// 光标包含两端边界，非空选区只检查首末字素的起点，避免展开选区中间的标记。
pub(super) fn revealed_replacements_at(
    syntax: &Markdown,
    doc: &Document,
    selection: Selection,
) -> Vec<Range<usize>> {
    let range = selection.range();
    if range.is_empty() {
        return syntax
            .replacements_at(selection.head, true)
            .map(|item| item.range.clone())
            .collect();
    }
    let last = last_char_start(doc, range.end, range.start);
    let mut revealed = Vec::new();
    for offset in [range.start, last] {
        for item in syntax.replacements_at(offset, false) {
            if !revealed.contains(&item.range) {
                revealed.push(item.range.clone());
            }
        }
    }
    revealed
}

/// 冻结快照可能同时包含普通内联 owner、Emoji 与转义／实体的源区间，存在时原样返回。
pub(super) fn revealed_inline_at(
    syntax: &Markdown,
    doc: &Document,
    selection: Selection,
    frozen: Option<&[Range<usize>]>,
) -> Vec<Range<usize>> {
    if let Some(frozen) = frozen {
        return frozen.to_vec();
    }
    let range = selection.range();
    if range.is_empty() {
        return syntax.inline_owners_at(selection.head);
    }
    syntax.inline_revealed_between(range.start, last_char_start(doc, range.end, range.start))
}

pub(super) fn last_char_start(doc: &Document, end: usize, first: usize) -> usize {
    let end = doc.floor_boundary(end);
    doc.grapheme(end, false).max(first)
}

pub(super) fn inline_owner_revealed(
    owner: &Range<usize>,
    doc: &Document,
    selection: Selection,
) -> bool {
    let range = selection.range();
    if range.is_empty() {
        return owner.contains(&selection.head) || owner.end == selection.head;
    }
    let last = last_char_start(doc, range.end, range.start);
    [range.start, last]
        .into_iter()
        .any(|offset| owner.start <= offset && offset < owner.end)
}

/// 判断光标或选区是否仍停留/覆盖指定源码行，用于分割线在离开该行前保持源码态不闪烁。
pub(super) fn line_has_caret_or_selection(
    doc: &Document,
    line: usize,
    selection: Selection,
    reveal_head: usize,
) -> bool {
    let range = selection.range();
    if range.is_empty() {
        return doc.line_at(reveal_head) == line;
    }
    let line_start = doc.line_start(line);
    let line_end = doc.line_end(line);
    doc.line_at(reveal_head) == line
        || (range.start <= line_end && range.end > line_start)
}

/// 返回指定行内因光标/选区停留而保持原文可见的水平分割线区间。
pub(super) fn revealed_rule_spans(
    syntax: &Markdown,
    doc: &Document,
    line: usize,
    span: &Range<usize>,
    selection: Selection,
    reveal_head: usize,
    editor_focused: bool,
) -> Vec<Range<usize>> {
    if !editor_focused || !line_has_caret_or_selection(doc, line, selection, reveal_head) {
        return Vec::new();
    }
    syntax
        .styles_in(span.clone())
        .filter(|style| style.style == pumice_core::Style::Rule)
        .map(|style| style.range.clone())
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShapeKey {
    pub revision: u64,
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

pub(super) struct CachedHighlight {
    pub revision: u64,
    pub lines: Rc<Vec<Vec<HighlightToken>>>,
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

#[derive(Clone, Debug)]
pub(super) struct ScrollAnim {
    pub start_y: f32,
    pub target_y: f32,
    pub target_item: Option<usize>,
    pub target_bias_y: f32,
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
    pub generation: u64,
    pub parsing: bool,
    pub queued: Option<Task<()>>,
    pub(super) composition: Option<Composition>,
    pub(super) layouts: Rc<RefCell<BTreeMap<usize, Geometry>>>,
    pub(super) highlights: RefCell<BTreeMap<usize, CachedHighlight>>,
    pub(super) shapes: RefCell<BTreeMap<usize, Rc<ShapeEntry>>>,
    pub expanded_inline: Option<Range<usize>>,
    pub frozen_inline: Option<Vec<Range<usize>>>,
    pub preferred_x: Cell<Option<Pixels>>,
    pub(super) text_drag: TextDrag,
    pub caret_on: bool,
    pub task_toggle_seq: u64,
    pub task_anim: Option<(usize, bool, u64)>,
    pub(super) pending_reveal: Option<usize>,
    /// `Shift+Enter` 软换行后光标停留的临时空续行号（尚未输入首字符前保持可见且零段距）。
    pub(super) soft_break_line: Option<usize>,
    pub(super) scroll_anim: Option<ScrollAnim>,
    pub(super) wheel_scroll: SmoothScroller,
    pub(super) last_scroll_probe: Option<(ListOffset, f32)>,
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
}

impl EditorState {
    pub fn new(cx: &mut Context<super::EditorView>) -> Self {
        let list = Self::build_list(1, cx);
        Self {
            doc: Document::new(""),
            selection: Selection::default(),
            source: false,
            focus: cx.focus_handle(),
            list,
            rows: Rows::default(),
            block_tree: BlockTree::default(),
            parsed: Markdown::default(),
            open_details: Default::default(),
            outline: Vec::new(),
            stats: DocStats::default(),
            hits: Vec::new(),
            hit: None,
            parsed_revision: 0,
            parsed_generation: u64::MAX,
            generation: 0,
            parsing: false,
            queued: None,
            composition: None,
            layouts: Rc::default(),
            highlights: RefCell::default(),
            shapes: RefCell::default(),
            expanded_inline: None,
            frozen_inline: None,
            preferred_x: Cell::new(None),
            text_drag: TextDrag::Idle,
            caret_on: true,
            task_toggle_seq: 0,
            task_anim: None,
            pending_reveal: None,
            soft_break_line: None,
            scroll_anim: None,
            wheel_scroll: SmoothScroller::default(),
            last_scroll_probe: None,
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
        }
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
        full_measure: bool,
        cx: &mut Context<super::EditorView>,
    ) -> ListState {
        let mut list = ListState::new(count, ListAlignment::Top, px(360.));
        if full_measure {
            list = list.measure_all();
        }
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

    pub fn load(
        &mut self,
        text: &str,
        recovered: bool,
        caret: usize,
        options: MarkdownOptions,
        metrics: &pumice_core::blocks::BlockMetrics,
    ) {
        self.expanded_inline = None;
        self.frozen_inline = None;
        self.soft_break_line = None;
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
        self.highlights.borrow_mut().clear();
        self.shapes.borrow_mut().clear();
        self.outline.clear();
        self.hits.clear();
        self.hit = None;
        self.stats = if self.parsed_revision == self.doc.revision() {
            count_doc_stats(text, options)
        } else {
            DocStats {
                words: 0,
                chars: pumice_core::count_markdown_chars(text),
            }
        };
        self.composition = None;
        self.task_anim = None;
        self.pending_reveal = None;
        self.cancel_scroll_animations();
        self.scrollbar_drag = None;
        self.rows = Rows::new(&self.doc);
        self.block_tree = if text.len() <= FAST_OPEN_BYTES && self.doc.line_count() <= FAST_OPEN_LINES
        {
            BlockTree::build_with_open_details(text, &self.parsed, metrics, &self.open_details)
        } else {
            let prefix = (self.parsed_generation == self.generation).then_some((&self.parsed, cut));
            BlockTree::build_fast_plain(text, prefix, metrics, &self.open_details)
        };
        self.reset_items();
        self.reveal(caret);
    }

    /// 直接移交后台线程预构建完成的文档模型，主线程零解析、零建树、零统计。
    pub fn load_prebuilt(&mut self, prebuilt: PrebuiltDocument, caret: usize) {
        self.expanded_inline = None;
        self.frozen_inline = None;
        self.soft_break_line = None;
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
        self.highlights.borrow_mut().clear();
        self.shapes.borrow_mut().clear();
        self.outline = prebuilt.outline;
        self.hits.clear();
        self.hit = None;
        self.stats = prebuilt.stats;
        self.composition = None;
        self.task_anim = None;
        self.pending_reveal = None;
        self.cancel_scroll_animations();
        self.scrollbar_drag = None;
        self.rows = prebuilt.rows;
        self.block_tree = prebuilt.block_tree;
        self.heights = prebuilt.heights;
    }

    pub fn clear_shape_cache(&self) {
        self.shapes.borrow_mut().clear();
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
        if let Some(ime) = &self.composition {
            let content = ime.view.slice(block.content.clone());
            return Rc::new(highlight_content(&content));
        }
        let revision = self.doc.revision();
        if let Some(cached) = self.highlights.borrow().get(&block.range.start)
            && cached.revision == revision
        {
            return cached.lines.clone();
        }
        let content = self.doc.slice(block.content.clone());
        let lines = Rc::new(highlight_content(&content));
        let mut cache = self.highlights.borrow_mut();
        cache.retain(|_, entry| entry.revision == revision);
        cache.insert(
            block.range.start,
            CachedHighlight {
                revision,
                lines: lines.clone(),
            },
        );
        lines
    }

    pub fn analysis(&self) -> Option<&Markdown> {
        (self.parsed_generation == self.generation).then_some(&self.parsed)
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

    /// 在列表完成测量后检查目标偏移是否在当前视口内；若已在视野中则保持不动，仅在溢出时最小幅度揭示。
    pub fn ensure_offset_visible(&self, offset: usize) -> bool {
        let item = self.item_at(offset);
        let viewport = self.list.viewport_bounds();
        if viewport.size.height <= px(0.) {
            return false;
        }
        if let Some(bounds) = self.list.bounds_for_item(item) {
            if bounds.size.height <= viewport.size.height {
                if bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom() {
                    return false;
                }
                if bounds.top() < viewport.top() {
                    self.list.scroll_by(bounds.top() - viewport.top());
                    return true;
                }
                if bounds.bottom() > viewport.bottom() {
                    self.list.scroll_by(bounds.bottom() - viewport.bottom());
                    return true;
                }
                return false;
            }
            // 超长块（高度大于视口）：通过已绘制行几何精确定位光标，避免误滚动。
            if let Some(caret_pos) = self
                .layouts
                .borrow()
                .range(..=offset)
                .next_back()
                .and_then(|(_, g)| g.position(offset).map(|p| (p.y, g.line_height)))
            {
                let (caret_top, line_h) = caret_pos;
                let caret_bottom = caret_top + line_h;
                if caret_top >= viewport.top() && caret_bottom <= viewport.bottom() {
                    return false;
                }
                if caret_top < viewport.top() {
                    self.list.scroll_by(caret_top - viewport.top());
                    return true;
                }
                if caret_bottom > viewport.bottom() {
                    self.list.scroll_by(caret_bottom - viewport.bottom());
                    return true;
                }
                return false;
            }
            if bounds.top() <= viewport.top() && bounds.bottom() >= viewport.bottom() {
                return false;
            }
        }
        let scroll_top = self.list.logical_scroll_top();
        if item < scroll_top.item_ix {
            self.list.scroll_to(top_aligned(item));
            return true;
        }
        if item > scroll_top.item_ix {
            self.list.scroll_to_reveal_item(item);
            return true;
        }
        false
    }

    pub fn reveal(&self, offset: usize) {
        let item = self.item_at(offset);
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
        self.frozen_inline = None;
        self.selection.head = offset;
        if !extend {
            self.selection.anchor = offset;
        }
        self.caret_on = true;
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
pub(super) fn spliced_top_scroll(
    old_splice: &Range<usize>,
    prev_scroll: ListOffset,
    top_was_deleted: bool,
    restored_top_item: usize,
    after_head_item: usize,
) -> Option<ListOffset> {
    if top_was_deleted {
        Some(top_aligned(after_head_item))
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

/// 统一判定围栏代码块是否为单行空块（兼容 ```` ```\n``` ```` 与 ```` ```\n\n``` ```` 两种空块形态）。
pub(super) fn is_single_empty_code_block(doc: &Document, block: &CodeBlock) -> bool {
    if !block.fenced {
        return false;
    }
    if block.content.is_empty() {
        return true;
    }
    matches!(doc.slice(block.content.clone()).as_str(), "" | "\n" | "\r\n")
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

#[cfg(test)]
mod tests {
    use gpui::{ListAlignment, ListState, point, px};
    use pumice_core::{Document, Markdown, Selection};

    use super::{
        ShapeKey, TextDrag, drag_frozen, emoji_click_selection, frozen_at_press,
        inline_owner_revealed, last_char_start, reveal_scroll, revealed_emojis_at,
        revealed_inline_at, revealed_replacements_at, revealed_rule_spans, top_aligned,
    };
    use crate::ui::theme;

    #[test]
    fn replacement_reveal_uses_caret_boundaries_selection_ends_and_drag_snapshot() {
        let text = "前 \\*&copy;&#20013; 后";
        let doc = Document::new(text);
        let md = Markdown::parse(text);
        let escape = md.replacements[0].range.clone();
        let named = md.replacements[1].range.clone();
        let number = md.replacements[2].range.clone();
        let caret = |offset| revealed_replacements_at(&md, &doc, Selection::caret(offset));
        assert_eq!(caret(escape.start), vec![escape.clone()]);
        assert_eq!(caret(named.start), vec![escape.clone(), named.clone()]);
        assert_eq!(caret(named.start + 1), vec![named.clone()]);
        assert_eq!(caret(number.end), vec![number.clone()]);
        assert!(caret(number.end + 1).is_empty());

        let selection = Selection {
            anchor: number.end,
            head: escape.start,
        };
        assert_eq!(
            revealed_replacements_at(&md, &doc, selection),
            vec![escape, number]
        );
        let before = Selection::caret(named.start + 1);
        let frozen = frozen_at_press(&md, &doc, before, true, true);
        assert_eq!(frozen, vec![named]);
        assert_eq!(
            revealed_inline_at(&md, &doc, selection, Some(&frozen)),
            frozen
        );
        assert!(frozen_at_press(&md, &doc, before, false, true).is_empty());
    }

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
    fn revealed_inline_at_uses_selection_ends_and_freezes_on_drag() {
        let text = "前 **甲** 中 *乙* 后";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let bold_start = text.find("**甲**").unwrap();
        let bold_end = bold_start + "**甲**".len();
        let bold = bold_start..bold_end;

        assert_eq!(
            revealed_inline_at(&md, &doc, Selection::caret(bold_end), None),
            vec![bold.clone()]
        );

        let after = Selection {
            anchor: 0,
            head: bold_end + 1,
        };
        assert!(revealed_inline_at(&md, &doc, after, None).is_empty());
        assert!(!inline_owner_revealed(&bold, &doc, after));

        let inside = Selection {
            anchor: bold_start + 2,
            head: bold_start + 5,
        };
        assert_eq!(revealed_inline_at(&md, &doc, inside, None), vec![bold.clone()]);

        let frozen = vec![bold.clone()];
        assert_eq!(revealed_inline_at(&md, &doc, after, Some(&frozen)), vec![bold.clone()]);
        assert_eq!(
            revealed_inline_at(&md, &doc, Selection::caret(0), Some(&frozen)),
            vec![bold.clone()]
        );
        let back = Selection::caret(bold_end);
        assert!(inline_owner_revealed(&bold, &doc, back));
        assert!(!inline_owner_revealed(&bold, &doc, Selection::caret(0)));
    }

    #[test]
    fn last_char_start_walks_back_one_grapheme() {
        let crlf = Document::new("ab\r\ncd");
        assert_eq!(last_char_start(&crlf, 4, 0), 2);
        let wide = Document::new("甲x");
        assert_eq!(last_char_start(&wide, 4, 0), 3);
        assert_eq!(last_char_start(&wide, 2, 0), 0);
        assert_eq!(last_char_start(&wide, 1, 0), 0);
    }

    #[test]
    fn frozen_at_press_keeps_previous_expansion() {
        let text = "前 **甲** 中 *乙* 后";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let bold_start = text.find("**甲**").unwrap();
        let bold_end = bold_start + "**甲**".len();
        let bold = bold_start..bold_end;

        assert_eq!(frozen_at_press(&md, &doc, Selection::caret(bold_end), true, true), vec![bold.clone()]);
        assert!(frozen_at_press(&md, &doc, Selection::caret(0), true, true).is_empty());
        let prev = Selection {
            anchor: bold_start + 2,
            head: bold_start + 5,
        };
        assert_eq!(frozen_at_press(&md, &doc, prev, true, true), vec![bold]);
    }

    #[test]
    fn frozen_at_press_keeps_heading_prefix_for_all_levels() {
        for level in 1..=6 {
            let hashes = "#".repeat(level);
            let text = format!("{hashes} 安装**步骤**");
            let md = Markdown::parse(&text);
            let doc = Document::new(&text);
            let prefix = md.heading_prefix_range(0, &text).unwrap();
            let bold_start = text.find("**步骤**").unwrap();
            let bold = bold_start..bold_start + "**步骤**".len();
            let caret = Selection::caret(bold_start + 5);

            let frozen = frozen_at_press(&md, &doc, caret, true, true);
            assert!(frozen.contains(&prefix));
            assert!(frozen.contains(&bold));
            assert!(!frozen_at_press(&md, &doc, caret, false, true).contains(&prefix));
            assert!(!frozen_at_press(&md, &doc, caret, true, false).contains(&prefix));

            let selected = Selection {
                anchor: 0,
                head: text.len(),
            };
            assert!(!frozen_at_press(&md, &doc, selected, true, true).contains(&prefix));
        }
    }

    #[test]
    fn frozen_at_press_skips_heading_prefix_off_line() {
        let text = "# 标题\n正文";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let body = Selection::caret(text.find("正文").unwrap());
        assert!(frozen_at_press(&md, &doc, body, true, true).is_empty());
    }

    #[test]
    fn drag_frozen_applies_from_press_until_release() {
        let frozen = vec![0..4, 8..12];
        let pressed = TextDrag::Pressed(point(px(0.), px(0.)));
        assert!(drag_frozen(&TextDrag::Idle, Some(&frozen)).is_none());
        assert_eq!(drag_frozen(&pressed, Some(&frozen)), Some(&frozen[..]));
        assert_eq!(drag_frozen(&TextDrag::Selecting, Some(&frozen)), Some(&frozen[..]));
    }

    #[test]
    fn emoji_click_selection_selects_nothing_and_expands() {
        let text = "前 :smile: 后";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        assert_eq!(md.emojis.len(), 1);
        let smile = md.emojis[0].range.clone();

        let sel = emoji_click_selection(&smile);
        assert_eq!(sel.anchor, smile.start + 1);
        assert_eq!(sel.head, smile.start + 1);
        assert!(sel.range().is_empty());
        assert!(md.emoji_at(sel.head).is_some());
        assert_eq!(revealed_emojis_at(&md, &doc, sel), vec![smile.clone()]);
        assert_eq!(frozen_at_press(&md, &doc, sel, true, true), vec![smile]);
    }

    #[test]
    fn revealed_emojis_at_expands_caret_only_strictly_inside() {
        let text = "嗨 :smile: 走";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let smile = md.emojis[0].range.clone();

        assert!(revealed_emojis_at(&md, &doc, Selection::caret(smile.start)).is_empty());
        assert_eq!(
            revealed_emojis_at(&md, &doc, Selection::caret(smile.start + 1)),
            vec![smile.clone()]
        );
        assert_eq!(
            revealed_emojis_at(&md, &doc, Selection::caret(smile.end - 1)),
            vec![smile.clone()]
        );
        assert!(revealed_emojis_at(&md, &doc, Selection::caret(smile.end)).is_empty());
        assert!(revealed_emojis_at(&md, &doc, Selection::caret(0)).is_empty());
    }

    #[test]
    fn revealed_emojis_at_uses_colon_inclusive_endpoints() {
        let text = "嗨 :smile: 走";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let smile = md.emojis[0].range.clone();

        let full = Selection {
            anchor: smile.start,
            head: smile.end,
        };
        assert_eq!(revealed_emojis_at(&md, &doc, full), vec![smile.clone()]);
        let reversed = Selection {
            anchor: smile.end,
            head: smile.start,
        };
        assert_eq!(revealed_emojis_at(&md, &doc, reversed), vec![smile.clone()]);
        let crosses_opening_colon = Selection {
            anchor: smile.start - 1,
            head: smile.start + 1,
        };
        assert_eq!(
            revealed_emojis_at(&md, &doc, crosses_opening_colon),
            vec![smile.clone()]
        );
        let starts_inside = Selection {
            anchor: smile.start + 3,
            head: smile.end,
        };
        assert_eq!(
            revealed_emojis_at(&md, &doc, starts_inside),
            vec![smile.clone()]
        );
        let ends_on_closing_colon = Selection {
            anchor: 0,
            head: smile.end,
        };
        assert_eq!(
            revealed_emojis_at(&md, &doc, ends_on_closing_colon),
            vec![smile.clone()]
        );
        let ends_before_emoji = Selection {
            anchor: 0,
            head: smile.start,
        };
        assert!(revealed_emojis_at(&md, &doc, ends_before_emoji).is_empty());
        let starts_after_emoji = Selection {
            anchor: smile.end,
            head: smile.end + 1,
        };
        assert!(revealed_emojis_at(&md, &doc, starts_after_emoji).is_empty());
    }

    #[test]
    fn revealed_emojis_at_ignores_fully_covered_middle_emoji() {
        let text = "a :smile: b :heart: c";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        assert_eq!(md.emojis.len(), 2);
        let all = Selection {
            anchor: 0,
            head: text.len(),
        };
        assert!(revealed_emojis_at(&md, &doc, all).is_empty());

        let text = ":joy: a :smile: b :heart:";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        assert_eq!(md.emojis.len(), 3);
        let all = Selection {
            anchor: 0,
            head: text.len(),
        };
        assert_eq!(
            revealed_emojis_at(&md, &doc, all),
            vec![md.emojis[0].range.clone(), md.emojis[2].range.clone()]
        );

        let text = "a :smile:\nb";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let all = Selection {
            anchor: 0,
            head: text.len(),
        };
        assert!(revealed_emojis_at(&md, &doc, all).is_empty());
    }

    #[test]
    fn revealed_emojis_at_handles_document_edge_emoji() {
        let text = ":smile:";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let smile = md.emojis[0].range.clone();

        assert!(revealed_emojis_at(&md, &doc, Selection::caret(0)).is_empty());
        assert_eq!(
            revealed_emojis_at(&md, &doc, Selection::caret(1)),
            vec![smile.clone()]
        );
        assert!(revealed_emojis_at(&md, &doc, Selection::caret(text.len())).is_empty());
        let all = Selection {
            anchor: 0,
            head: text.len(),
        };
        assert_eq!(revealed_emojis_at(&md, &doc, all), vec![smile.clone()]);
        let reversed = Selection {
            anchor: text.len(),
            head: 0,
        };
        assert_eq!(revealed_emojis_at(&md, &doc, reversed), vec![smile]);
    }

    #[test]
    fn frozen_at_press_keeps_revealed_emoji() {
        let text = "前 :smile: 后";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let smile = md.emojis[0].range.clone();

        assert_eq!(
            frozen_at_press(&md, &doc, Selection::caret(smile.start + 1), true, true),
            vec![smile.clone()]
        );
        assert!(frozen_at_press(&md, &doc, Selection::caret(smile.start + 1), false, true).is_empty());
        let full = Selection {
            anchor: smile.start,
            head: smile.end,
        };
        assert!(frozen_at_press(&md, &doc, full, true, true).contains(&smile));
        let all = Selection {
            anchor: 0,
            head: text.len(),
        };
        assert!(frozen_at_press(&md, &doc, all, true, true).is_empty());
        assert!(frozen_at_press(&md, &doc, Selection::caret(0), true, true).is_empty());
    }

    #[test]
    fn frozen_at_press_keeps_inline_and_emoji_together() {
        let text = "**:smile:**";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        assert_eq!(md.emojis.len(), 1);
        let smile = md.emojis[0].range.clone();
        let bold = 0..text.len();

        let frozen = frozen_at_press(&md, &doc, Selection::caret(smile.start + 1), true, true);
        assert!(frozen.contains(&bold));
        assert!(frozen.contains(&smile));
        assert_eq!(frozen.len(), 2);
    }

    #[test]
    fn revealed_rule_spans_stays_revealed_until_caret_and_selection_leave_line() {
        let text = "前文\n\n---\n\n后文";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let rule_start = text.find("---").unwrap();
        let rule_end = rule_start + 3;
        let line = doc.line_at(rule_start);
        let span = rule_start..rule_end;

        // 1. 光标落在该行（含按下/抬起全过程）即稳定保持 `---` 原文可见
        for offset in rule_start..=rule_end {
            assert_eq!(
                revealed_rule_spans(&md, &doc, line, &span, Selection::caret(offset), offset, true),
                vec![rule_start..rule_end + 1]
            );
        }

        // 2. 双击或拖选覆盖该行时仍保持 `---` 原文，不闪烁折叠为横线
        let selected = Selection {
            anchor: rule_start,
            head: rule_end,
        };
        assert_eq!(
            revealed_rule_spans(&md, &doc, line, &span, selected, selected.head, true),
            vec![rule_start..rule_end + 1]
        );
        let cross_line = Selection {
            anchor: 0,
            head: rule_start + 2,
        };
        assert_eq!(
            revealed_rule_spans(&md, &doc, line, &span, cross_line, cross_line.head, true),
            vec![rule_start..rule_end + 1]
        );

        // 3. 光标与选区离开该行，或编辑器失焦时，恢复为横线渲染
        assert!(
            revealed_rule_spans(&md, &doc, line, &span, Selection::caret(0), 0, true).is_empty()
        );
        let after = text.find("后文").unwrap();
        assert!(
            revealed_rule_spans(&md, &doc, line, &span, Selection::caret(after), after, true)
                .is_empty()
        );
        assert!(
            revealed_rule_spans(
                &md,
                &doc,
                line,
                &span,
                Selection::caret(rule_start),
                rule_start,
                false
            )
            .is_empty()
        );
    }

    #[test]
    fn shape_key_differs_across_themes() {
        let light = ShapeKey {
            revision: 1,
            generation: 0,
            parsed_revision: 1,
            parsed_generation: 0,
            width: 728.0_f32.to_bits(),
            text_scale_bits: 1.0_f32.to_bits(),
            end: 16,
            row_hash: 0,
            source: false,
            in_code: false,
            segmented: false,
            composing: false,
            dark: theme::light().dark,
        };
        let dark = ShapeKey {
            dark: theme::dark().dark,
            ..light
        };
        assert_ne!(light, dark);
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
    fn shape_key_and_details_toggle_splice_stay_local() {
        use std::collections::BTreeSet;
        use pumice_core::{BlockMetrics, BlockTree, Markdown};

        let a = super::ShapeKey {
            revision: 1,
            generation: 2,
            parsed_revision: 1,
            parsed_generation: 2,
            width: 800.0f32.to_bits(),
            text_scale_bits: 1.0f32.to_bits(),
            end: 42,
            row_hash: 0x1234,
            source: false,
            in_code: false,
            segmented: false,
            composing: false,
            dark: false,
        };
        let mut b = a;
        assert_eq!(a, b);
        b.row_hash = 0x5678;
        assert_ne!(a, b);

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
        use pumice_core::{BlockTree, Markdown};

        // 空列表与源码模式边界
        let empty = super::HeightTable::from_estimates(super::build_est_heights_live(&[]));
        assert_eq!(empty.offsets(), &[0.0]);
        let empty_mapped = empty.list_offset_for_y(100.0);
        assert_eq!(empty_mapped.item_ix, 0);
        assert_eq!(empty_mapped.offset_in_item, px(0.));
        let src_table = super::HeightTable::from_estimates(super::build_est_heights_source(5));
        assert_eq!(src_table.len(), 5);
        assert_eq!(src_table.offsets()[0], 0.0);
        assert!(src_table.total_height() > 120.0);

        // Live 模式包含标题、段落、代码块与表格
        let md_src = "# 标题\n\n第一段\n\n```rust\nfn main() {}\n```\n\n| A | B |\n| - | - |\n| 1 | 2 |\n";
        let md = Markdown::parse(md_src);
        let tree = BlockTree::build(md_src, &md);
        let mut table =
            super::HeightTable::from_estimates(super::build_est_heights_live(&tree.items));
        let offsets = table.offsets().to_vec();
        assert_eq!(offsets.len(), tree.items.len() + 1);
        for w in offsets.windows(2) {
            assert!(w[1] >= w[0]);
        }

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
        assert_eq!(end_mapped.item_ix, tree.items.len() - 1);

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
        for w in table.offsets().windows(2) {
            assert!(w[1] >= w[0]);
        }

        // 估算更新仅作用于未测量条目，invalidate 后重新计入待测队列
        assert!(table.update_estimates(&[(0, 120.0), (2, 999.0)]));
        assert_eq!(table.height(0), Some(120.0));
        assert_eq!(table.height(2), Some(320.0));
        table.invalidate(2, Some(480.0));
        assert!(!table.is_measured(2));
        assert_eq!(table.height(2), Some(480.0));
        let batch = table.next_unmeasured_batch(2, 4);
        assert_eq!(batch.first().copied(), Some(2));
    }

    #[test]
    fn scrollbar_drag_snapshot_stays_invariant_while_height_table_refines() {
        use gpui::{point, px};

        let mut table = super::HeightTable::from_estimates(vec![30.0, 30.0, 30.0, 30.0]);
        let viewport_h = 60.0;
        let max_scroll = (table.total_height() - viewport_h).max(0.0);
        let m = super::compute_scrollbar_metrics(viewport_h, max_scroll, 0.0, 120.0).unwrap();
        let drag = super::ScrollbarDrag {
            start_mouse_y: point(px(0.), px(10.)).y,
            start_scroll_y: m.scroll_y,
            track_height: m.track_height,
            thumb_height: m.thumb_height,
            locked_max_scroll: m.max_scroll,
            locked_offsets: table.offsets().to_vec(),
            current_scroll_y: m.scroll_y,
        };

        // 拖拽途中底层高度表发现第 1 块实际高达 500px，但锁定映射保持恒定不跳变
        assert!(table.set_measured_batch(&[(1, 500.0)]));
        let travel = (drag.track_height - drag.thumb_height).max(1.0);
        let mid_y = (drag.start_scroll_y + (travel * 0.5) * (drag.locked_max_scroll / travel))
            .clamp(0.0, drag.locked_max_scroll);
        let mapped = super::list_offset_for_y(&drag.locked_offsets, mid_y);
        assert_eq!(mapped.item_ix, 1);
        assert!((f32::from(mapped.offset_in_item) - 0.0).abs() < 0.01);

        // 松开后基于更新后的 HeightTable 向上回滚不会归零到 item 0
        let scroll_at_item2 = super::top_aligned(2);
        let y_at_item2 = table.scroll_y_for(scroll_at_item2);
        let up_target = table.list_offset_for_y((y_at_item2 - 100.0).max(0.0));
        assert_eq!(up_target.item_ix, 1);
        assert!((f32::from(up_target.offset_in_item) - 400.0).abs() < 0.01);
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
    fn prebuilt_outline_target_maps_to_top_aligned_item_without_touching_selection() {
        use gpui::{ListAlignment, ListState, px};
        use pumice_core::{MarkdownOptions, Selection};

        let src = "# 标题一\n\n第一段\n\n## 标题二\n\n第二段\n";
        let prebuilt = super::PrebuiltDocument::build(src, MarkdownOptions::default());
        let heading2 = prebuilt.outline[1].start;
        let caret = src.find("第一段").unwrap();
        let selection = Selection {
            anchor: caret,
            head: caret + 3,
        };
        let target_item = prebuilt.block_tree.item_for_offset(heading2);
        let list = ListState::new(prebuilt.block_tree.items.len(), ListAlignment::Top, px(200.));
        list.scroll_to(top_aligned(target_item));
        assert_eq!(list.logical_scroll_top().item_ix, target_item);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(0.));
        assert_eq!(selection, Selection { anchor: caret, head: caret + 3 });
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

        // 若视口顶部所在行本身被删除合并到前一行，则对齐到新光标所在行
        let deleted = super::spliced_top_scroll(&(3..5), prev_scroll, true, 3, 3).unwrap();
        assert_eq!(deleted.item_ix, 3);
        assert_eq!(deleted.offset_in_item, px(0.));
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
        assert!(super::is_single_empty_code_block(&doc_c, &md_c.code_blocks[0]));
        assert_eq!(super::code_block_body_lines(&doc_c, &md_c.code_blocks[0]), (1, 1));

        // 单空行块 ` ```\n\n``` `：单行空块，body lines = (1, 1)。
        let single = "```java\n\n```";
        let doc_s = Document::new(single);
        let md_s = Markdown::parse(single);
        assert!(super::is_single_empty_code_block(&doc_s, &md_s.code_blocks[0]));
        assert_eq!(super::code_block_body_lines(&doc_s, &md_s.code_blocks[0]), (1, 1));

        // 多行空块 ` ```\n\n\n``` `：非单行空块，body lines = (1, 2)。
        let multi = "```java\n\n\n```";
        let doc_m = Document::new(multi);
        let md_m = Markdown::parse(multi);
        assert!(!super::is_single_empty_code_block(&doc_m, &md_m.code_blocks[0]));
        assert_eq!(super::code_block_body_lines(&doc_m, &md_m.code_blocks[0]), (1, 2));

        // 含首末空行的代码块：body lines 完整覆盖首空行与末空行。
        let edged = "```java\n\nqwe\n\n```";
        let doc_e = Document::new(edged);
        let md_e = Markdown::parse(edged);
        assert!(!super::is_single_empty_code_block(&doc_e, &md_e.code_blocks[0]));
        assert_eq!(super::code_block_body_lines(&doc_e, &md_e.code_blocks[0]), (1, 3));
    }
}
