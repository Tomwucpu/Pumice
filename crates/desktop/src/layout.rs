//! 块级排版：把「段落、标题、列表、引用、代码、表格、分割线」的间距从渲染代码里抽出来，
//! 用纯函数计算，便于单测与逐项校准 Typora 默认主题。
//!
//! 设计要点（对应 `docs/typora-rendering-alignment.md` 4.2）：
//! - 行高与块间距分离：行高仍由字号/行高决定，间距只来自块的段前/段后；
//! - 相邻块的外边距折叠：取 `max(prev.after, self.before)`，与 CSS 的 margin collapse 一致；
//! - 连续空行折叠为一个间距，光标所在空行保留整行高度，保证可点击、可定位。

use pumice_core::{BlockKind, CodeBlock, Document, Markdown, Table};

/// 相邻段落之间的间距（Typora 默认主题约 0.85–1em）。
pub const PARAGRAPH_GAP: f32 = 14.;
/// 紧密列表项之间的间距。
pub const LIST_ITEM_GAP: f32 = 4.;
/// 引用块首末行的内部上下留白（竖线随之延伸，不与外部块间距混淆）。
pub const QUOTE_INNER_PAD_Y: f32 = 3.;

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

/// 单个块的段前/段后外边距，按 Typora 默认 GitHub 主题比例校准。
pub fn block_spacing(kind: BlockKind) -> Spacing {
    match kind {
        BlockKind::Heading(1) => Spacing::new(24., 14.),
        BlockKind::Heading(2) => Spacing::new(22., 12.),
        BlockKind::Heading(3) => Spacing::new(18., 8.),
        BlockKind::Heading(4) => Spacing::new(14., 6.),
        BlockKind::Heading(5) | BlockKind::Heading(6) => Spacing::new(12., 6.),
        BlockKind::Heading(_) => Spacing::new(12., 6.),
        BlockKind::Paragraph => Spacing::new(PARAGRAPH_GAP, PARAGRAPH_GAP),
        BlockKind::List { .. } => Spacing::new(10., 10.),
        BlockKind::ListItem { .. } => Spacing::new(LIST_ITEM_GAP, 0.),
        BlockKind::Quote => Spacing::new(12., 12.),
        BlockKind::Code => Spacing::new(14., 14.),
        BlockKind::Table => Spacing::new(14., 14.),
        BlockKind::Rule => Spacing::new(18., 18.),
        BlockKind::FrontMatter => Spacing::new(0., 14.),
    }
}

/// 实时模式下空行的角色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlankKind {
    /// 单个 `\n\n` 段落/块分隔空行，或文件首尾的单余空行：高度为 `0px`，导航自动跳过。
    Separator,
    /// 连续多按回车产生的可编辑空段落：保留行高并参与段落间距折叠。
    EditableParagraph,
}

pub fn is_blank_line(doc: &Document, line: usize) -> bool {
    if line >= doc.line_count() {
        return true;
    }
    doc.slice(doc.line_start(line)..doc.line_end(line))
        .trim()
        .is_empty()
}

/// 将连续空行区间的每一行归类为「隐形段落分隔符」或「可编辑空段」。
pub fn classify_blank_line(doc: &Document, line: usize) -> BlankKind {
    let total = doc.line_count();
    if line >= total || !is_blank_line(doc, line) {
        return BlankKind::EditableParagraph;
    }
    let mut run_start = line;
    while run_start > 0 && is_blank_line(doc, run_start - 1) {
        run_start -= 1;
    }
    let mut run_end = line + 1;
    while run_end < total && is_blank_line(doc, run_end) {
        run_end += 1;
    }
    let run_len = run_end - run_start;
    let has_before = run_start > 0;
    let has_after = run_end < total;

    match (has_before, has_after) {
        (true, true) => {
            if run_len == 1 {
                BlankKind::Separator
            } else if run_len == 2 {
                if line == run_start {
                    BlankKind::Separator
                } else {
                    BlankKind::EditableParagraph
                }
            } else if line == run_start || line == run_end - 1 {
                BlankKind::Separator
            } else {
                BlankKind::EditableParagraph
            }
        }
        (false, true) => {
            if run_len == 1 || line == run_end - 1 {
                BlankKind::Separator
            } else {
                BlankKind::EditableParagraph
            }
        }
        (true, false) => {
            if run_len == 1 || line == run_start {
                BlankKind::Separator
            } else {
                BlankKind::EditableParagraph
            }
        }
        (false, false) => {
            if line == 0 || (run_len >= 3 && line >= 2) {
                BlankKind::EditableParagraph
            } else {
                BlankKind::Separator
            }
        }
    }
}

fn is_hidden_code_fence(doc: &Document, block: &CodeBlock, line: usize) -> bool {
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

fn is_hidden_table_continuation(syntax: &Markdown, doc: &Document, line: usize) -> bool {
    let line_start = doc.line_start(line);
    let idx = syntax
        .tables
        .partition_point(|table| table.end <= line_start);
    let Some(table) = syntax.tables.get(idx) else {
        return false;
    };
    if table.start >= doc.line_start(line + 1) {
        return false;
    }
    let first_line = doc.line_at(table.start);
    line > first_line && Table::parse(&doc.slice(table.clone())).is_some()
}

/// 实时模式下该源文行是否被折叠为零高度（分隔空行、隐藏围栏、Setext 下划线、FrontMatter 围栏、表格后续行）。
pub fn is_live_hidden_line(syntax: Option<&Markdown>, doc: &Document, line: usize) -> bool {
    if line >= doc.line_count() {
        return false;
    }
    let line_start = doc.line_start(line);
    if let Some(syntax) = syntax {
        if syntax.setext_underline(line_start) || syntax.front_matter_fence(line_start) {
            return true;
        }
        if let Some(block) = syntax.code_block_at(line_start) {
            return is_hidden_code_fence(doc, block, line);
        }
        if is_hidden_table_continuation(syntax, doc, line) {
            return true;
        }
    }
    is_blank_line(doc, line) && classify_blank_line(doc, line) == BlankKind::Separator
}

fn prev_visible_line(syntax: Option<&Markdown>, doc: &Document, line: usize) -> Option<usize> {
    let mut current = line;
    for _ in 0..512 {
        current = current.checked_sub(1)?;
        if !is_live_hidden_line(syntax, doc, current) {
            return Some(current);
        }
    }
    None
}

/// `line` 相对于其上方最近可见内容行的 CSS 外边距折叠间距。
///
/// - 同一块内的软换行/代码行/多行引用返回 `0.`；
/// - 跨越块边界时，取「在 `prev` 结束的块之 `after`」与「在 `line` 开始的块之 `before`」的最大值；
/// - 空的可编辑段落行视为虚拟 `Paragraph`，同样参与折叠；
/// - 不与 `Separator` 空行重复累加。
pub fn collapsed_gap_before(syntax: Option<&Markdown>, doc: &Document, line: usize) -> f32 {
    let Some(syntax) = syntax else {
        return 0.;
    };
    if is_live_hidden_line(Some(syntax), doc, line) {
        return 0.;
    }
    let Some(prev) = prev_visible_line(Some(syntax), doc, line) else {
        return 0.;
    };

    let mut after = 0.0_f32;
    let mut prev_has_block = false;
    for block in syntax.blocks_at_line(prev) {
        prev_has_block = true;
        if !(block.first_line <= line && line <= block.last_line) {
            after = after.max(block_spacing(block.kind).after);
        }
    }
    if !prev_has_block && is_blank_line(doc, prev) {
        after = after.max(block_spacing(BlockKind::Paragraph).after);
    }

    let mut before = 0.0_f32;
    let mut line_has_block = false;
    for block in syntax.blocks_at_line(line) {
        line_has_block = true;
        if !(block.first_line <= prev && prev <= block.last_line) {
            before = before.max(block_spacing(block.kind).before);
        }
    }
    if !line_has_block && is_blank_line(doc, line) {
        before = before.max(block_spacing(BlockKind::Paragraph).before);
    }

    after.max(before)
}

/// 引用块首/末可见行的内部上下留白。
pub fn quote_inner_padding(syntax: Option<&Markdown>, doc: &Document, line: usize) -> (f32, f32) {
    let Some(syntax) = syntax else {
        return (0., 0.);
    };
    let Some(outer_quote) = syntax
        .blocks_at_line(line)
        .filter(|block| matches!(block.kind, BlockKind::Quote))
        .last()
    else {
        return (0., 0.);
    };
    let top = if prev_visible_line(Some(syntax), doc, line)
        .is_none_or(|prev| prev < outer_quote.first_line)
    {
        QUOTE_INNER_PAD_Y
    } else {
        0.
    };
    let mut next = line + 1;
    let total = doc.line_count();
    while next < total && is_live_hidden_line(Some(syntax), doc, next) {
        next += 1;
    }
    let bottom = if next >= total || next > outer_quote.last_line {
        QUOTE_INNER_PAD_Y
    } else {
        0.
    };
    (top, bottom)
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
        assert!(
            block_spacing(BlockKind::Heading(4)).before
                < block_spacing(BlockKind::Heading(3)).before
        );
        assert_eq!(
            block_spacing(BlockKind::Heading(5)).before,
            block_spacing(BlockKind::Heading(6)).before
        );
    }

    #[test]
    fn paragraph_gap_collapses_across_single_blank_line_without_double_counting() {
        let text = "段落一\n\n段落二\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        // 第 0 行作为首个可见行不额外加段前距；第 1 行为分隔空行（0px）；第 2 行只承受一次 14px 折叠距。
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 0), 0.);
        assert!(is_live_hidden_line(Some(&parsed), &doc, 1));
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 2), PARAGRAPH_GAP);
    }

    #[test]
    fn soft_break_inside_paragraph_adds_no_gap() {
        let text = "第一行\n第二行\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 1), 0.);
    }

    #[test]
    fn quote_to_h2_collapses_margins_instead_of_adding() {
        let text = "> 引用\n\n## 二级标题\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        // 引用内段后 14，H2 段前 22，折叠取最大值 22（而非旧版 10 + 24 + 24 = 58）。
        assert!(is_live_hidden_line(Some(&parsed), &doc, 1));
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 2), 22.);
    }

    #[test]
    fn code_block_gap_crosses_hidden_fence_lines() {
        let text = "段落一\n\n```rust\nlet x = 1;\n```\n\n段落二\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        // 行 1（空行）与行 2（开围栏）均隐藏，行 3（代码正文首行）承担 14px 段前距。
        assert!(is_live_hidden_line(Some(&parsed), &doc, 1));
        assert!(is_live_hidden_line(Some(&parsed), &doc, 2));
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 3), 14.);
        // 行 4（闭围栏）与行 5（空行）均隐藏，行 6（段落二）承担 14px 段前距。
        assert!(is_live_hidden_line(Some(&parsed), &doc, 4));
        assert!(is_live_hidden_line(Some(&parsed), &doc, 5));
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 6), 14.);
    }

    #[test]
    fn consecutive_blank_lines_keep_separators_hidden_and_middle_editable() {
        // 1 个空行：仅分隔符。
        let single = doc("段1\n\n段2\n");
        assert_eq!(classify_blank_line(&single, 1), BlankKind::Separator);

        // 3 个空行：首尾为分隔符，中间为可编辑空段。
        let triple = doc("段1\n\n\n\n段2\n");
        assert_eq!(classify_blank_line(&triple, 1), BlankKind::Separator);
        assert_eq!(classify_blank_line(&triple, 2), BlankKind::EditableParagraph);
        assert_eq!(classify_blank_line(&triple, 3), BlankKind::Separator);
    }

    #[test]
    fn leading_and_single_trailing_blank_lines_are_separators() {
        let text = "\n段落\n";
        let document = doc(text);
        assert_eq!(classify_blank_line(&document, 0), BlankKind::Separator);
        assert_eq!(classify_blank_line(&document, 2), BlankKind::Separator);

        let empty = doc("");
        assert_eq!(classify_blank_line(&empty, 0), BlankKind::EditableParagraph);
    }

    #[test]
    fn list_items_keep_tight_gap_and_outer_list_margins() {
        let text = "段落\n\n- 甲\n- 乙\n\n后续\n";
        let doc = doc(text);
        let parsed = Markdown::parse(text);
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 2), 14.);
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 3), LIST_ITEM_GAP);
        assert_eq!(collapsed_gap_before(Some(&parsed), &doc, 5), 14.);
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
