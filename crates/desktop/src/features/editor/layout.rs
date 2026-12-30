//! 编辑器排版几何参数、跨模式滚动锚定、段落折叠间距与宽度感知块高估算（复用 core 块度量常量）。

use std::collections::BTreeSet;

use pumice_core::{
    BlockKind, CodeBlock, Document, HtmlBlock, IMAGE_DIM_MAX_PX, IMAGE_DIM_MIN_PX, IMAGE_ZOOM_MAX,
    IMAGE_ZOOM_MIN, Markdown, MathKind, MathSpan, Picture, PictureSizing, Style as MarkdownStyle,
    TopBlock,
    blocks::{BlockMetrics, TopBlockKind, margins_for},
};

use crate::ui::theme::{EditorScale, metrics};

#[cfg(test)]
pub use pumice_core::blocks::PARAGRAPH_GAP;

/// 块级自然长图与块级 SVG 最大展示高度（对标 Typora 长图阅读体验，同时防止异常值撑爆视口）。
pub const PICTURE_BLOCK_MAX_H: f32 = 3200.;
/// Markdown 表格内图片最大展示高度（保持表格行紧凑）。
pub const PICTURE_TABLE_MAX_H: f32 = 520.;
/// 行内图片最大展示高度。
pub const PICTURE_INLINE_H: f32 = 48.;
/// 显式 width/height/zoom 相对图片自然尺寸允许的最大放大倍率。
pub const PICTURE_MAX_UPSCALE: f32 = 4.0;
/// 兼容别名，统一指向块级图片上限。
pub const PICTURE_MAX_H: f32 = PICTURE_BLOCK_MAX_H;
pub const LIVE_BOTTOM_PAD: f32 = 100.;
pub const SOURCE_BOTTOM_PAD: f32 = 64.;

const SOURCE_GUTTER_MIN: f32 = 30.;
const SOURCE_GUTTER_DIGIT: f32 = 6.9;
/// 实时模式行号右缘到正文列左缘的净距基准（大于顶层代码块 `CODE_PAD_OUTER = 10px` 的外扩量）。
pub const LIVE_GUTTER_PAD_RIGHT: f32 = 16.;
const PICTURE_FALLBACK_W: f32 = 640.;
const TABLE_PICTURE_FALLBACK_W: f32 = 200.;
const PICTURE_FALLBACK_RATIO: f32 = 0.625;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    Live,
    Source,
}

impl RenderMode {
    pub fn is_source(self) -> bool {
        matches!(self, Self::Source)
    }

    pub fn show_markers(self) -> bool {
        matches!(self, Self::Live)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spacing {
    pub before: f32,
    pub after: f32,
}

/// 切换显示模式或展开块时平移虚拟列表滚动偏移，尽量保持屏幕顶部文本稳定。
pub fn shift_scroll(
    item_ix: usize,
    offset: f32,
    delta: f32,
    row_height: &dyn Fn(usize) -> Option<f32>,
) -> (usize, f32) {
    let mut ix = item_ix;
    let mut off = offset + delta;
    while off < 0. && ix > 0 {
        ix -= 1;
        off += row_height(ix).unwrap_or(28.);
    }
    if off < 0. {
        off = 0.;
    } else {
        while let Some(h) = row_height(ix) {
            if h <= 0. || off < h {
                break;
            }
            off -= h;
            ix += 1;
        }
    }
    (ix, off)
}

/// 源码行号槽宽度（随文档总行数动态扩展，保证右对齐不挤压正文）。
pub fn source_gutter_width(lines: usize) -> f32 {
    let digits = (lines.max(1) as f32).log10().floor() + 1.;
    (digits * SOURCE_GUTTER_DIGIT + 16.).max(SOURCE_GUTTER_MIN)
}

/// 实时模式物理行号槽宽度（至少两位、随总行数与文本缩放自适应扩展，并预留大于代码块外扩的安全净距）。
pub fn live_gutter_width(lines: usize, scale: EditorScale) -> f32 {
    let ts = scale.text_scale.max(0.5);
    let digits = ((lines.max(1).ilog10() + 1).max(2)) as f32;
    ((digits * SOURCE_GUTTER_DIGIT + 6.0 + LIVE_GUTTER_PAD_RIGHT) * ts)
        .ceil()
        .max((36.0 * ts).ceil())
}

/// 实时模式行号槽右侧净距（随文本缩放）。
#[inline]
pub fn live_gutter_pad_right(scale: EditorScale) -> f32 {
    LIVE_GUTTER_PAD_RIGHT * scale.text_scale.max(0.5)
}

/// 代码/公式源码卡片的行号槽宽度（至少两位，与代码卡片保持一致）。
pub fn code_gutter_width(total_lines: usize) -> f32 {
    let digits = ((total_lines.max(1).ilog10() + 1).max(2)) as f32;
    digits * 8. + metrics::CODE_GUTTER_PAD + 10.
}

/// 列表标记槽（无序圆点/方点、有序数字、任务复选框）的统一几何度量，
/// 作为 `render_list_bullet`、`render_task_checkbox` 与块级列表槽安全边界的单一事实来源。
/// 约定：正文内容列左缘为 `x = 0`，所有列表标记视觉与点击热区严格位于负半轴 `x < 0`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListGutterMetrics {
    pub slot_w: f32,
    pub bullet_gap: f32,
    pub checkbox_box: f32,
    pub checkbox_hit: f32,
    pub checkbox_left_offset: f32,
}

impl ListGutterMetrics {
    pub fn for_scale(scale: EditorScale) -> Self {
        let ts = scale.text_scale;
        let slot_w = scale.list_slot_w();
        let checkbox_box = 15.0 * ts;
        let checkbox_hit = 22.0 * ts;
        let checkbox_left_offset = -((slot_w + checkbox_hit) * 0.5).max(checkbox_hit + 2.0 * ts);
        Self {
            slot_w,
            bullet_gap: 10.0 * ts,
            checkbox_box,
            checkbox_hit,
            checkbox_left_offset,
        }
    }

    /// 有序列表数字与正文起点 `x = 0` 之间的安全净距。
    #[inline]
    pub fn ordered_gap(self, font_size: f32) -> f32 {
        font_size * 0.4
    }

    /// 无序列表圆点/空心圆/方点的最右视觉边界（严格 `< 0`）。
    #[cfg(test)]
    #[inline]
    pub fn bullet_right_edge(self) -> f32 {
        -self.bullet_gap
    }

    /// 有序列表数字的最右视觉边界（严格 `< 0`）。
    #[cfg(test)]
    #[inline]
    pub fn ordered_right_edge(self, font_size: f32) -> f32 {
        -self.ordered_gap(font_size)
    }

    /// 任务列表复选框边框的最右视觉边界（严格 `< 0`）。
    #[cfg(test)]
    #[inline]
    pub fn checkbox_visual_right_edge(self) -> f32 {
        let center = self.checkbox_left_offset + self.checkbox_hit * 0.5;
        center + self.checkbox_box * 0.5
    }

    /// 任务列表复选框可点击热区的最右边界（严格 `< 0`）。
    #[cfg(test)]
    #[inline]
    pub fn checkbox_hit_right_edge(self) -> f32 {
        self.checkbox_left_offset + self.checkbox_hit
    }
}

/// 统一计算列表内容槽的 `(左侧缩进宽, 剩余内容安全列宽)`，确保深层嵌套时内容列不塌缩。
pub fn list_slot_widths(width: f32, delta_depth: usize, scale: EditorScale) -> (f32, f32) {
    if delta_depth == 0 {
        return (0.0, width.max(1.0));
    }
    let indent = (delta_depth as f32 * scale.list_indent()).min((width - 80.0).max(0.0));
    let content_width = (width - indent).max(80.0);
    (indent, content_width)
}

/// 根据图片原始尺寸与容器可用宽度计算显示盒像素宽高。
#[cfg(test)]
pub fn picture_box(
    size: Option<(u32, u32)>,
    max_w: f32,
    max_h: f32,
    inline: bool,
) -> (f32, f32) {
    picture_box_sized(size, PictureSizing::default(), max_w, max_h, inline, 1.0)
}

/// 统一使用 `f64` 计算安全图片展示框：
/// - 清洗非法/非有限/越界属性，消除 `INF -> NaN`；
/// - 存在显式 `width`/`height`/`zoom` 且已知自然尺寸时，叠加 4x 最大放大保护；
/// - 无显式属性的自然长图按原比例在 `max_w` × `max_h` 内完整展开。
fn compute_picture_box_f64(
    size: Option<(u32, u32)>,
    sizing: PictureSizing,
    max_w: f32,
    min_w_bound: f64,
    max_h: f64,
    fallback_w: f64,
    zoom_scale: f64,
) -> (f32, f32) {
    let max_w = if max_w.is_finite() {
        f64::from(max_w).max(min_w_bound)
    } else {
        640.0_f64.max(min_w_bound)
    };
    let max_h = if max_h.is_finite() {
        max_h.max(16.0)
    } else {
        f64::from(PICTURE_BLOCK_MAX_H)
    };

    let dim_min = f64::from(IMAGE_DIM_MIN_PX);
    let dim_max = f64::from(IMAGE_DIM_MAX_PX);
    let req_w = sizing
        .width
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| f64::from(v).clamp(dim_min, dim_max));
    let req_h = sizing
        .height
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| f64::from(v).clamp(dim_min, dim_max));
    let req_zoom = sizing
        .zoom
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| f64::from(v).clamp(f64::from(IMAGE_ZOOM_MIN), f64::from(IMAGE_ZOOM_MAX)));
    let has_explicit = req_w.is_some() || req_h.is_some() || req_zoom.is_some();

    let nat = size
        .filter(|&(nw, nh)| nw > 0 && nh > 0)
        .map(|(nw, nh)| (f64::from(nw), f64::from(nh)));
    let ratio = nat.map(|(nw, nh)| nh / nw);
    let fallback_ratio = f64::from(PICTURE_FALLBACK_RATIO);

    let (mut w, mut h) = match (req_w, req_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, w * ratio.unwrap_or(fallback_ratio)),
        (None, Some(h)) => (h / ratio.unwrap_or(fallback_ratio), h),
        (None, None) => match nat {
            Some((nw, nh)) => (nw, nh),
            None => (fallback_w, fallback_w * fallback_ratio),
        },
    };

    if let Some(zoom) = req_zoom {
        w *= zoom;
        h *= zoom;
    }

    if has_explicit
        && let Some((nw, nh)) = nat
    {
        let cap_w = nw * f64::from(PICTURE_MAX_UPSCALE);
        let cap_h = nh * f64::from(PICTURE_MAX_UPSCALE);
        if req_w.is_some() && req_h.is_some() {
            w = w.min(cap_w);
            h = h.min(cap_h);
        } else {
            let down = (cap_w / w.max(1.0)).min(cap_h / h.max(1.0)).min(1.0);
            w *= down;
            h *= down;
        }
    }

    w *= zoom_scale;
    h *= zoom_scale;

    if w > max_w {
        let scale = max_w / w;
        w *= scale;
        h *= scale;
    }
    if h > max_h {
        let scale = max_h / h;
        w *= scale;
        h *= scale;
    }

    let min_out_w = 16.0_f64.min(max_w);
    let min_out_h = 16.0_f64.min(max_h);
    let out_w = if w.is_finite() {
        w.clamp(min_out_w, max_w)
    } else {
        min_out_w
    };
    let out_h = if h.is_finite() {
        h.clamp(min_out_h, max_h)
    } else {
        min_out_h
    };
    (out_w as f32, out_h as f32)
}

/// 结合 HTML `<img>` 缩放属性（`zoom` / `width` / `height`）与编辑器 `zoom_scale` 计算显示盒像素宽高。
pub fn picture_box_sized(
    size: Option<(u32, u32)>,
    sizing: PictureSizing,
    max_w: f32,
    max_h: f32,
    inline: bool,
    zoom_scale: f32,
) -> (f32, f32) {
    let zoom = if zoom_scale.is_finite() {
        f64::from(zoom_scale).max(0.25)
    } else {
        1.0
    };
    let safe_max_w = if max_w.is_finite() {
        f64::from(max_w).max(64.0)
    } else {
        640.0
    };
    let safe_max_h = if inline {
        f64::from(PICTURE_INLINE_H) * zoom
    } else {
        let base_h = if max_h.is_finite() && max_h > 0.0 {
            f64::from(max_h)
        } else {
            f64::from(PICTURE_BLOCK_MAX_H)
        };
        (base_h * zoom).max(64.0)
    };
    let fallback_w = if inline {
        f64::from(PICTURE_INLINE_H) / f64::from(PICTURE_FALLBACK_RATIO)
    } else {
        safe_max_w.min(f64::from(PICTURE_FALLBACK_W))
    };
    compute_picture_box_f64(size, sizing, max_w, 64.0, safe_max_h, fallback_w, zoom)
}

/// 表格单元格图片尺寸计算：对标 Typora（无 48px 行内限高，宽不超过列宽，最大高度 `PICTURE_TABLE_MAX_H`），
/// 未探测到尺寸时采用紧凑占位框（`TABLE_PICTURE_FALLBACK_W` × 16:10）。
pub fn table_picture_box_sized(
    size: Option<(u32, u32)>,
    sizing: PictureSizing,
    max_w: f32,
    zoom_scale: f32,
) -> (f32, f32) {
    let zoom = if zoom_scale.is_finite() {
        f64::from(zoom_scale).max(0.25)
    } else {
        1.0
    };
    let safe_max_w = if max_w.is_finite() {
        f64::from(max_w).max(16.0)
    } else {
        f64::from(TABLE_PICTURE_FALLBACK_W)
    };
    let safe_max_h = (f64::from(PICTURE_TABLE_MAX_H) * zoom).max(64.0);
    let fallback_w = safe_max_w.min(f64::from(TABLE_PICTURE_FALLBACK_W));
    compute_picture_box_f64(size, sizing, max_w, 16.0, safe_max_h, fallback_w, zoom)
}

/// 复用 `pumice_core::blocks::margins_for` 查询块级前后外边距（使用自定义块度量）。
pub fn block_spacing_with(kind: BlockKind, metrics: &BlockMetrics) -> Spacing {
    let top_kind = match kind {
        BlockKind::FrontMatter => TopBlockKind::FrontMatter,
        BlockKind::Heading(level) => TopBlockKind::Heading(level),
        BlockKind::Rule => TopBlockKind::Rule,
        BlockKind::List { ordered } => TopBlockKind::ListItem { ordered },
        BlockKind::ListItem { ordered } => TopBlockKind::ListItem { ordered },
        BlockKind::Code => TopBlockKind::Code,
        BlockKind::Math => TopBlockKind::Math,
        BlockKind::Html => TopBlockKind::Html,
        BlockKind::Table => TopBlockKind::Table,
        BlockKind::Quote => TopBlockKind::Quote,
        BlockKind::FootnoteDef => TopBlockKind::FootnoteDef,
        BlockKind::LinkDef => TopBlockKind::LinkDef,
        BlockKind::Paragraph => TopBlockKind::Paragraph,
    };
    let (before, after) = match top_kind {
        // 桌面端 GFM 表格保留与代码块相当的上下留白，其余统一走 core `margins_for`。
        TopBlockKind::Table => (metrics.code, metrics.code),
        other => margins_for(other, metrics),
    };
    Spacing { before, after }
}

pub fn is_blank_line(doc: &Document, line: usize) -> bool {
    doc.is_blank_line(line)
}

fn is_hidden_code_fence(doc: &Document, syntax: &Markdown, line: usize) -> bool {
    if syntax.code_blocks.is_empty() {
        return false;
    }
    let start = doc.line_start(line);
    let probe = doc.line_end(line).saturating_sub(1).max(start);
    syntax
        .code_block_at(start)
        .or_else(|| syntax.code_block_at(probe))
        .is_some_and(|block| super::state::is_hidden_fence_line(doc, block, line))
}

fn is_hidden_table_continuation_with(
    syntax: &Markdown,
    doc: &Document,
    line: usize,
    source_tables: Option<&std::collections::HashSet<usize>>,
    inline_math: bool,
) -> bool {
    if syntax.tables.is_empty() {
        return false;
    }
    let Some(table) = syntax.table_continuation_at(doc.line_start(line)) else {
        return false;
    };
    if source_tables.is_some_and(|st| st.contains(&table.start)) {
        return false;
    }
    if table.end > doc.len() {
        return false;
    }
    pumice_core::Table::parse_with(&doc.slice(table.clone()), inline_math).is_some()
}

fn is_hidden_math_fence(doc: &Document, syntax: &Markdown, line: usize) -> bool {
    if syntax.math.is_empty() {
        return false;
    }
    let start = doc.line_start(line);
    let end = doc.line_end(line);
    syntax
        .math_overlapping(start, end)
        .is_some_and(|formula| {
            formula.kind == MathKind::Display
                && super::state::is_hidden_math_fence_line(doc, formula, line)
        })
}

fn is_in_front_matter(doc: &Document, syntax: &Markdown, line: usize) -> bool {
    syntax
        .front_matter
        .as_ref()
        .is_some_and(|block| block.contains(&doc.line_start(line)))
}

/// 判断该行是否处于原样保留空行的源码块（代码块、块级公式、HTML 块）内部。
pub(super) fn is_in_verbatim_block(doc: &Document, syntax: &Markdown, line: usize) -> bool {
    let start = doc.line_start(line);
    let end = doc.line_end(line);
    let probe = end.saturating_sub(1).max(start);
    if !syntax.code_blocks.is_empty()
        && syntax
            .code_block_at(start)
            .or_else(|| syntax.code_block_at(probe))
            .is_some()
    {
        return true;
    }
    if !syntax.math.is_empty()
        && syntax
            .math_overlapping(start, end)
            .is_some_and(|formula| formula.kind == MathKind::Display)
    {
        return true;
    }
    if !syntax.html_blocks.is_empty()
        && syntax
            .html_block_at(start)
            .or_else(|| syntax.html_block_at(probe))
            .is_some()
    {
        return true;
    }
    false
}

pub(super) fn is_hidden_front_matter_fence(
    doc: &Document,
    syntax: &Markdown,
    line: usize,
) -> bool {
    if syntax.front_matter.is_none() || !syntax.front_matter_fence(doc.line_start(line)) {
        return false;
    }
    match syntax.front_matter_body() {
        Some(body) if !body.is_empty() => true,
        _ => line == 0,
    }
}

fn is_hidden_quote_separator_line(doc: &Document, syntax: &Markdown, line: usize) -> bool {
    if syntax.quotes.is_empty() {
        return false;
    }
    let ls = doc.line_start(line);
    let le = doc.line_end(line);
    let raw = doc.slice(ls..le);
    if !pumice_core::list::is_pure_quote_blank_line(&raw) {
        return false;
    }
    let depth = pumice_core::list::quote_depth_of(&raw);
    if depth == 0 {
        return false;
    }
    // `blocks_at_line` 由内向外返回，按引用深度定位对应的完整 Quote 块边界（不受 QuoteChunk 切片影响）。
    let quotes: Vec<_> = syntax
        .blocks_at_line(line)
        .filter(|b| b.kind == BlockKind::Quote)
        .collect();
    let Some(quote) = quotes.len().checked_sub(depth).and_then(|i| quotes.get(i)) else {
        return false;
    };
    let quote_first = quote.first_line;
    let quote_end = quote.last_line + 1;
    pumice_core::list::is_live_hidden_quote_separator_line(
        |l| {
            let s = doc.line_start(l);
            let e = doc.line_end(l);
            let r = doc.slice(s..e);
            pumice_core::list::is_pure_quote_blank_line(&r)
                && pumice_core::list::quote_depth_of(&r) == depth
        },
        line,
        quote_first,
        quote_end,
    )
}

pub fn is_live_hidden_line(syntax: Option<&Markdown>, doc: &Document, line: usize) -> bool {
    is_live_hidden_line_with(syntax, doc, line, None, false)
}

/// 结合表格源码切换集与行内公式开关判定实时模式下某行是否应隐藏：
/// 处于源码态或无法解析为网格的表格绝不隐藏续行，杜绝吞行。
pub fn is_live_hidden_line_with(
    syntax: Option<&Markdown>,
    doc: &Document,
    line: usize,
    source_tables: Option<&std::collections::HashSet<usize>>,
    inline_math: bool,
) -> bool {
    let Some(syntax) = syntax else {
        return false;
    };
    if syntax.front_matter.is_some() && is_hidden_front_matter_fence(doc, syntax, line) {
        return true;
    }
    if !syntax.code_blocks.is_empty() && is_hidden_code_fence(doc, syntax, line) {
        return true;
    }
    if !syntax.math.is_empty() && is_hidden_math_fence(doc, syntax, line) {
        return true;
    }
    if !syntax.tables.is_empty()
        && is_hidden_table_continuation_with(syntax, doc, line, source_tables, inline_math)
    {
        return true;
    }
    if syntax.has_setext_lines() && syntax.setext_underline(doc.line_start(line)) {
        return true;
    }
    if is_in_front_matter(doc, syntax, line) || is_in_verbatim_block(doc, syntax, line) {
        return false;
    }
    // 与 `BlockTree` 严格共用 core 单一事实来源，消除顶层空行与引用分隔行隐藏/可见分歧。
    pumice_core::blocks::is_live_separator_blank_line(
        |l| doc.is_blank_line(l),
        line,
        doc.line_count(),
    ) || is_hidden_quote_separator_line(doc, syntax, line)
}

fn prev_visible_line(syntax: Option<&Markdown>, doc: &Document, mut line: usize) -> Option<usize> {
    while line > 0 {
        line -= 1;
        if !is_live_hidden_line(syntax, doc, line) {
            return Some(line);
        }
    }
    None
}

/// 计算实时预览模式下当前可见行与上一个可见块之间的 CSS 式折叠段距（使用缩放后块度量）。
pub fn collapsed_gap_before_with(
    syntax: Option<&Markdown>,
    doc: &Document,
    line: usize,
    metrics: &BlockMetrics,
) -> f32 {
    if is_live_hidden_line(syntax, doc, line) {
        return 0.;
    }
    let Some(prev) = prev_visible_line(syntax, doc, line) else {
        return 0.;
    };
    if is_blank_line(doc, line) || is_blank_line(doc, prev) {
        return 0.;
    }
    let Some(syntax) = syntax else {
        return metrics.paragraph;
    };
    let prev_after = block_spacing_with(
        syntax
            .block_at(doc.line_start(prev))
            .map_or(BlockKind::Paragraph, |b| b.kind),
        metrics,
    )
    .after;
    let curr_before = block_spacing_with(
        syntax
            .block_at(doc.line_start(line))
            .map_or(BlockKind::Paragraph, |b| b.kind),
        metrics,
    )
    .before;
    prev_after.max(curr_before)
}

/// 计算实时预览模式下当前可见行与上一个可见块之间的 CSS 式折叠段距。
#[cfg(test)]
pub fn collapsed_gap_before(syntax: Option<&Markdown>, doc: &Document, line: usize) -> f32 {
    collapsed_gap_before_with(syntax, doc, line, &BlockMetrics::default())
}

/// 根据文本字符近似宽度与可用列宽估算自动换行后的视觉行数。
pub fn estimate_wrapped_lines(text: &str, text_width: f32, font_size: f32, mono: bool) -> f32 {
    if text.is_empty() {
        return 1.0;
    }
    let avail = text_width.max(32.0);
    if (text.len() as f32) * (font_size * 0.60) <= avail {
        return 1.0;
    }
    let mut px_sum = 0.0f32;
    for ch in text.chars() {
        px_sum += if ch >= '\u{2E80}' {
            font_size
        } else if mono {
            font_size * 0.60
        } else if ch.is_ascii_whitespace() {
            font_size * 0.35
        } else {
            font_size * 0.56
        };
    }
    (px_sum / avail).ceil().max(1.0)
}

/// 零堆分配估算 Rope 字节区间自动换行后的视觉行数。
pub fn estimate_wrapped_lines_in_range(
    doc: &Document,
    range: std::ops::Range<usize>,
    text_width: f32,
    font_size: f32,
    mono: bool,
) -> f32 {
    let byte_len = range.end.saturating_sub(range.start);
    if byte_len == 0 {
        return 1.0;
    }
    let avail = text_width.max(32.0);
    if (byte_len as f32) * (font_size * 0.60) <= avail {
        return 1.0;
    }
    let mut px_sum = 0.0f32;
    for chunk in doc.chunks_in(range) {
        if chunk.is_ascii() {
            if mono {
                px_sum += chunk.len() as f32 * (font_size * 0.60);
            } else {
                let ws = chunk.bytes().filter(|b| b.is_ascii_whitespace()).count();
                let non_ws = chunk.len() - ws;
                px_sum += ws as f32 * (font_size * 0.35) + non_ws as f32 * (font_size * 0.56);
            }
        } else {
            for ch in chunk.chars() {
                px_sum += if ch >= '\u{2E80}' {
                    font_size
                } else if mono {
                    font_size * 0.60
                } else if ch.is_ascii_whitespace() {
                    font_size * 0.35
                } else {
                    font_size * 0.56
                };
            }
        }
    }
    (px_sum / avail).ceil().max(1.0)
}

/// 在实时模式下结合正文列宽、已知图片尺寸与已缓存图表尺寸估算单个顶层块的像素高度。
#[allow(clippy::too_many_arguments)]
pub fn estimate_live_block_height(
    block: &TopBlock,
    index: usize,
    total_items: usize,
    doc: &Document,
    syntax: Option<&Markdown>,
    content_width: f32,
    scale: EditorScale,
    open_details: &BTreeSet<usize>,
    picture_height: &dyn Fn(&Picture, f32) -> f32,
    diagram_height: &dyn Fn(&CodeBlock, f32) -> Option<f32>,
    math_height: &dyn Fn(&MathSpan, f32) -> Option<f32>,
    html_height: &dyn Fn(&HtmlBlock, f32) -> Option<f32>,
) -> f32 {
    let body_size = scale.body_size();
    let body_line = scale.body_line();
    let code_font = scale.code_font_size();
    let code_line = scale.code_line_height();
    let list_indent = scale.list_indent();

    let top_pad = if index == 0 { metrics::DOC_PAD_TOP } else { 0.0 };
    let bottom_pad = if index + 1 == total_items {
        LIVE_BOTTOM_PAD
    } else {
        0.0
    };
    if block.kind == TopBlockKind::DetailsFooter {
        return top_pad + bottom_pad;
    }
    let block_list_depth = syntax
        .filter(|s| !s.items.is_empty())
        .map_or(0, |s| {
            let ls = doc.line_start(block.first_line);
            let le = doc.line_end(block.first_line);
            let probe_end = le.saturating_sub(1).max(ls);
            if s.item_depth(ls) == 0 && s.item_depth(probe_end) == 0 {
                return 0;
            }
            let lt = doc.slice(ls..le);
            s.item_depth_on_line(ls, &lt)
        });
    let (_, slot_width) = list_slot_widths(content_width, block_list_depth, scale);
    let body = match block.kind {
        TopBlockKind::DetailsHeader => body_line,
        TopBlockKind::Details if !open_details.contains(&block.range.start) => body_line,
        TopBlockKind::Rule => body_line,
        TopBlockKind::Math => {
            if let Some(formula) = syntax.and_then(|s| {
                s.math.iter().find(|formula| {
                    formula.kind == MathKind::Display && formula.range.start == block.range.start
                })
            }) && let Some(card_h) = math_height(formula, slot_width)
            {
                return top_pad + block.gap_before + card_h + bottom_pad;
            }
            body_line * 1.5
        }
        TopBlockKind::Html => {
            if let Some(html_block) = syntax.and_then(|s| s.html_block_at(block.range.start))
                && let Some(card_h) = html_height(html_block, slot_width)
            {
                return top_pad + block.gap_before + card_h + bottom_pad;
            }
            body_line * 2.0
        }
        TopBlockKind::Toc => {
            if let Some(s) = syntax
                && !s.headings.is_empty()
            {
                let mut lines = 0.0f32;
                for h in &s.headings {
                    let indent = (h.level.saturating_sub(1) as f32) * 2.0 * scale.body_size();
                    let avail_w = (content_width - 32.0 - indent).max(1.0);
                    let end = h
                        .underline
                        .as_ref()
                        .map_or(h.range.end, |u| u.start)
                        .min(doc.len());
                    let start = h.range.start.min(end);
                    lines += estimate_wrapped_lines_in_range(
                        doc,
                        start..end,
                        avail_w,
                        scale.body_size(),
                        false,
                    );
                }
                20.0 + lines.max(1.0) * body_line
            } else {
                20.0 + body_line
            }
        }
        TopBlockKind::FrontMatter => {
            let fm_font = 13.6 * scale.text_scale;
            let fm_line = 13.6 * 1.45 * scale.text_scale;
            let fm_pad = 16.0 * scale.text_scale;
            let fm_w = (content_width - fm_pad * 2.0).max(1.0);
            let mut visual_lines = 0.0f32;
            for line in block.first_line..=block.last_line {
                if is_live_hidden_line(syntax, doc, line) {
                    continue;
                }
                let line_start = doc.line_start(line);
                let line_end = doc.line_end(line);
                visual_lines += estimate_wrapped_lines_in_range(
                    doc,
                    line_start..line_end,
                    fm_w,
                    fm_font,
                    true,
                );
            }
            visual_lines.max(1.0) * fm_line + fm_pad * 2.0
        }
        TopBlockKind::Table => {
            let lines = (block.last_line.saturating_sub(block.first_line) + 1).saturating_sub(1);
            let row_h = scale.grid_row_line_h() + scale.cell_pad_y() * 2.0;
            lines.max(1) as f32 * row_h + 16.0
        }
        TopBlockKind::TableChunk {
            first,
            last,
            row_start,
            row_end,
        } => {
            let rows = row_end.saturating_sub(row_start).max(1);
            let row_h = scale.grid_row_line_h() + scale.cell_pad_y() * 2.0;
            let border = f32::from(first) + f32::from(last);
            rows as f32 * row_h + border
        }
        TopBlockKind::Code | TopBlockKind::CodeChunk { .. } => {
            if let Some(code_block) = syntax.and_then(|s| {
                s.code_block_at(block.range.start)
                    .or_else(|| s.code_block_at(doc.line_end(block.first_line)))
            }) && let Some(card_h) = diagram_height(code_block, slot_width)
            {
                return top_pad + block.gap_before + card_h + bottom_pad;
            }
            let (show_top, show_bottom) = match block.kind {
                TopBlockKind::CodeChunk { first, last } => (first, last),
                _ => (true, true),
            };
            let mut lines_h = 0.0f32;
            let code_w = (slot_width - 48.0).max(80.0);
            for line in block.first_line..=block.last_line {
                if is_live_hidden_line(syntax, doc, line) {
                    continue;
                }
                let line_start = doc.line_start(line);
                let line_end = doc.line_end(line);
                let visual = estimate_wrapped_lines_in_range(
                    doc,
                    line_start..line_end,
                    code_w,
                    code_font,
                    true,
                );
                lines_h += visual * code_line;
            }
            let mermaid_extra = syntax
                .and_then(|s| s.code_block_at(block.range.start))
                .is_some_and(|c| c.language.as_deref() == Some("mermaid"));
            lines_h.max(code_line)
                + if show_top { metrics::CODE_PAD_TOP } else { 0.0 }
                + if show_bottom { metrics::CODE_PAD_BOTTOM } else { 0.0 }
                + if mermaid_extra { body_line } else { 0.0 }
        }
        TopBlockKind::Empty if block.first_line == block.last_line => body_line,
        TopBlockKind::Paragraph
            if block.first_line == block.last_line
                && (block.range.len() as f32) * (body_size * 0.60)
                    <= content_width.max(80.0)
                && syntax.is_none_or(|s| {
                    let probe_end = block.range.end.saturating_sub(1).max(block.range.start);
                    (s.pictures.is_empty() || s.pictures_in(block.range.clone()).next().is_none())
                        && (s.items.is_empty()
                            || (s.item_depth(block.range.start) == 0
                                && s.item_depth(probe_end) == 0))
                        && (!s.has_setext_lines() || !s.setext_underline(block.range.start))
                        && (s.code_blocks.is_empty()
                            || s.code_block_at(block.range.start).is_none())
                        && (s.tables.is_empty()
                            || s.table_continuation_at(block.range.start).is_none())
                        && (s.math.is_empty()
                            || s.math_overlapping(block.range.start, block.range.end).is_none())
                }) =>
        {
            body_line
        }
        _ => {
            let mut h = 0.0f32;
            let (first_line, end_line) = if block.kind == TopBlockKind::Details {
                h += body_line;
                (
                    (block.first_line + 2).min(block.last_line + 1),
                    block.last_line,
                )
            } else {
                (block.first_line, block.last_line + 1)
            };
            let quoted = matches!(
                block.kind,
                TopBlockKind::Quote | TopBlockKind::Alert(_) | TopBlockKind::QuoteChunk { .. }
            );
            let q_depth = if quoted {
                syntax.map_or(1, |s| s.quote_depth(block.range.start).max(1))
            } else {
                0
            };
            let inner_w = if quoted {
                (content_width - 34.0 * q_depth as f32).max(80.0)
            } else {
                content_width.max(80.0)
            };
            let single_line_para =
                block.kind == TopBlockKind::Paragraph && first_line + 1 == end_line;
            for line in first_line..end_line {
                if !single_line_para && is_live_hidden_line(syntax, doc, line) {
                    continue;
                }
                let line_start = if single_line_para {
                    block.range.start
                } else {
                    doc.line_start(line)
                };
                let line_end = doc.line_end(line);
                let indent = syntax
                    .filter(|s| !s.items.is_empty())
                    .map_or(0, |s| {
                        let probe_end = line_end.saturating_sub(1).max(line_start);
                        if s.item_depth(line_start) == 0 && s.item_depth(probe_end) == 0 {
                            return 0;
                        }
                        let line_text = doc.slice(line_start..line_end);
                        s.item_depth_on_line(line_start, &line_text)
                    }) as f32
                    * list_indent;
                let line_w = (inner_w - indent).max(80.0);
                if let Some(s) = syntax
                    && !s.pictures.is_empty()
                {
                    if s.is_block_picture_line(line_start, line_end) {
                        let idx = s.pictures.partition_point(|p| p.range.start < line_start);
                        for pic in s.pictures[idx..]
                            .iter()
                            .take_while(|p| p.range.start < line_end)
                        {
                            h += picture_height(pic, line_w);
                        }
                        continue;
                    }
                }
                let (font_size, line_h) = if matches!(
                    block.kind,
                    TopBlockKind::FootnoteDef | TopBlockKind::LinkDef
                ) {
                    (scale.footnote_size(), body_line * 0.9)
                } else if single_line_para {
                    (body_size, body_line)
                } else if syntax.is_some_and(|s| s.alert_on_line(line_start, line_end).is_some()) {
                    (body_size * 0.9, body_line * 0.9)
                } else {
                    syntax
                        .and_then(|s| {
                            s.styles_in(line_start..line_end).find_map(|st| match st.style {
                                MarkdownStyle::Heading(level) => Some(scale.heading(level)),
                                _ => None,
                            })
                        })
                        .unwrap_or((body_size, body_line))
                };
                let visual = if (block.range.len() as f32) * (font_size * 0.60) <= line_w
                    && single_line_para
                {
                    1.0
                } else {
                    let line_end = doc.line_end(line);
                    estimate_wrapped_lines_in_range(
                        doc,
                        line_start..line_end,
                        line_w,
                        font_size,
                        false,
                    )
                };
                h += visual * line_h;
                if let Some(s) = syntax
                    && !s.pictures.is_empty()
                {
                    let line_end = doc.line_end(line);
                    let idx = s.pictures.partition_point(|p| p.range.start < line_start);
                    for pic in s.pictures[idx..]
                        .iter()
                        .take_while(|p| p.range.start < line_end)
                        .filter(|p| !p.block)
                    {
                        h += picture_height(pic, line_w) + 4.0;
                    }
                }
            }
            h.max(body_line)
        }
    };
    (top_pad + block.gap_before + body + bottom_pad).max(1.0)
}

/// 在源码模式下结合正文列宽估算单行（或分段）显示高度。
pub fn estimate_source_row_height(
    row: usize,
    total_rows: usize,
    doc: &Document,
    span: &std::ops::Range<usize>,
    content_width: f32,
    scale: EditorScale,
) -> f32 {
    let top_pad = if row == 0 { metrics::DOC_PAD_TOP } else { 0.0 };
    let bottom_pad = if row + 1 == total_rows {
        SOURCE_BOTTOM_PAD
    } else {
        0.0
    };
    let gutter_w = source_gutter_width(doc.line_count());
    let text_w = (content_width - gutter_w).max(64.0);
    let visual =
        estimate_wrapped_lines_in_range(doc, span.clone(), text_w, scale.body_size(), true);
    top_pad + visual * scale.body_line() + bottom_pad
}

#[cfg(test)]
mod tests {
    use pumice_core::{BlockKind, BlockMetrics, Document, Markdown};

    use super::{
        PARAGRAPH_GAP, block_spacing_with, collapsed_gap_before, picture_box, shift_scroll,
        source_gutter_width,
    };

    #[test]
    fn block_spacing_with_overrides_table_margin_from_metrics() {
        let custom = BlockMetrics {
            paragraph: 14.0,
            code: 26.0,
            ..BlockMetrics::default()
        };
        let table = block_spacing_with(BlockKind::Table, &custom);
        assert_eq!((table.before, table.after), (26.0, 26.0));
        assert_eq!(
            block_spacing_with(BlockKind::Paragraph, &custom).before,
            14.0
        );
    }

    #[test]
    fn collapsed_gap_collapses_single_blank_line() {
        let doc = Document::new("first paragraph\n\nsecond paragraph");
        let syntax = Markdown::parse(&doc.snapshot().to_string());
        assert_eq!(collapsed_gap_before(Some(&syntax), &doc, 0), 0.0);
        assert_eq!(collapsed_gap_before(Some(&syntax), &doc, 1), 0.0);
        assert_eq!(collapsed_gap_before(Some(&syntax), &doc, 2), PARAGRAPH_GAP);
    }

    #[test]
    fn picture_box_respects_bounds_and_fallback() {
        let (w, h) = picture_box(None, 400., 500., false);
        assert_eq!((w, h), (400., 250.));
        let (w, h) = picture_box(Some((1600, 800)), 800., 200., false);
        assert_eq!((w, h), (400., 200.));
    }

    #[test]
    fn picture_box_sized_applies_zoom_and_explicit_dimensions() {
        use pumice_core::PictureSizing;

        let (w, h) = super::picture_box_sized(
            Some((400, 120)),
            PictureSizing {
                zoom: Some(0.5),
                width: None,
                height: None,
            },
            800.,
            520.,
            false,
            1.0,
        );
        assert_eq!((w, h), (200., 60.));

        let (w, h) = super::picture_box_sized(
            Some((400, 200)),
            PictureSizing {
                zoom: Some(0.5),
                width: Some(300.),
                height: None,
            },
            800.,
            520.,
            false,
            1.0,
        );
        assert_eq!((w, h), (150., 75.));

        // 编辑器 zoom_scale 放大图片并仍受列宽 max_w 限制。
        let (w, h) = super::picture_box_sized(
            Some((400, 200)),
            PictureSizing::default(),
            600.,
            520.,
            false,
            1.5,
        );
        assert_eq!((w, h), (600., 300.));
        let (w, h) = super::picture_box_sized(
            Some((400, 200)),
            PictureSizing::default(),
            600.,
            520.,
            false,
            2.0,
        );
        assert_eq!((w, h), (600., 300.));
    }

    #[test]
    fn table_picture_box_sized_uses_compact_fallback_and_full_height_cap() {
        use pumice_core::PictureSizing;

        // 无尺寸时采用 200px 紧凑 16:10 占位框，并受列宽约束。
        assert_eq!(
            super::table_picture_box_sized(None, PictureSizing::default(), 320., 1.0),
            (200., 125.)
        );
        assert_eq!(
            super::table_picture_box_sized(None, PictureSizing::default(), 120., 1.0),
            (120., 75.)
        );
        // 取消 48px 行内限高，按原图等比缩放并受列宽与 520px 最大高度约束。
        assert_eq!(
            super::table_picture_box_sized(Some((400, 300)), PictureSizing::default(), 500., 1.0),
            (400., 300.)
        );
        assert_eq!(
            super::table_picture_box_sized(Some((1000, 500)), PictureSizing::default(), 300., 1.0),
            (300., 150.)
        );
        assert_eq!(
            super::table_picture_box_sized(Some((400, 1040)), PictureSizing::default(), 500., 1.0),
            (200., 520.)
        );
        // 窄列不强制放大到 64px。
        assert_eq!(
            super::table_picture_box_sized(Some((24, 24)), PictureSizing::default(), 32., 1.0),
            (24., 24.)
        );
    }

    #[test]
    fn picture_box_guards_extreme_values_supports_tall_images_and_4x_upscale_cap() {
        use pumice_core::PictureSizing;

        // 1. 极端 1e38 / INF / NaN / 负数不产生 NaN 或 INF，严格落在框内。
        let extreme = PictureSizing {
            zoom: Some(1e38),
            width: Some(1e38),
            height: Some(f32::INFINITY),
        };
        let (w, h) = super::picture_box_sized(Some((400, 300)), extreme, 800., super::PICTURE_BLOCK_MAX_H, false, 1.0);
        assert!(w.is_finite() && h.is_finite() && w <= 800.0 && h <= super::PICTURE_BLOCK_MAX_H);
        let (tw, th) = super::table_picture_box_sized(Some((400, 300)), extreme, 520., 1.0);
        assert!(tw.is_finite() && th.is_finite() && tw <= 520.0 && th <= super::PICTURE_TABLE_MAX_H);

        let nan_sizing = PictureSizing {
            zoom: Some(f32::NAN),
            width: Some(-50.0),
            height: Some(f32::NAN),
        };
        let (nw, nh) = super::picture_box_sized(Some((400, 200)), nan_sizing, 800., super::PICTURE_BLOCK_MAX_H, false, f32::NAN);
        assert_eq!((nw, nh), (400.0, 200.0));

        // 2. 真实 800×3000 自然长截图按 1x 完整展开（不受 520px 压缩，最高 3200px）。
        let (lw, lh) = super::picture_box_sized(
            Some((800, 3000)),
            PictureSizing::default(),
            800.,
            super::PICTURE_BLOCK_MAX_H,
            false,
            1.0,
        );
        assert_eq!((lw, lh), (800.0, 3000.0));

        // 3. 50×50 小图配 height="999999" 受 4x 放大保护，不超过 200×200。
        let (sw, sh) = super::picture_box_sized(
            Some((50, 50)),
            PictureSizing {
                zoom: None,
                width: None,
                height: Some(999_999.0),
            },
            800.,
            super::PICTURE_BLOCK_MAX_H,
            false,
            1.0,
        );
        assert_eq!((sw, sh), (200.0, 200.0));

        // 4. 50×50 小图同时给极端宽高 width="999999" height="10" 时单边亦不超过 4x。
        let (dw, dh) = super::picture_box_sized(
            Some((50, 50)),
            PictureSizing {
                zoom: None,
                width: Some(999_999.0),
                height: Some(10.0),
            },
            800.,
            super::PICTURE_BLOCK_MAX_H,
            false,
            1.0,
        );
        assert_eq!((dw, dh), (200.0, 16.0));
    }

    #[test]
    fn shift_scroll_keeps_positive_item_offset() {
        let (ix, off) = shift_scroll(2, 10., -20., &|_| Some(30.));
        assert_eq!((ix, off), (1, 20.));
        let (ix, off) = shift_scroll(0, 5., -30., &|_| Some(30.));
        assert_eq!((ix, off), (0, 0.));
    }

    #[test]
    fn gutter_width_grows_for_more_digits() {
        assert!(source_gutter_width(10_000) > source_gutter_width(10));
        assert_eq!(super::code_gutter_width(1), super::code_gutter_width(9));
        assert!(super::code_gutter_width(100) > super::code_gutter_width(9));

        let scale = super::EditorScale::default();
        assert_eq!(
            super::live_gutter_width(1, scale),
            super::live_gutter_width(99, scale)
        );
        assert!(super::live_gutter_width(1_000, scale) > super::live_gutter_width(99, scale));
        assert!(super::live_gutter_width(100_000, scale) > super::live_gutter_width(1_000, scale));
        assert!(super::live_gutter_pad_right(scale) > super::metrics::CODE_PAD_OUTER);
    }

    #[test]
    fn live_hides_display_math_fences_but_keeps_content_visible() {
        let src = "前\n\n$$\nx+y\n$$\n\n\\[\na+b\n\\]\n\n\\[ c+d \\]\n\n后\n\n$z$";
        let doc = Document::new(src);
        let md = Markdown::parse(src);
        // 多行 $$ 定界行隐藏，正文可见
        assert!(super::is_live_hidden_line(Some(&md), &doc, 2));
        assert!(!super::is_live_hidden_line(Some(&md), &doc, 3));
        assert!(super::is_live_hidden_line(Some(&md), &doc, 4));
        // 多行 \[...\] 定界行隐藏，正文可见
        assert!(super::is_live_hidden_line(Some(&md), &doc, 6));
        assert!(!super::is_live_hidden_line(Some(&md), &doc, 7));
        assert!(super::is_live_hidden_line(Some(&md), &doc, 8));
        // 单行 \[ c+d \] 不得隐藏整行
        assert!(!super::is_live_hidden_line(Some(&md), &doc, 10));
        assert!(!super::is_live_hidden_line(Some(&md), &doc, 12));
        assert!(!super::is_live_hidden_line(Some(&md), &doc, 14));
    }

    #[test]
    fn math_block_estimate_uses_math_height_callback() {
        use std::collections::BTreeSet;
        use pumice_core::BlockTree;

        let src = "$$\nx^2\n$$";
        let doc = Document::new(src);
        let md = Markdown::parse(src);
        let tree = BlockTree::build(src, &md);
        let open = BTreeSet::new();
        assert_eq!(tree.items.len(), 1);
        let h = super::estimate_live_block_height(
            &tree.items[0],
            0,
            1,
            &doc,
            Some(&md),
            800.0,
            super::EditorScale::default(),
            &open,
            &|_, _| 0.0,
            &|_, _| None,
            &|_, max_w| {
                assert_eq!(max_w, 800.0);
                Some(123.0)
            },
            &|_, _| None,
        );
        assert!(h >= 123.0);
    }

    #[test]
    fn width_aware_live_estimates_distinguish_wrapped_text_and_pictures() {
        use std::collections::BTreeSet;
        use pumice_core::{BlockMetrics, BlockTree};

        let long_para = "这是一段很长的中文正文段落内容，用于在窄栏宽下验证自动换行后的估算高度是否明显大于单行高度。".repeat(4);
        let src = format!("{long_para}\n\n![cover](cover.png)\n\n| A | B |\n| - | - |\n| 1 | 2 |\n| 3 | 4 |");
        let doc = Document::new(&src);
        let md = Markdown::parse(&src);
        let tree = BlockTree::build(&src, &md);
        let open = BTreeSet::new();
        assert_eq!(tree.items.len(), 3);

        let narrow = super::estimate_live_block_height(
            &tree.items[0],
            0,
            tree.items.len(),
            &doc,
            Some(&md),
            320.0,
            super::EditorScale::default(),
            &open,
            &|_, _| 200.0,
            &|_, _| None,
            &|_, _| None,
            &|_, _| None,
        );
        let wide = super::estimate_live_block_height(
            &tree.items[0],
            0,
            tree.items.len(),
            &doc,
            Some(&md),
            1100.0,
            super::EditorScale::default(),
            &open,
            &|_, _| 200.0,
            &|_, _| None,
            &|_, _| None,
            &|_, _| None,
        );
        assert!(narrow > wide);

        let pic_h = super::estimate_live_block_height(
            &tree.items[1],
            1,
            tree.items.len(),
            &doc,
            Some(&md),
            800.0,
            super::EditorScale::default(),
            &open,
            &|_, _| 420.0,
            &|_, _| None,
            &|_, _| None,
            &|_, _| None,
        );
        assert!(pic_h >= 420.0);

        let _ = BlockMetrics::default();
    }

    #[test]
    fn live_hidden_line_never_hides_unclosed_fence_or_guarded_setext() {
        use super::is_live_hidden_line;
        // 孤立未闭合围栏行绝不隐藏。
        let pending = "```rust\n普通正文";
        let doc = Document::new(pending);
        let md = Markdown::parse_live(pending, pumice_core::MarkdownOptions::default(), Some(0));
        assert!(!is_live_hidden_line(Some(&md), &doc, 0));
        assert!(!is_live_hidden_line(Some(&md), &doc, 1));

        // 已闭合非空代码块隐藏开/闭围栏行，正文行可见；空闭合代码块仅隐藏开围栏行。
        let closed = "```rs\nlet x = 1;\n```\n";
        let doc_c = Document::new(closed);
        let md_c = Markdown::parse(closed);
        assert!(is_live_hidden_line(Some(&md_c), &doc_c, 0));
        assert!(!is_live_hidden_line(Some(&md_c), &doc_c, 1));
        assert!(is_live_hidden_line(Some(&md_c), &doc_c, 2));

        let empty_closed = "```\n```";
        let doc_e = Document::new(empty_closed);
        let md_e = Markdown::parse(empty_closed);
        assert!(is_live_hidden_line(Some(&md_e), &doc_e, 0));
        assert!(!is_live_hidden_line(Some(&md_e), &doc_e, 1));

        // Setext 下划线行在编辑守护期间不归零高度，离开后正常隐藏。
        let setext = "标题\n---";
        let doc_s = Document::new(setext);
        let md_guard =
            Markdown::parse_live(setext, pumice_core::MarkdownOptions::default(), Some(1));
        assert!(!is_live_hidden_line(Some(&md_guard), &doc_s, 1));
        let md_final = Markdown::parse(setext);
        assert!(is_live_hidden_line(Some(&md_final), &doc_s, 1));

        // Front Matter 在实时模式下隐藏上下 --- 围栏行，且保留内部空行与空块可编辑行。
        let fm = "---\ntitle: demo\n\nauthor: pumice\n---\n";
        let doc_fm = Document::new(fm);
        let md_fm = Markdown::parse(fm);
        assert!(is_live_hidden_line(Some(&md_fm), &doc_fm, 0));
        assert!(!is_live_hidden_line(Some(&md_fm), &doc_fm, 1));
        assert!(!is_live_hidden_line(Some(&md_fm), &doc_fm, 2));
        assert!(!is_live_hidden_line(Some(&md_fm), &doc_fm, 3));
        assert!(is_live_hidden_line(Some(&md_fm), &doc_fm, 4));

        let fm_blank = "---\n\n---";
        let doc_fb = Document::new(fm_blank);
        let md_fb = Markdown::parse(fm_blank);
        assert!(is_live_hidden_line(Some(&md_fb), &doc_fb, 0));
        assert!(!is_live_hidden_line(Some(&md_fb), &doc_fb, 1));
        assert!(is_live_hidden_line(Some(&md_fb), &doc_fb, 2));

        let fm_empty = "---\n---";
        let doc_fe = Document::new(fm_empty);
        let md_fe = Markdown::parse(fm_empty);
        assert!(is_live_hidden_line(Some(&md_fe), &doc_fe, 0));
        assert!(!is_live_hidden_line(Some(&md_fe), &doc_fe, 1));
    }

    #[test]
    fn alert_block_estimate_does_not_add_extra_blank_row() {
        use std::collections::BTreeSet;
        use pumice_core::BlockTree;

        let src = "> [!NOTE]\n> 正文";
        let doc = Document::new(src);
        let md = Markdown::parse(src);
        let tree = BlockTree::build(src, &md);
        let open = BTreeSet::new();
        let scale = super::EditorScale::default();
        let h = super::estimate_live_block_height(
            &tree.items[0],
            0,
            1,
            &doc,
            Some(&md),
            800.0,
            scale,
            &open,
            &|_, _| 0.0,
            &|_, _| None,
            &|_, _| None,
            &|_, _| None,
        );
        let expected = super::metrics::DOC_PAD_TOP
            + scale.body_line() * 0.9
            + scale.body_line()
            + super::LIVE_BOTTOM_PAD;
        assert!((h - expected).abs() < 0.1, "got {h}, expected {expected}");
    }

    #[test]
    fn live_hidden_line_never_hides_blank_lines_inside_verbatim_blocks() {
        use super::is_live_hidden_line;
        // 1. 围栏代码块：首行空行、中间单空行、连续空行、末行空行全部保留可见，仅开/闭围栏隐藏。
        let code = "```java\n\nqwe\n\nqwe\n\n\nqwewqe\n\nqwe\n\n```\n\n下文段落";
        let doc = Document::new(code);
        let md = Markdown::parse(code);
        // line 0: ```java (隐藏)
        assert!(is_live_hidden_line(Some(&md), &doc, 0));
        // lines 1..=10: 正文（含首行空行 1、中间单空行 3/8、连续空行 5/6、末行空行 10）全部可见
        for line in 1..=10 {
            assert!(
                !is_live_hidden_line(Some(&md), &doc, line),
                "代码块内第 {line} 行不应被隐藏"
            );
        }
        // line 11: ``` (隐藏)
        assert!(is_live_hidden_line(Some(&md), &doc, 11));
        // line 12: 代码块与下文段落之间的块间空行应正常作为段落间隔隐藏
        assert!(is_live_hidden_line(Some(&md), &doc, 12));
        // line 13: 下文段落可见
        assert!(!is_live_hidden_line(Some(&md), &doc, 13));

        // 2. 缩进代码块内的空行不隐藏。
        let indented = "    line1\n\n    line2\n";
        let doc_i = Document::new(indented);
        let md_i = Markdown::parse(indented);
        assert!(!is_live_hidden_line(Some(&md_i), &doc_i, 0));
        assert!(!is_live_hidden_line(Some(&md_i), &doc_i, 1));
        assert!(!is_live_hidden_line(Some(&md_i), &doc_i, 2));

        // 3. 块级公式内的首/中/末空行不隐藏，仅上下 $$ 围栏隐藏。
        let math = "$$\n\nx + 1\n\ny + 2\n\n$$\n";
        let doc_m = Document::new(math);
        let md_m = Markdown::parse(math);
        assert!(is_live_hidden_line(Some(&md_m), &doc_m, 0));
        for line in 1..=5 {
            assert!(
                !is_live_hidden_line(Some(&md_m), &doc_m, line),
                "块级公式内第 {line} 行不应被隐藏"
            );
        }
        assert!(is_live_hidden_line(Some(&md_m), &doc_m, 6));

        // 4. 对齐 Typora 1.14.9 `CLOSE_EXCLUDE`：`<pre>` 遇空行立即结束，孤立 `</pre>` 回退为独立 HtmlBlock。
        let html = "<pre>\n\n<span>hi</span>\n\n</pre>\n";
        let doc_h = Document::new(html);
        let md_h = Markdown::parse(html);
        assert_eq!(md_h.html_blocks.len(), 2);
        assert_eq!(&html[md_h.html_blocks[0].range.clone()], "<pre>");
        assert_eq!(&html[md_h.html_blocks[1].range.clone()], "</pre>");
        for line in [0, 2, 4] {
            assert!(
                !is_live_hidden_line(Some(&md_h), &doc_h, line),
                "HTML/正文第 {line} 行不应被隐藏"
            );
        }

        // 无空行的多行 `<pre>` 仍保持为单个 HtmlBlock，所有行均可见。
        let tight_pre = "<pre>\nline1\nline2\n</pre>\n";
        let doc_tp = Document::new(tight_pre);
        let md_tp = Markdown::parse(tight_pre);
        assert_eq!(md_tp.html_blocks.len(), 1);
        for line in 0..=3 {
            assert!(
                !is_live_hidden_line(Some(&md_tp), &doc_tp, line),
                "HTML 块内第 {line} 行不应被隐藏"
            );
        }
    }

    #[test]
    fn live_hidden_line_matches_block_tree_across_blank_runs_and_blocks() {
        use pumice_core::{BlockTree, TopBlockKind};
        use super::is_live_hidden_line;

        let samples = [
            "",
            "\n",
            "\n\n",
            "\n\n\n\n",
            "\nB",
            "\n\nB",
            "\n\n\n\nB",
            "A\n",
            "A\n\n",
            "A\n\n\n",
            "A\n\n\n\n",
            "A\n\nB",
            "A\n\n\nB",
            "A\n\n\n\nB",
            "A\n\n\n\n\n\nB",
            "```rs\nlet x = 1;\n```\n\n\n\n下文",
            "$$\nx + 1\n$$\n\n",
            "| A | B |\n| - | - |\n| 1 | 2 |\n\n\n\n后段",
        ];
        for src in samples {
            let doc = Document::new(src);
            let md = Markdown::parse(src);
            let tree = BlockTree::build(src, &md);
            for line in 0..doc.line_count() {
                if !doc.is_blank_line(line)
                    || super::is_in_front_matter(&doc, &md, line)
                    || super::is_in_verbatim_block(&doc, &md, line)
                {
                    continue;
                }
                let hidden = is_live_hidden_line(Some(&md), &doc, line);
                let in_tree = tree
                    .items
                    .iter()
                    .any(|b| b.kind == TopBlockKind::Empty && b.first_line == line);
                assert_eq!(
                    !hidden, in_tree,
                    "src={src:?} line={line}: is_live_hidden_line={hidden} vs BlockTree Empty={in_tree}"
                );
            }
        }
    }

    #[test]
    fn list_gutter_metrics_keep_all_markers_strictly_left_of_content_origin() {
        use super::ListGutterMetrics;
        use crate::ui::theme::EditorScale;

        for text_scale in [0.75_f32, 1.0, 1.25, 1.5, 2.0] {
            let scale = EditorScale {
                text_scale,
                zoom_scale: 1.0,
            };
            let m = ListGutterMetrics::for_scale(scale);
            let body_size = scale.body_size();

            // 所有列表标记右缘必须严格位于正文起点 x = 0 左侧，并保留按比例缩放的最小安全净距。
            assert!(
                m.bullet_right_edge() <= -9.9 * text_scale,
                "scale={text_scale}: bullet_right_edge={}",
                m.bullet_right_edge()
            );
            assert!(
                m.ordered_right_edge(body_size) <= -6.0 * text_scale,
                "scale={text_scale}: ordered_right_edge={}",
                m.ordered_right_edge(body_size)
            );
            assert!(
                m.checkbox_visual_right_edge() <= -7.0 * text_scale,
                "scale={text_scale}: checkbox_visual_right_edge={}",
                m.checkbox_visual_right_edge()
            );
            assert!(
                m.checkbox_hit_right_edge() <= -3.9 * text_scale,
                "scale={text_scale}: checkbox_hit_right_edge={}",
                m.checkbox_hit_right_edge()
            );
            assert!(m.checkbox_visual_right_edge() < m.checkbox_hit_right_edge());
            assert!(m.checkbox_hit_right_edge() < 0.0);
        }
    }

    #[test]
    fn list_slot_widths_never_collapse_and_preserve_total_width() {
        use super::list_slot_widths;
        use crate::ui::theme::EditorScale;

        let scale = EditorScale::default();
        assert_eq!(list_slot_widths(860.0, 0, scale), (0.0, 860.0));
        for depth in 1..=10 {
            let (indent, content_w) = list_slot_widths(860.0, depth, scale);
            assert!((indent + content_w - 860.0).abs() < 1e-3);
            assert!(content_w >= 80.0);
            assert_eq!(indent, depth as f32 * 30.0);
        }
        // 极深嵌套 / 窄视口下内容列严格守住 80px 下限。
        let (indent, content_w) = list_slot_widths(200.0, 10, scale);
        assert_eq!(indent, 120.0);
        assert_eq!(content_w, 80.0);
    }

    #[test]
    fn table_continuation_hiding_respects_nested_tables_source_mode_and_never_swallows() {
        use std::collections::HashSet;
        use super::is_live_hidden_line_with;

        let src = "> | 列1 | 列2 |\n> | --- | --- |\n> | 引用表 | OK |\n\n\
| 表头1 | 表头2 | 表头3 |\n| --- | --- | --- |\n| 少一列 | 仅两列 |\n| 多一列 | 2 | 3 | 溢出第4列 |\n\n\
| 列1 | 列2 |\n| --- | --- |\n| \\\\| 会拆列 |\n| `x | y` | 结束 |\n";
        let doc = Document::new(src);
        let md = Markdown::parse(src);
        assert_eq!(md.tables.len(), 3);

        // 实时网格态：三张表均可正常解析，首行可见，续行隐藏。
        let empty_sources = HashSet::new();
        for tbl in &md.tables {
            let first_line = doc.line_at(tbl.start);
            let last_line = doc.line_at(tbl.end.saturating_sub(1));
            assert!(!is_live_hidden_line_with(
                Some(&md),
                &doc,
                first_line,
                Some(&empty_sources),
                false
            ));
            for line in (first_line + 1)..=last_line {
                assert!(
                    is_live_hidden_line_with(
                        Some(&md),
                        &doc,
                        line,
                        Some(&empty_sources),
                        false
                    ),
                    "expected continuation line {line} to be hidden in grid mode"
                );
            }
        }

        // 表格切到源码态（source_tables）后，所有续行均不得被隐藏。
        let mut source_tables = HashSet::new();
        source_tables.insert(md.tables[0].start);
        assert!(!is_live_hidden_line_with(
            Some(&md),
            &doc,
            0,
            Some(&source_tables),
            false
        ));
        assert!(!is_live_hidden_line_with(
            Some(&md),
            &doc,
            1,
            Some(&source_tables),
            false
        ));
        assert!(!is_live_hidden_line_with(
            Some(&md),
            &doc,
            2,
            Some(&source_tables),
            false
        ));
    }
}
