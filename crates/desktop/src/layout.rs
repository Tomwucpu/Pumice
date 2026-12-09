//! 块级排版：把「段落、标题、列表、引用、代码、表格、分割线」的间距从渲染代码里抽出来，
//! 用纯函数计算，便于单测与逐项校准 Typora 默认主题。
//!
//! 设计要点（对应 `docs/typora-rendering-alignment.md` 4.2）：
//! - 行高与块间距分离：行高仍由字号/行高决定，间距只来自块的段前/段后；
//! - 相邻块的外边距折叠：取 `max(prev.after, self.before)`，与 CSS 的 margin collapse 一致；
//! - 连续空行折叠为一个间距，光标所在空行保留整行高度，保证可点击、可定位。

use pumice_core::{BlockKind, Document, Markdown};

/// 相邻段落之间的最小间距（空行折叠后的高度）。
pub const PARAGRAPH_GAP: f32 = 12.;
/// 列表项之间的间距。
pub const LIST_ITEM_GAP: f32 = 3.;

/// 渲染模式。源码模式是一等模式，而不是「关掉语法渲染」。
///
/// 两种模式共用同一份源文、选区、撤销历史与显示行索引，只改变「标记是否隐藏」
/// 与「文字如何着色」，因此 `Ctrl+/` 往返不会丢失光标或滚动位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    Live,
    Source,
}

impl RenderMode {
    /// 实时模式隐藏定界符；源码模式保留全部标记。
    pub fn show_markers(self) -> bool {
        matches!(self, RenderMode::Live)
    }

    pub fn is_source(self) -> bool {
        matches!(self, RenderMode::Source)
    }
}

/// 行高变化后把列表滚动位置平移 `delta` 像素，必要时跨行。
///
/// `height_of` 返回某一显示行的高度；拿不到高度（该行不在视口内）时停在上一个边界，
/// 宁可少修正一点也不要跳到不可预期的位置。
pub fn shift_scroll(
    top: usize,
    offset: f32,
    delta: f32,
    height_of: &dyn Fn(usize) -> Option<f32>,
) -> (usize, f32) {
    let mut item = top;
    let mut offset = offset - delta;
    // 内容下移（delta > 0）时滚动位置要上移，跨过行边界时借用上一行的高度。
    while offset < 0. {
        if item == 0 {
            return (0, 0.);
        }
        let Some(height) = height_of(item - 1) else {
            return (item, 0.);
        };
        item -= 1;
        offset += height;
    }
    // 内容上移时行内偏移可能超过当前行高，顺延到下一行。
    while let Some(height) = height_of(item)
        && offset > height
        && item + 1 <= top
    {
        offset -= height;
        item += 1;
    }
    (item, offset)
}

/// 列表标记槽宽度。标记本身被隐藏，正文从槽位右侧开始，
/// 圆点与编号右对齐在槽内，因此进出列表项时正文不会左右跳动。
pub const LIST_SLOT_W: f32 = 22.;

/// 源码模式行号槽的最小宽度。
const SOURCE_GUTTER_MIN: f32 = 30.;
/// 行号数字的字宽估算（等宽字体 11.5px 约 6.9px/位）。
const SOURCE_GUTTER_DIGIT: f32 = 6.9;

/// 源码模式行号槽宽度：按总行数的位数估算，最少容纳两位数。
pub fn source_gutter_width(lines: usize) -> f32 {
    let digits = lines.max(1).to_string().len().max(2);
    (digits as f32 * SOURCE_GUTTER_DIGIT + 14.).max(SOURCE_GUTTER_MIN)
}

/// 块级图片的最大高度。Typora 默认 `max-height: 70vh`，桌面窗口正文区约 740px 高，
/// 取 520px 既能让竖图完整可读，又不会把整屏占满。
pub const PICTURE_MAX_H: f32 = 520.;
/// 行内图片的高度上限：约两行正文，超过就退化成小图，避免把行距撑破。
pub const PICTURE_INLINE_H: f32 = 48.;
/// 读不到原始尺寸时的回退宽度。
const PICTURE_FALLBACK_W: f32 = 640.;
/// 读不到原始尺寸时的回退比例（16:10）。
const PICTURE_FALLBACK_RATIO: f32 = 0.625;

/// 计算图片显示框：按原始比例缩放到正文宽度内，不放大、不裁切。
///
/// `original` 为 `None` 时（远程图片、无法识别的格式）用固定回退比例占位，
/// 这样加载前后高度一致，不会因为图片解码完成而跳动。
pub fn picture_box(
    original: Option<(u32, u32)>,
    content_w: f32,
    max_h: f32,
    inline: bool,
) -> (f32, f32) {
    let content_w = content_w.max(1.);
    let limit_h = if inline { max_h.min(PICTURE_INLINE_H) } else { max_h };
    let Some((width, height)) = original.filter(|(w, h)| *w > 0 && *h > 0) else {
        let w = content_w.min(PICTURE_FALLBACK_W);
        let h = w * PICTURE_FALLBACK_RATIO;
        return (w, h.min(limit_h));
    };
    let (width, height) = (width as f32, height as f32);
    // 先按宽度约束，再按高度约束；两次都只缩不放。
    let mut w = content_w.min(width);
    let mut h = w * height / width;
    if h > limit_h {
        h = limit_h;
        w = h * width / height;
    }
    (w.max(1.), h.max(1.))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spacing {
    pub before: f32,
    pub after: f32,
}

impl Spacing {
    const fn new(before: f32, after: f32) -> Self {
        Self { before, after }
    }
}

/// 单个块的段前/段后间距。起始参数取自评估文档，需与 Typora 默认主题逐项校准。
pub fn block_spacing(kind: BlockKind) -> Spacing {
    match kind {
        BlockKind::Heading(1) => Spacing::new(28., 12.),
        BlockKind::Heading(2) => Spacing::new(24., 10.),
        BlockKind::Heading(3) => Spacing::new(18., 8.),
        BlockKind::Heading(4) => Spacing::new(14., 6.),
        BlockKind::Heading(5) | BlockKind::Heading(6) => Spacing::new(12., 6.),
        BlockKind::Heading(_) => Spacing::new(12., 6.),
        // 段落自身不留白：段落之间的距离由空行折叠出的 `PARAGRAPH_GAP` 提供。
        BlockKind::Paragraph => Spacing::new(0., 0.),
        BlockKind::List { .. } => Spacing::new(8., 8.),
        BlockKind::ListItem { .. } => Spacing::new(LIST_ITEM_GAP, 0.),
        BlockKind::Quote => Spacing::new(10., 10.),
        // 代码块的外边距由卡片自身的 `CODE_MARGIN_Y` 负责，避免叠加。
        BlockKind::Code => Spacing::new(0., 0.),
        BlockKind::Table => Spacing::new(10., 10.),
        BlockKind::Rule => Spacing::new(18., 18.),
        BlockKind::FrontMatter => Spacing::new(0., 12.),
    }
}

/// 该源文行作为块首/块尾时承担的间距。
///
/// 同一行可能同时是多个块的边界（例如引用块的首行里还有列表），
/// 按外边距折叠取最大值，嵌套不会把间距累加成一堆空白。
pub fn row_spacing(syntax: Option<&Markdown>, line: usize) -> Spacing {
    let Some(syntax) = syntax else {
        return Spacing::default();
    };
    let mut spacing = Spacing::default();
    for block in syntax.blocks_at_line(line) {
        let value = block_spacing(block.kind);
        if block.first_line == line {
            spacing.before = spacing.before.max(value.before);
        }
        if block.last_line == line {
            spacing.after = spacing.after.max(value.after);
        }
    }
    spacing
}

fn is_blank(doc: &Document, line: usize) -> bool {
    if line >= doc.line_count() {
        return true;
    }
    doc.slice(doc.line_start(line)..doc.line_end(line))
        .trim()
        .is_empty()
}

/// 从 `line` 向外找最近的非空行，最多回溯 256 行。
fn neighbor(doc: &Document, line: usize, forward: bool) -> Option<usize> {
    let mut current = line;
    for _ in 0..256 {
        if forward {
            current += 1;
            if current >= doc.line_count() {
                return None;
            }
        } else {
            current = current.checked_sub(1)?;
        }
        if !is_blank(doc, current) {
            return Some(current);
        }
    }
    None
}

/// 空行的高度：`None` 表示按正常行高渲染。
///
/// - 光标所在空行保留整行高度，保证能落光标、能点进去；
/// - 连续空行只保留第一个，其余折叠为零高度；
/// - 保留的那个空行高度取两侧块间距与段落间距的较大值；
/// - 文档首尾的空行不产生额外空白。
pub fn blank_line_height(
    syntax: Option<&Markdown>,
    doc: &Document,
    line: usize,
    caret_line: usize,
) -> Option<f32> {
    if line == caret_line || line >= doc.line_count() || !is_blank(doc, line) {
        return None;
    }
    if line > 0 && is_blank(doc, line - 1) {
        return Some(0.);
    }
    let previous = neighbor(doc, line, false);
    let next = neighbor(doc, line, true);
    let after = previous.map_or(0., |line| row_spacing(syntax, line).after);
    let before = next.map_or(0., |line| row_spacing(syntax, line).before);
    let mut gap = after.max(before);
    if previous.is_some() && next.is_some() {
        gap = gap.max(PARAGRAPH_GAP);
    } else {
        gap = 0.;
    }
    Some(gap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Document {
        Document::new(text)
    }

    #[test]
    fn heading_levels_scale_down_monotonically() {
        let mut last = f32::MAX;
        for level in 1..=6 {
            let spacing = block_spacing(BlockKind::Heading(level));
            assert!(
                spacing.before <= last,
                "H{level} 段前不得大于上一级（{last}）"
            );
            assert!(spacing.before >= spacing.after);
            last = spacing.before;
        }
        // H1–H4 逐级收紧，H5/H6 落在同一档。
        assert!(block_spacing(BlockKind::Heading(4)).before
            < block_spacing(BlockKind::Heading(3)).before);
        assert_eq!(
            block_spacing(BlockKind::Heading(5)).before,
            block_spacing(BlockKind::Heading(6)).before
        );
    }

    #[test]
    fn nested_blocks_collapse_to_the_larger_margin() {
        let text = "> - 甲\n";
        let parsed = Markdown::parse(text);
        let spacing = row_spacing(Some(&parsed), 0);
        // 引用块 10/10 与列表块 8/8 折叠后取 10，而不是 18。
        assert_eq!(spacing.before, 10.);
        assert_eq!(spacing.after, 10.);
    }

    #[test]
    fn consecutive_blank_lines_collapse_into_one_gap() {
        let text = "段落一\n\n\n\n段落二\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        assert_eq!(blank_line_height(Some(&parsed), &doc, 1, 0), Some(12.));
        assert_eq!(blank_line_height(Some(&parsed), &doc, 2, 0), Some(0.));
        assert_eq!(blank_line_height(Some(&parsed), &doc, 3, 0), Some(0.));
    }

    #[test]
    fn caret_blank_line_keeps_full_height() {
        let text = "段落一\n\n段落二\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        assert_eq!(blank_line_height(Some(&parsed), &doc, 1, 1), None);
    }

    #[test]
    fn leading_and_trailing_blank_lines_do_not_add_space() {
        let text = "\n段落\n\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        assert_eq!(blank_line_height(Some(&parsed), &doc, 0, 1), Some(0.));
        assert_eq!(blank_line_height(Some(&parsed), &doc, 2, 1), Some(0.));
    }

    #[test]
    fn heading_neighbor_gap_wins_over_paragraph_gap() {
        let text = "段落\n\n# 标题\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        // 空行两侧：段落 after = 0，标题 before = 28。
        assert_eq!(blank_line_height(Some(&parsed), &doc, 1, 0), Some(28.));
    }

    #[test]
    fn paragraph_rows_have_no_padding_of_their_own() {
        let text = "段落一\n\n段落二\n";
        let parsed = Markdown::parse(text);
        assert_eq!(row_spacing(Some(&parsed), 0), Spacing::default());
        assert_eq!(row_spacing(Some(&parsed), 2), Spacing::default());
    }

    #[test]
    fn render_mode_only_hides_markers_in_live_mode() {
        assert!(RenderMode::Live.show_markers());
        assert!(!RenderMode::Source.show_markers());
        assert!(RenderMode::Source.is_source());
        assert!(!RenderMode::Live.is_source());
    }

    #[test]
    fn source_gutter_grows_with_line_count_and_keeps_a_floor() {
        // 个位数行号也保留两位宽度，避免文档变长时整列文字左右平移。
        assert_eq!(source_gutter_width(1), source_gutter_width(99));
        assert!(source_gutter_width(1000) > source_gutter_width(99));
        assert!(source_gutter_width(100_000) > source_gutter_width(1000));
        assert!(source_gutter_width(0) >= SOURCE_GUTTER_MIN);
    }

    #[test]
    fn shift_scroll_moves_across_rows_and_clamps() {
        let heights = |row: usize| Some(if row == 0 { 40. } else { 30. });
        // 行内偏移足够时不动行号。
        assert_eq!(shift_scroll(2, 20., -5., &heights), (2, 25.));
        // 上移跨过行边界：借用上一行的高度。
        assert_eq!(shift_scroll(2, 10., 25., &heights), (1, 15.));
        // 一直上移到文档开头时夹住。
        assert_eq!(shift_scroll(1, 5., 200., &heights), (0, 0.));
        // 拿不到高度时停在边界，不做跨行推测。
        let unknown = |_: usize| None;
        assert_eq!(shift_scroll(2, 10., 25., &unknown), (2, 0.));
    }

    #[test]
    fn list_slot_is_wide_enough_for_two_digit_numbers() {
        // 正文 16px 下 `10.` 约 21px，槽位留 22px 才能容纳两位数编号。
        assert!(LIST_SLOT_W >= 22.);
    }

    #[test]
    fn wide_picture_fills_content_width_and_keeps_ratio() {
        let (w, h) = picture_box(Some((2000, 1000)), 700., PICTURE_MAX_H, false);
        assert_eq!((w, h), (700., 350.));
    }

    #[test]
    fn tall_picture_is_limited_by_max_height() {
        let (w, h) = picture_box(Some((500, 2000)), 700., PICTURE_MAX_H, false);
        assert_eq!(h, PICTURE_MAX_H);
        assert!((w - PICTURE_MAX_H * 500. / 2000.).abs() < 0.01);
        assert!(w < 700.);
    }

    #[test]
    fn small_picture_is_never_upscaled() {
        assert_eq!(
            picture_box(Some((300, 200)), 700., PICTURE_MAX_H, false),
            (300., 200.)
        );
    }

    #[test]
    fn inline_picture_is_capped_by_line_height() {
        let (_, h) = picture_box(Some((400, 400)), 700., PICTURE_MAX_H, true);
        assert_eq!(h, PICTURE_INLINE_H);
    }

    #[test]
    fn unknown_picture_uses_fallback_box() {
        let (w, h) = picture_box(None, 700., PICTURE_MAX_H, false);
        assert_eq!(w, PICTURE_FALLBACK_W);
        assert!((h - PICTURE_FALLBACK_W * PICTURE_FALLBACK_RATIO).abs() < 0.01);
        // 正文更窄时跟随正文宽度。
        assert_eq!(picture_box(None, 320., PICTURE_MAX_H, false).0, 320.);
    }
}
