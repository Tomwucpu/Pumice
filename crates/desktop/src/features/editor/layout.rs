//! 编辑器排版几何参数、跨模式滚动锚定与段落折叠间距（复用 core 块度量常量）。

use pumice_core::{
    BlockKind, Document, Markdown, PictureSizing,
    blocks::{BlockMetrics, TopBlockKind, margins_for},
};

pub use pumice_core::blocks::PARAGRAPH_GAP;

pub const LIST_INDENT: f32 = 30.;
pub const LIST_SLOT_W: f32 = 30.;
pub const PICTURE_MAX_H: f32 = 520.;
pub const PICTURE_INLINE_H: f32 = 48.;

const SOURCE_GUTTER_MIN: f32 = 30.;
const SOURCE_GUTTER_DIGIT: f32 = 6.9;
const PICTURE_FALLBACK_W: f32 = 640.;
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

/// 根据图片原始尺寸与容器可用宽度计算显示盒像素宽高。
#[cfg(test)]
pub fn picture_box(
    size: Option<(u32, u32)>,
    max_w: f32,
    max_h: f32,
    inline: bool,
) -> (f32, f32) {
    picture_box_sized(size, PictureSizing::default(), max_w, max_h, inline)
}

/// 结合 HTML `<img>` 缩放属性（`zoom` / `width` / `height`）计算显示盒像素宽高。
pub fn picture_box_sized(
    size: Option<(u32, u32)>,
    sizing: PictureSizing,
    max_w: f32,
    max_h: f32,
    inline: bool,
) -> (f32, f32) {
    let max_w = max_w.max(64.);
    let max_h = if inline { PICTURE_INLINE_H } else { max_h.max(64.) };
    let ratio = match size {
        Some((w, h)) if w > 0 && h > 0 => Some(h as f32 / w as f32),
        _ => None,
    };

    let (mut w, mut h) = match (sizing.width, sizing.height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => {
            let r = ratio.unwrap_or(PICTURE_FALLBACK_RATIO);
            (w, w * r)
        }
        (None, Some(h)) => {
            let r = ratio.unwrap_or(PICTURE_FALLBACK_RATIO);
            (h / r, h)
        }
        (None, None) => match size {
            Some((w, h)) if w > 0 && h > 0 => (w as f32, h as f32),
            _ => {
                let w = if inline {
                    PICTURE_INLINE_H / PICTURE_FALLBACK_RATIO
                } else {
                    max_w.min(PICTURE_FALLBACK_W)
                };
                (w, w * PICTURE_FALLBACK_RATIO)
            }
        },
    };

    if let Some(zoom) = sizing.zoom
        && zoom.is_finite()
        && zoom > 0.0
    {
        w *= zoom;
        h *= zoom;
    }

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
    (w.max(16.), h.max(16.))
}

/// 复用 `pumice_core::blocks::margins_for` 查询块级前后外边距。
pub fn block_spacing(kind: BlockKind) -> Spacing {
    let metrics = BlockMetrics::default();
    let top_kind = match kind {
        BlockKind::FrontMatter => TopBlockKind::FrontMatter,
        BlockKind::Heading(level) => TopBlockKind::Heading(level),
        BlockKind::Rule => TopBlockKind::Rule,
        BlockKind::List { ordered } => TopBlockKind::ListItem { ordered },
        BlockKind::ListItem { ordered } => TopBlockKind::ListItem { ordered },
        BlockKind::Code => TopBlockKind::Code,
        BlockKind::Table => TopBlockKind::Table,
        BlockKind::Quote => TopBlockKind::Quote,
        BlockKind::Paragraph => TopBlockKind::Paragraph,
    };
    let (before, after) = match top_kind {
        // 桌面端 GFM 表格保留与代码块相当的上下留白，其余统一走 core `margins_for`。
        TopBlockKind::Table => (metrics.code, metrics.code),
        other => margins_for(other, &metrics),
    };
    Spacing { before, after }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlankKind {
    ParagraphGap,
    Spacer,
}

pub fn is_blank_line(doc: &Document, line: usize) -> bool {
    let range = doc.line_start(line)..doc.line_end(line);
    doc.slice(range).trim().is_empty()
}

pub fn classify_blank_line(doc: &Document, line: usize) -> BlankKind {
    if line == 0 || line + 1 >= doc.line_count() {
        return BlankKind::Spacer;
    }
    let prev_blank = is_blank_line(doc, line - 1);
    let next_blank = is_blank_line(doc, line + 1);
    if !prev_blank && !next_blank {
        BlankKind::ParagraphGap
    } else {
        BlankKind::Spacer
    }
}

fn is_hidden_code_fence(doc: &Document, syntax: &Markdown, line: usize) -> bool {
    let start = doc.line_start(line);
    syntax.code_blocks.iter().any(|block| {
        block.fenced
            && (block.open_line.start == start
                || block.close_line.as_ref().is_some_and(|c| c.start == start))
    })
}

fn is_hidden_table_continuation(syntax: &Markdown, doc: &Document, line: usize) -> bool {
    let start = doc.line_start(line);
    syntax.tables.iter().any(|table| {
        start > table.start && start < table.end
    })
}

pub fn is_live_hidden_line(syntax: Option<&Markdown>, doc: &Document, line: usize) -> bool {
    let Some(syntax) = syntax else {
        return false;
    };
    if is_hidden_code_fence(doc, syntax, line) || is_hidden_table_continuation(syntax, doc, line) {
        return true;
    }
    is_blank_line(doc, line) && classify_blank_line(doc, line) == BlankKind::ParagraphGap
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

/// 计算实时预览模式下当前可见行与上一个可见块之间的 CSS 式折叠段距。
pub fn collapsed_gap_before(syntax: Option<&Markdown>, doc: &Document, line: usize) -> f32 {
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
        return PARAGRAPH_GAP;
    };
    let prev_after = block_spacing(
        syntax
            .block_at(doc.line_start(prev))
            .map_or(BlockKind::Paragraph, |b| b.kind),
    )
    .after;
    let curr_before = block_spacing(
        syntax
            .block_at(doc.line_start(line))
            .map_or(BlockKind::Paragraph, |b| b.kind),
    )
    .before;
    prev_after.max(curr_before)
}

#[cfg(test)]
mod tests {
    use pumice_core::{BlockKind, Document, Markdown, blocks::LIST_ITEM_GAP};

    use super::{
        PARAGRAPH_GAP, block_spacing, collapsed_gap_before, picture_box, shift_scroll,
        source_gutter_width,
    };

    #[test]
    fn block_spacing_matches_core_metrics() {
        assert_eq!(block_spacing(BlockKind::Paragraph).before, PARAGRAPH_GAP);
        assert_eq!(
            block_spacing(BlockKind::List { ordered: false }).after,
            LIST_ITEM_GAP
        );
        assert_eq!(block_spacing(BlockKind::Heading(1)).before, 16.0);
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
        );
        assert_eq!((w, h), (150., 75.));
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
    }
}
