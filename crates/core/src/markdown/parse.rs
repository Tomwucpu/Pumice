//! pulldown-cmark 事件翻译、front matter 边界、首屏切分与行内对索引构建。

use std::borrow::Cow;

use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

use super::model::{
    AbbrSpan, AlertSpan, Block, BlockKind, CodeBlock, FootnoteDefSpan, FootnoteRefSpan, HardBreakKind,
    Heading, HtmlBlock, IMAGE_DIM_MAX_PX, IMAGE_DIM_MIN_PX, IMAGE_ZOOM_MAX, IMAGE_ZOOM_MIN,
    InlineSpan, ItemMark, Link, LinkDefSpan, Mark, Markdown, MarkdownOptions,
    MathKind, Picture, PictureSizing, Replacement, Span, Style, Styled, Task, normalize_footnote_key,
};
use crate::blocks::{AlertKind, visible_gap_lines};
use super::scanners::{
    CjkEmphasisCursor, build_skip_ranges, merge_spans, scan_bare_urls, scan_cjk_emphasis,
    scan_emoji, scan_escapes, scan_highlights, scan_ruby_tags, scan_sup_sub, scan_typora_emphasis,
    scan_undefined_footnotes, text_replacement,
};
use super::stats::{VisibleWordCollector, count_visible_words};

fn push_marks(
    analysis: &mut Markdown,
    owner: &Span,
    tokens: impl IntoIterator<Item = Span>,
    block: bool,
) {
    analysis.markers.extend(
        tokens
            .into_iter()
            .filter(|token| !token.is_empty())
            .map(|token| Mark {
                owner: owner.clone(),
                token,
                block,
                hard_break: None,
            }),
    );
}

pub(super) fn add_marks(
    analysis: &mut Markdown,
    owner: &Span,
    tokens: impl IntoIterator<Item = Span>,
) {
    push_marks(analysis, owner, tokens, false);
}

fn add_block_marks(analysis: &mut Markdown, owner: &Span, tokens: impl IntoIterator<Item = Span>) {
    push_marks(analysis, owner, tokens, true);
}

fn rebuild_owner_index(
    source: impl Iterator<Item = Span>,
    owners: &mut Vec<Span>,
    owner_ends: &mut Vec<usize>,
) {
    owners.clear();
    owners.extend(source);
    // 标记按 token.start 基本有序，使用稳定 TimSort 在近有序序列上可退化至 O(M)。
    owners.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    owners.dedup();
    *owner_ends = owners
        .iter()
        .scan(0, |maximum, span| {
            *maximum = (*maximum).max(span.end);
            Some(*maximum)
        })
        .collect();
}

/// 判断半开区间 `span` 是否与有序不重叠区间集 `regions` 相交（O(log K)）。
#[inline]
fn overlaps_merged(regions: &[Span], span: &Span) -> bool {
    let idx = regions.partition_point(|r| r.end <= span.start);
    regions
        .get(idx)
        .is_some_and(|r| r.start < span.end && span.start < r.end)
}

/// 判断字节偏移 `pos` 是否落在有序不重叠区间集 `regions` 内部（O(log K)）。
#[inline]
fn contains_merged(regions: &[Span], pos: usize) -> bool {
    let idx = regions.partition_point(|r| r.end <= pos);
    regions.get(idx).is_some_and(|r| r.start <= pos)
}

/// 判断半开区间 `span` 是否被有序不重叠区间集 `regions` 中某个区间完全包含（O(log K)）。
#[inline]
fn enclosed_by_merged(regions: &[Span], span: &Span) -> bool {
    let idx = regions.partition_point(|r| r.end <= span.start);
    regions
        .get(idx)
        .is_some_and(|r| r.start <= span.start && span.end <= r.end)
}

pub(super) fn prefix_ends(values: impl Iterator<Item = usize>) -> Vec<usize> {
    values
        .scan(0, |maximum, end| {
            *maximum = (*maximum).max(end);
            Some(*maximum)
        })
        .collect()
}

fn paired(text: &str, range: &Span, count: usize, allowed: &[u8]) -> Option<[Span; 2]> {
    let slice = text.get(range.clone())?.as_bytes();
    let ch = *slice.first()?;
    if !allowed.contains(&ch) || slice.len() <= count * 2 {
        return None;
    }
    (slice[..count]
        .iter()
        .chain(&slice[slice.len() - count..])
        .all(|b| *b == ch))
    .then(|| {
        [
            range.start..range.start + count,
            range.end - count..range.end,
        ]
    })
}

fn map_block_quote_kind(kind: BlockQuoteKind) -> AlertKind {
    match kind {
        BlockQuoteKind::Note => AlertKind::Note,
        BlockQuoteKind::Tip => AlertKind::Tip,
        BlockQuoteKind::Important => AlertKind::Important,
        BlockQuoteKind::Warning => AlertKind::Warning,
        BlockQuoteKind::Caution => AlertKind::Caution,
    }
}

/// 跳过行首前 `skip` 个引用标记 `>`（及其后单个空白），返回目标 `>` 标记在 `line` 内的字节区间。
fn nth_quote_marker(line: &str, skip: usize) -> Option<(usize, usize)> {
    let mut i = 0;
    let bytes = line.as_bytes();
    for n in 0..=skip {
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if bytes.get(i) != Some(&b'>') {
            return None;
        }
        let gt = i;
        i += 1;
        if matches!(bytes.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        if n == skip {
            return Some((gt, i));
        }
    }
    None
}

fn prefix_marker(text: &str, allowed: &str) -> usize {
    let mut chars = text.char_indices();
    match chars.next() {
        Some((_, ch)) if allowed.contains(ch) => ch.len_utf8(),
        Some((_, ch)) if ch.is_ascii_digit() && allowed.contains('.') => {
            let digits = text.bytes().take_while(u8::is_ascii_digit).count();
            if matches!(text.as_bytes().get(digits), Some(b'.' | b')')) {
                digits + 1
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// 识别文档开头的 YAML front matter，返回 `(body_start, close_start)` 字节偏移。
///
/// `body_start` 为首行 `---` 换行后的正文起点；`close_start` 为闭围栏 `---` 或 `...` 的行首。
pub fn front_matter_bounds(text: &str) -> Option<(usize, usize)> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let body_start = first.len();
    let mut pos = body_start;
    for line in lines {
        if matches!(line.trim_end(), "---" | "...") {
            return Some((body_start, pos));
        }
        pos += line.len();
    }
    None
}

/// 大文档首屏分片的切点：不超过 `limit` 的最后一个「围栏之外的空行」。
///
/// 分片只用于让首屏先有格式：解析结果按前缀对齐，越界部分仍是纯文本。
/// 切在围栏内会把代码块拆成两半，因此要跟踪围栏状态；找不到合适切点时返回 0。
pub fn prefix_boundary(text: &str, limit: usize) -> usize {
    let mut best = 0;
    let mut fence = false;
    let mut start = 0;
    while start < text.len() && start < limit {
        let end = text[start..]
            .find('\n')
            .map_or(text.len(), |index| start + index);
        let line = &text[start..end];
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
        } else if !fence && line.trim().is_empty() {
            best = (end + 1).min(text.len());
        }
        start = end + 1;
    }
    best
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(
        text.bytes()
            .enumerate()
            .filter(|(_, byte)| *byte == b'\n')
            .map(|(index, _)| index + 1),
    );
    starts
}

fn line_of(starts: &[usize], offset: usize) -> usize {
    starts
        .partition_point(|start| *start <= offset)
        .saturating_sub(1)
}

/// 跟踪同一 CommonMark 列表中的 Live 编号与上一项末行。
struct OpenList {
    next_number: Option<u64>,
    last_item_line: Option<usize>,
}

/// 块级容器优先级，保证同区间起止时外层容器恒排在内层子块之前。
#[inline]
fn block_container_priority(kind: BlockKind) -> u8 {
    match kind {
        BlockKind::Quote | BlockKind::FootnoteDef => 0,
        BlockKind::List { .. } => 1,
        BlockKind::ListItem { .. } => 2,
        _ => 3,
    }
}

/// 统一的块级排序比较：外层容器在前，按首行与起始字节严格升序、同起点按结束字节降序，
/// 同时满足行号与字节偏移二分查找。
pub(super) fn block_sort_cmp(a: &Block, b: &Block) -> std::cmp::Ordering {
    a.first_line
        .cmp(&b.first_line)
        .then(a.range.start.cmp(&b.range.start))
        .then(b.range.end.cmp(&a.range.end))
        .then(block_container_priority(a.kind).cmp(&block_container_priority(b.kind)))
}

/// 将同容器内相邻的无序列表（`-` / `*` / `+` 混用与嵌套，0 空行紧邻或仅夹隐藏分隔空行、无可见空段）
/// 归并为单一 `BlockKind::List { ordered: false }`，使所有无序列表共享完全一致的块树、间距与渲染模板。
fn merge_adjacent_unordered_lists(text: &str, starts: &[usize], blocks: &mut Vec<Block>) {
    if blocks.len() < 2 {
        return;
    }
    let total_lines = starts.len();
    let line_slice = |i: usize| -> &str {
        let s = starts.get(i).copied().unwrap_or(text.len());
        let e = starts.get(i + 1).copied().unwrap_or(text.len());
        text.get(s..e).unwrap_or("")
    };
    let line_is_blank = |i: usize| line_slice(i).trim().is_empty();
    let line_is_pure_quote_sep = |i: usize| {
        let trimmed = line_slice(i).trim();
        trimmed.contains('>') && trimmed.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t'))
    };

    let mut stack: Vec<usize> = Vec::new();
    let mut root_children: Vec<usize> = Vec::new();
    let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); blocks.len()];
    let mut parent_of: Vec<Option<usize>> = vec![None; blocks.len()];

    for i in 0..blocks.len() {
        while let Some(&top) = stack.last() {
            if blocks[top].range.end <= blocks[i].range.start
                || blocks[top].range.end < blocks[i].range.end
            {
                stack.pop();
            } else {
                break;
            }
        }
        if let Some(&p) = stack.last() {
            parent_of[i] = Some(p);
            children_of[p].push(i);
        } else {
            root_children.push(i);
        }
        stack.push(i);
    }

    let in_quote_flags: Vec<bool> = (0..blocks.len())
        .map(|p| {
            let mut cur = Some(p);
            while let Some(node) = cur {
                if blocks[node].kind == BlockKind::Quote {
                    return true;
                }
                cur = parent_of[node];
            }
            false
        })
        .collect();

    let mut removed = vec![false; blocks.len()];
    let mut merge_group = |siblings: &[usize], in_quote: bool| {
        let mut prev_ul: Option<usize> = None;
        for &idx in siblings {
            if blocks[idx].kind != (BlockKind::List { ordered: false }) {
                prev_ul = None;
                continue;
            }
            let Some(prev) = prev_ul else {
                prev_ul = Some(idx);
                continue;
            };
            let gap_start = blocks[prev].last_line + 1;
            let gap_end = blocks[idx].first_line;
            let can_merge = if gap_start >= gap_end {
                true
            } else if in_quote {
                gap_end - gap_start == 1 && line_is_pure_quote_sep(gap_start)
            } else {
                crate::blocks::live_separator_lines(line_is_blank, gap_start..gap_end, total_lines)
                    .all(|(_, hidden)| hidden)
            };
            if can_merge {
                blocks[prev].range.end = blocks[prev].range.end.max(blocks[idx].range.end);
                blocks[prev].last_line = blocks[prev].last_line.max(blocks[idx].last_line);
                removed[idx] = true;
            } else {
                prev_ul = Some(idx);
            }
        }
    };

    merge_group(&root_children, false);
    for (p, siblings) in children_of.iter().enumerate() {
        if siblings.len() >= 2 {
            merge_group(siblings, in_quote_flags[p]);
        }
    }

    if removed.iter().any(|&r| r) {
        let mut keep = removed.into_iter();
        blocks.retain(|_| !keep.next().unwrap_or(false));
        blocks.sort_by(block_sort_cmp);
    }
}

fn push_block(
    blocks: &mut Vec<Block>,
    kind: BlockKind,
    start: usize,
    end: usize,
    starts: &[usize],
) {
    let end = end.max(start);
    blocks.push(Block {
        range: start..end,
        kind,
        first_line: line_of(starts, start),
        last_line: line_of(starts, end.saturating_sub(1).max(start)),
    });
}

/// 剥离块级范围末尾被 `pulldown_cmark` 吞入的尾随空行（以及当处于 `outer_quotes` 层引用内时、
/// 层级不大于 `outer_quotes` 的尾随纯引用空白行），保留最后一行非空内容及其行尾换行符。
fn trim_trailing_blank_or_quote_lines(
    text: &str,
    start: usize,
    mut end: usize,
    outer_quotes: usize,
) -> usize {
    end = end.min(text.len());
    while end > start {
        let before_nl = if end >= start + 2 && &text.as_bytes()[end - 2..end] == b"\r\n" {
            end - 2
        } else if text.as_bytes()[end - 1] == b'\n' {
            end - 1
        } else {
            end
        };
        let line_start = text[start..before_nl]
            .rfind('\n')
            .map_or(start, |rel| start + rel + 1);
        let line = &text[line_start..before_nl];
        let is_trailing_gap = line.trim().is_empty()
            || (outer_quotes > 0
                && crate::list::is_pure_quote_blank_line(line)
                && crate::list::quote_depth_of(line) <= outer_quotes);
        if is_trailing_gap {
            if line_start == start {
                break;
            }
            end = line_start;
        } else {
            break;
        }
    }
    end
}

fn close_block(
    open: &mut Vec<(BlockKind, usize)>,
    blocks: &mut Vec<Block>,
    end: usize,
    starts: &[usize],
) {
    if let Some((kind, start)) = open.pop() {
        push_block(blocks, kind, start, end, starts);
    }
}

fn close_block_trimmed(
    open: &mut Vec<(BlockKind, usize)>,
    blocks: &mut Vec<Block>,
    text: &str,
    end: usize,
    starts: &[usize],
) {
    if let Some((kind, start)) = open.pop() {
        let outer_quotes = open.iter().filter(|(k, _)| *k == BlockKind::Quote).count();
        let trimmed_end = trim_trailing_blank_or_quote_lines(text, start, end, outer_quotes);
        push_block(blocks, kind, start, trimmed_end, starts);
    }
}

/// 识别允许参与行内排版的 `<br>` / `<br/>` / `<br />` 换行标签（大小写不敏感）。
fn is_line_break_tag(raw: &str) -> bool {
    let Some(inner) = raw.strip_prefix('<').and_then(|s| s.strip_suffix('>')) else {
        return false;
    };
    let inner = inner.trim();
    let inner = inner.strip_suffix('/').map(str::trim_end).unwrap_or(inner);
    inner.eq_ignore_ascii_case("br")
}

/// 识别允许参与行内排版的标签（大小写不敏感），其他 HTML 交给原文显示。
fn inline_html_tag(raw: &str) -> Option<(String, bool)> {
    let inner = raw.strip_prefix('<')?.strip_suffix('>')?.trim();
    if inner.ends_with('/') {
        return None;
    }
    let closing = inner.starts_with('/');
    let tag = inner
        .trim_start_matches('/')
        .split_ascii_whitespace()
        .next()?
        .to_ascii_lowercase();
    matches!(
        tag.as_str(),
        "u" | "ins"
            | "kbd"
            | "mark"
            | "span"
            | "s"
            | "del"
            | "strike"
            | "sup"
            | "sub"
            | "small"
            | "big"
            | "abbr"
            | "b"
            | "strong"
            | "i"
            | "em"
            | "code"
    )
    .then_some((tag, closing))
}

/// 按属性边界查找引号包围的指定 HTML 属性值（大小写不敏感）。
fn html_attr(raw: &str, target: &str) -> Option<String> {
    let inner = raw.strip_prefix('<')?.strip_suffix('>')?.trim();
    let mut rest = inner.get(inner.find(char::is_whitespace)?..)?.trim_start();
    while !rest.is_empty() {
        let eq = rest.find('=')?;
        let name = rest[..eq].trim();
        let after_eq = rest[eq + 1..].trim_start();
        let quote = after_eq.chars().next()?;
        if !matches!(quote, '\'' | '"') {
            let end = after_eq
                .find(char::is_whitespace)
                .unwrap_or(after_eq.len());
            let body = &after_eq[..end];
            if name.eq_ignore_ascii_case(target) {
                return Some(unescape_html_attr(body));
            }
            rest = after_eq[end..].trim_start();
            continue;
        }
        let (body, tail) = after_eq[1..].split_once(quote)?;
        if name.eq_ignore_ascii_case(target) {
            return Some(unescape_html_attr(body));
        }
        rest = tail.trim_start();
    }
    None
}

/// 按属性边界查找引号包围的 style 值，跳过其他属性的完整值。
fn html_style(raw: &str) -> Option<String> {
    html_attr(raw, "style")
}

fn pack_rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    u32::from_be_bytes([r, g, b, a])
}

fn parse_css_u8_channel(part: &str) -> Option<u8> {
    if let Some(pct) = part.strip_suffix('%') {
        let p = pct.trim().parse::<f32>().ok()?;
        return p
            .is_finite()
            .then(|| ((p / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    let n = part.trim().parse::<f32>().ok()?;
    n.is_finite().then(|| n.round().clamp(0.0, 255.0) as u8)
}

fn parse_css_alpha(part: &str) -> Option<u8> {
    let ratio = if let Some(pct) = part.strip_suffix('%') {
        let p = pct.trim().parse::<f32>().ok()?;
        if !p.is_finite() {
            return None;
        }
        p / 100.0
    } else {
        let a = part.trim().parse::<f32>().ok()?;
        if !a.is_finite() {
            return None;
        }
        a
    };
    Some((ratio.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn named_inline_css_color(name: &str) -> Option<u32> {
    let (r, g, b, a) = match name {
        "transparent" => (0, 0, 0, 0),
        "black" => (0, 0, 0, 255),
        "white" => (255, 255, 255, 255),
        "red" => (255, 0, 0, 255),
        "green" => (0, 128, 0, 255),
        "blue" => (0, 0, 255, 255),
        "yellow" => (255, 255, 0, 255),
        "orange" => (255, 165, 0, 255),
        "purple" => (128, 0, 128, 255),
        "pink" => (255, 192, 203, 255),
        "cyan" | "aqua" => (0, 255, 255, 255),
        "gray" | "grey" => (128, 128, 128, 255),
        "lightgray" | "lightgrey" => (211, 211, 211, 255),
        "darkgray" | "darkgrey" => (169, 169, 169, 255),
        "silver" => (192, 192, 192, 255),
        "navy" => (0, 0, 128, 255),
        "teal" => (0, 128, 128, 255),
        "maroon" => (128, 0, 0, 255),
        "olive" => (128, 128, 0, 255),
        "lime" => (0, 255, 0, 255),
        _ => return None,
    };
    Some(pack_rgba(r, g, b, a))
}

/// 解析行内 CSS 颜色值（支持 `#rgb`、`#rgba`、`#rrggbb`、`#rrggbbaa`、`rgb()`/`rgba()` 与常见命名色），返回 `0xRRGGBBAA`。
fn parse_inline_css_color(raw: &str) -> Option<u32> {
    let v = raw.trim();
    if let Some(hex) = v.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some(pack_rgba(r, g, b, 255))
            }
            4 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
                Some(pack_rgba(r, g, b, a))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(pack_rgba(r, g, b, 255))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some(pack_rgba(r, g, b, a))
            }
            _ => None,
        };
    }
    let lower = v.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let normalized = inner.replace('/', ",");
        let parts: Vec<&str> = if normalized.contains(',') {
            normalized
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            normalized.split_whitespace().collect()
        };
        if parts.len() == 3 || parts.len() == 4 {
            let r = parse_css_u8_channel(parts[0])?;
            let g = parse_css_u8_channel(parts[1])?;
            let b = parse_css_u8_channel(parts[2])?;
            let a = match parts.get(3) {
                Some(alpha) => parse_css_alpha(alpha)?,
                None => 255,
            };
            return Some(pack_rgba(r, g, b, a));
        }
        return None;
    }
    named_inline_css_color(&lower)
}

/// 从 `background` 简写中提取颜色值（兼容直接色值以及 `#e8f0fe none`、`no-repeat rgba(...)` 等多词写法）。
fn parse_background_shorthand_color(raw: &str) -> Option<u32> {
    if let Some(color) = parse_inline_css_color(raw) {
        return Some(color);
    }
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut paren_depth = 0usize;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b if b.is_ascii_whitespace() && paren_depth == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if let Some(color) = parse_inline_css_color(&raw[start..i]) {
            return Some(color);
        }
    }
    None
}

fn strip_css_important(raw: &str) -> &str {
    let trimmed = raw.trim();
    // 先按 ASCII 感叹号分割，保留 UTF-8 字符边界。
    if let Some((value, suffix)) = trimmed.rsplit_once('!')
        && suffix.trim().eq_ignore_ascii_case("important")
    {
        return value.trim_end();
    }
    trimmed
}

fn push_unique_style(styles: &mut Vec<Style>, style: Style) {
    if !styles.contains(&style) {
        styles.push(style);
    }
}

/// 解析行内 HTML 元素的 `style="..."` 声明并追加到样式列表。
fn apply_inline_html_css(css: &str, styles: &mut Vec<Style>, has_bg: &mut bool) {
    for declaration in css.split(';') {
        let Some((raw_key, raw_val)) = declaration.split_once(':') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let value = strip_css_important(raw_val);
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "color" => {
                if let Some(color) = parse_inline_css_color(value) {
                    styles.retain(|s| !matches!(s, Style::HtmlTextColor(_)));
                    styles.push(Style::HtmlTextColor(color));
                }
            }
            "background-color" | "background" => {
                let color = if key == "background" {
                    parse_background_shorthand_color(value)
                } else {
                    parse_inline_css_color(value)
                };
                if let Some(color) = color {
                    *has_bg = true;
                    styles.retain(|s| !matches!(s, Style::HtmlBackground(_)));
                    if (color & 0xff) > 0 {
                        styles.push(Style::HtmlBackground(color));
                    }
                }
            }
            "font-weight" => {
                let lower = value.to_ascii_lowercase();
                if matches!(lower.as_str(), "bold" | "bolder")
                    || lower.parse::<u16>().is_ok_and(|w| w >= 600)
                {
                    push_unique_style(styles, Style::Strong);
                }
            }
            "font-style" => {
                let lower = value.to_ascii_lowercase();
                if matches!(lower.as_str(), "italic" | "oblique") {
                    push_unique_style(styles, Style::Emphasis);
                }
            }
            "text-decoration" | "text-decoration-line" => {
                let lower = value.to_ascii_lowercase();
                if lower.split_whitespace().any(|tok| tok == "underline") {
                    push_unique_style(styles, Style::Underline);
                }
                if lower.split_whitespace().any(|tok| tok == "line-through") {
                    push_unique_style(styles, Style::Strike);
                }
            }
            _ => {}
        }
    }
}

fn unescape_html_attr(value: &str) -> String {
    super::image_syntax::decode_html_entities(value)
}

fn parse_css_px(value: &str) -> Option<f32> {
    let trimmed = value.trim();
    if trimmed.ends_with('%') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (num, factor) = if let Some(n) = lower.strip_suffix("px") {
        (n.trim(), 1.0_f64)
    } else if let Some(n) = lower.strip_suffix("rem").or_else(|| lower.strip_suffix("em")) {
        (n.trim(), 16.0_f64)
    } else {
        (lower.as_str(), 1.0_f64)
    };
    let parsed = num.parse::<f64>().ok()?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return None;
    }
    let px = parsed * factor;
    if !px.is_finite() || px <= 0.0 {
        return None;
    }
    Some(px.clamp(f64::from(IMAGE_DIM_MIN_PX), f64::from(IMAGE_DIM_MAX_PX)) as f32)
}

fn parse_css_zoom(value: &str) -> Option<f32> {
    let trimmed = value.trim();
    let ratio = if let Some(pct) = trimmed.strip_suffix('%') {
        pct.trim().parse::<f64>().ok()? / 100.0
    } else {
        trimmed.parse::<f64>().ok()?
    };
    if !ratio.is_finite() || ratio <= 0.0 {
        return None;
    }
    Some(ratio.clamp(f64::from(IMAGE_ZOOM_MIN), f64::from(IMAGE_ZOOM_MAX)) as f32)
}

struct ParsedHtmlImg {
    src: String,
    alt: String,
    sizing: PictureSizing,
    alt_value_span: Option<Span>,
    src_value_span: Option<Span>,
}

/// 解析单个 `<img ...>` HTML 标签（忽略注释与非 `img` 标签）。
fn parse_html_img(raw: &str) -> Option<ParsedHtmlImg> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('<') || !trimmed.ends_with('>') || trimmed.starts_with("<!--") {
        return None;
    }
    let inner_start = raw.find('<')? + 1;
    let inner_end = raw.rfind('>')?;
    if inner_start >= inner_end {
        return None;
    }
    let mut rest = &raw[inner_start..inner_end];
    let lead_trim = rest.len() - rest.trim_start().len();
    let mut cursor = inner_start + lead_trim;
    rest = rest.trim_start();

    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric())
        .count();
    let tag_name = rest.get(..name_len)?;
    if !tag_name.eq_ignore_ascii_case("img") {
        return None;
    }
    if let Some(next) = rest.as_bytes().get(name_len)
        && !next.is_ascii_whitespace()
        && *next != b'/'
    {
        return None;
    }
    cursor += name_len;

    let mut src: Option<String> = None;
    let mut has_src = false;
    let mut alt = String::new();
    let mut sizing = PictureSizing::default();
    let mut alt_value_span = None;
    let mut src_value_span = None;

    while cursor < inner_end {
        let slice = &raw[cursor..inner_end];
        let ws = slice
            .bytes()
            .take_while(|b| b.is_ascii_whitespace() || *b == b'/')
            .count();
        cursor += ws;
        if cursor >= inner_end {
            break;
        }
        let attr_slice = &raw[cursor..inner_end];
        let attr_len = attr_slice
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            .count();
        if attr_len == 0 {
            cursor += attr_slice.chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let attr_name = &attr_slice[..attr_len];
        cursor += attr_len;

        let after_name = &raw[cursor..inner_end];
        let ws_eq = after_name.len() - after_name.trim_start().len();
        if !after_name[ws_eq..].starts_with('=') {
            cursor += ws_eq;
            continue;
        }
        cursor += ws_eq + 1;

        let val_slice = &raw[cursor..inner_end];
        let ws_val = val_slice.len() - val_slice.trim_start().len();
        cursor += ws_val;
        if cursor >= inner_end {
            break;
        }

        let (val_start, val_end, next_cursor) = match raw.as_bytes().get(cursor).copied() {
            Some(quote @ (b'"' | b'\'')) => {
                let start = cursor + 1;
                let close_rel = raw[start..inner_end].find(quote as char)?;
                let end = start + close_rel;
                (start, end, end + 1)
            }
            _ => {
                let end_rel = raw[cursor..inner_end]
                    .bytes()
                    .take_while(|b| !b.is_ascii_whitespace())
                    .count();
                let mut end = cursor + end_rel;
                if end == inner_end && end > cursor && raw.as_bytes()[end - 1] == b'/' {
                    end -= 1;
                }
                (cursor, end, end)
            }
        };
        cursor = next_cursor;
        let raw_val = &raw[val_start..val_end];
        if attr_name.eq_ignore_ascii_case("src") {
            has_src = true;
            let decoded = unescape_html_attr(raw_val).trim().to_owned();
            src = Some(decoded);
            src_value_span = Some(val_start..val_end);
        } else if attr_name.eq_ignore_ascii_case("alt") {
            alt = unescape_html_attr(raw_val);
            alt_value_span = Some(val_start..val_end);
        } else if attr_name.eq_ignore_ascii_case("width") {
            if sizing.width.is_none() {
                sizing.width = parse_css_px(raw_val);
            }
        } else if attr_name.eq_ignore_ascii_case("height") {
            if sizing.height.is_none() {
                sizing.height = parse_css_px(raw_val);
            }
        } else if attr_name.eq_ignore_ascii_case("style") {
            for decl in unescape_html_attr(raw_val).split(';') {
                let Some((k, v)) = decl.split_once(':') else {
                    continue;
                };
                let k = k.trim();
                if k.eq_ignore_ascii_case("zoom") {
                    sizing.zoom = parse_css_zoom(v);
                } else if k.eq_ignore_ascii_case("width") {
                    sizing.width = parse_css_px(v);
                } else if k.eq_ignore_ascii_case("height") {
                    sizing.height = parse_css_px(v);
                }
            }
        }
    }

    if !has_src && alt.is_empty() {
        return None;
    }

    Some(ParsedHtmlImg {
        src: src.unwrap_or_default(),
        alt,
        sizing,
        alt_value_span,
        src_value_span,
    })
}

pub(super) fn html_img_focus_range(raw: &str) -> Option<Span> {
    let parsed = parse_html_img(raw)?;
    parsed
        .alt_value_span
        .filter(|s| !s.is_empty())
        .or(parsed.src_value_span)
}

/// 在 HTML 文本中扫描所有 `<img ...>` 标签的相对字节区间。
fn find_html_img_tags(raw: &str) -> Vec<Span> {
    let mut tags = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = raw[i..].find('<') else {
            break;
        };
        let start = i + rel;
        let tail = &raw[start..];
        if tail.starts_with("<!--") {
            if let Some(end) = tail.find("-->") {
                i = start + end + 3;
                continue;
            }
            break;
        }
        let is_img = tail.len() >= 4
            && tail.as_bytes()[1..4].eq_ignore_ascii_case(b"img")
            && tail
                .as_bytes()
                .get(4)
                .is_some_and(|b| b.is_ascii_whitespace() || matches!(*b, b'/' | b'>'));
        if !is_img {
            i = start + 1;
            continue;
        }
        let mut quote: Option<u8> = None;
        let mut j = start + 4;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                tags.push(start..j + 1);
                j += 1;
                break;
            }
            j += 1;
        }
        i = j;
    }
    tags
}

/// 判断 HTML 片段除 `<img ...>` 与可选 `</img>` 外是否不包含其他可见内容或标签。
fn is_pure_html_images(source: &str, tags: &[Span]) -> bool {
    let mut pos = 0;
    for tag in tags {
        if !source[pos..tag.start].trim().is_empty() {
            return false;
        }
        pos = tag.end;
    }
    let tail = source[pos..].trim();
    tail.is_empty() || tail.eq_ignore_ascii_case("</img>")
}

/// 判断是否为 `<details ...>` 开标签（大小写不敏感，允许 `open` 等属性）。
fn is_details_open_tag(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 9 || !trimmed.ends_with('>') {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix('<') else {
        return false;
    };
    rest.len() >= 7
        && rest.as_bytes()[..7].eq_ignore_ascii_case(b"details")
        && matches!(rest.as_bytes().get(7), Some(b'>' | b' ' | b'\t'))
}

/// 判断是否为 Markdown 跨空行折叠块（`<details...>\n<summary>...</summary>` 或 `</details>`）外框行。
fn is_details_markdown_wrapper(source: &str) -> bool {
    let mut lines = source.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(first) = lines.next() else {
        return false;
    };
    if first.eq_ignore_ascii_case("</details>") {
        return lines.next().is_none();
    }
    if is_details_open_tag(first) {
        return match lines.next() {
            None => true,
            Some(second) => {
                let lower = second.to_ascii_lowercase();
                lower.starts_with("<summary")
                    && lower.ends_with("</summary>")
                    && lines.next().is_none()
            }
        };
    }
    false
}

/// 判断单行段落源码是否为独立成块的 HTML 容器或多媒体标签（如 `<video ...></video>`）。
fn is_standalone_block_html_paragraph(source: &str) -> bool {
    let trimmed = source.trim();
    if !trimmed.starts_with('<') || !trimmed.ends_with('>') || trimmed.starts_with("<!--") {
        return false;
    }
    let after_lt = &trimmed[1..];
    let name_len = after_lt
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    if name_len == 0 {
        return false;
    }
    let Some(next) = after_lt.as_bytes().get(name_len).copied() else {
        return false;
    };
    if !next.is_ascii_whitespace() && !matches!(next, b'>' | b'/') {
        return false;
    }
    let tag = &after_lt[..name_len];
    const BLOCK_OR_MEDIA_TAGS: &[&str] = &[
        "video", "audio", "iframe", "embed", "object", "svg", "div", "section", "article",
        "header", "footer", "main", "aside", "nav", "figure", "figcaption", "table", "center",
        "blockquote", "form", "fieldset",
    ];
    if !BLOCK_OR_MEDIA_TAGS.iter().any(|t| tag.eq_ignore_ascii_case(t)) {
        return false;
    }
    // 确认结尾为该标签的闭合标签或自闭合 `/>`，避免把段首偶发 `<video>` 误吞进整段。
    if trimmed.ends_with("/>") && trimmed.rfind('<') == Some(0) {
        return true;
    }
    let Some(close_start) = trimmed.rfind("</") else {
        return false;
    };
    let close_inner = trimmed[close_start + 2..trimmed.len() - 1].trim();
    close_inner.eq_ignore_ascii_case(tag)
}

/// 图片是否独占一行：整行去掉空白后就是图片语法本身。
///
/// Typora 区分块级与行内图片：块级按正文宽度居中，行内随文字排版。
/// 这里只看单行（跨行 alt 极少见），代价是跨行写法按行内处理。
fn picture_is_block(text: &str, range: &Span) -> bool {
    let Some(before) = text.get(..range.start) else {
        return false;
    };
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let Some(after) = text.get(range.end..) else {
        return false;
    };
    let line_end = after
        .find('\n')
        .map_or(text.len(), |index| range.end + index);
    let Some(line) = text.get(line_start..line_end) else {
        return false;
    };
    let Some(token) = text.get(range.clone()) else {
        return false;
    };
    !token.trim().is_empty() && line.trim() == token.trim()
}

pub(super) fn link_label_end(source: &str) -> Option<usize> {
    let mut depth = 0;
    let mut escaped = false;
    for (index, ch) in source.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// 只扫描已解析的完整链接尾部，保留目标地址中转义符的源码位置。
fn extract_inline_link_url(tail: &str, tail_start: usize) -> Option<Span> {
    let inside = tail.strip_prefix("](")?.strip_suffix(')')?;
    let trimmed = inside.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
    let start = tail_start + 2 + inside.len() - trimmed.len();
    let (start, len) = if let Some(angled) = trimmed.strip_prefix('<') {
        let mut escaped = false;
        let len = angled.bytes().position(|byte| {
            let close = byte == b'>' && !escaped;
            escaped = byte == b'\\' && !escaped;
            close
        })?;
        (start + 1, len)
    } else {
        let len = trimmed.bytes().take_while(|byte| !byte.is_ascii_whitespace()).count();
        (start, len)
    };
    (len > 0).then_some(start..start + len)
}

/// 解析脚注定义首行 `[^label]: content` 的起止标记与正文区间。
fn parse_footnote_def_header(
    text: &str,
    start: usize,
    end: usize,
) -> Option<(Span, Span, Span, Span)> {
    let raw = text.get(start..end)?;
    let first_line_len = raw.find('\n').unwrap_or(raw.len());
    let first_line = raw[..first_line_len].trim_end_matches('\r');
    let lead = first_line.bytes().take_while(|&b| b == b' ').count();
    if lead > 3 || !first_line[lead..].starts_with("[^") {
        return None;
    }
    let after_open = lead + 2;
    let colon_rel = first_line[after_open..].find("]:")?;
    let colon_start = after_open + colon_rel;
    let open = start + lead..start + after_open;
    let label = start + after_open..start + colon_start;
    let close = start + colon_start..start + colon_start + 2;
    let trimmed_end = start + raw.trim_end_matches(['\r', '\n']).len();
    let after_colon = start + colon_start + 2;
    let ws = text
        .get(after_colon..trimmed_end)
        .map_or(0, |s| s.bytes().take_while(|&b| matches!(b, b' ' | b'\t')).count());
    let content_start = (after_colon + ws).min(trimmed_end);
    Some((open, label, close, content_start..trimmed_end))
}

/// 计算缩进代码块单行前导的 CommonMark 语法缩进字节数（最多 4 列，Tab 按 4 列对齐）。
pub(super) fn indented_code_prefix_len(line: &str) -> usize {
    let mut cols = 0usize;
    let mut bytes = 0usize;
    for b in line.bytes() {
        if cols >= 4 {
            break;
        }
        match b {
            b' ' => {
                cols += 1;
                bytes += 1;
            }
            b'\t' => {
                bytes += 1;
                break;
            }
            _ => break,
        }
    }
    bytes
}

/// 统计前缀字符串的显示列数（Tab 按 4 列对齐）。
fn display_indent_cols(prefix: &str) -> usize {
    let mut cols = 0usize;
    for b in prefix.bytes() {
        match b {
            b'\t' => cols += 4 - (cols % 4),
            _ => cols += 1,
        }
    }
    cols
}

/// 在实时编辑模式下，若 `editing_line` 位于缩进代码块末尾的纯缩进续行（如 `    `、`>     `、`      `）上，
/// 临时将缩进代码块延伸至该行（含中间空行/纯引用空行），防止 CommonMark §4.4 裁掉末尾空行导致回车跳出卡片。
fn extend_indented_code_for_editing_line(
    text: &str,
    starts: &[usize],
    editing_line: Option<usize>,
    result: &mut Markdown,
    blocks: &mut [Block],
) {
    let Some(edit_line) = editing_line else {
        return;
    };
    if edit_line >= starts.len() {
        return;
    }
    let line_end_no_eol = |line: usize| -> usize {
        let ls = starts[line];
        let raw_end = if line + 1 < starts.len() {
            starts[line + 1]
        } else {
            text.len()
        };
        ls + text[ls..raw_end].trim_end_matches(['\r', '\n']).len()
    };

    let Some(cb_idx) = result.code_blocks.iter().rposition(|cb| {
        !cb.fenced && line_of(starts, cb.range.end.saturating_sub(1).max(cb.range.start)) < edit_line
    }) else {
        return;
    };

    // 确保编辑行与目标缩进代码块之间没有其他代码块。
    let prev_last_line = {
        let cb = &result.code_blocks[cb_idx];
        line_of(starts, cb.range.end.saturating_sub(1).max(cb.range.start))
    };
    if result.code_blocks.iter().enumerate().any(|(i, other)| {
        i != cb_idx && {
            let start_line = line_of(starts, other.range.start);
            start_line > prev_last_line && start_line <= edit_line
        }
    }) {
        return;
    }

    let (old_range, first_line) = {
        let cb = &result.code_blocks[cb_idx];
        (cb.range.clone(), line_of(starts, cb.range.start))
    };
    // 当首行起点已归一化到行首（如 `- item\n\n      line1`）时，从首行隐藏块标记反推真实容器 + 代码列宽。
    let open_prefix = if old_range.start > starts[first_line] {
        text.get(starts[first_line]..old_range.start).unwrap_or("")
    } else {
        result
            .markers
            .iter()
            .filter(|m| m.block && m.owner == old_range && m.token.start == starts[first_line])
            .map(|m| m.token.end)
            .max()
            .and_then(|end| text.get(starts[first_line]..end))
            .unwrap_or("")
    };
    let container_quotes = open_prefix.bytes().filter(|&b| b == b'>').count();
    let in_container = container_quotes > 0
        || blocks.iter().any(|b| {
            matches!(
                b.kind,
                BlockKind::ListItem { .. } | BlockKind::Quote | BlockKind::FootnoteDef
            ) && b.range.start <= old_range.start
                && b.range.end >= old_range.end
        });
    let target_col = if in_container {
        display_indent_cols(open_prefix).max(4)
    } else {
        4
    };

    let mut new_marks: Vec<Span> = Vec::new();
    for line in (prev_last_line + 1)..=edit_line {
        let ls = starts[line];
        let le = line_end_no_eol(line);
        let body = &text[ls..le];
        let hide = if in_container {
            nested_code_line_prefix_len(body, container_quotes, target_col)
        } else {
            indented_code_prefix_len(body)
        };
        if !body[hide..].trim().is_empty() {
            return;
        }
        if line == edit_line {
            let line_quotes = body[..hide].bytes().filter(|&b| b == b'>').count();
            if line_quotes < container_quotes || display_indent_cols(&body[..hide]) < target_col {
                return;
            }
        }
        if hide > 0 {
            new_marks.push(ls..ls + hide);
        }
    }

    let new_end = line_end_no_eol(edit_line);
    if new_end <= old_range.end {
        return;
    }

    // 同步扩充代码块自身、隐藏标记 owner、样式与外层容器块终点。
    let new_range = old_range.start..new_end;
    result.code_blocks[cb_idx].range.end = new_end;
    result.code_blocks[cb_idx].content.end = new_end;
    for mark in &mut result.markers {
        if mark.owner == old_range {
            mark.owner = new_range.clone();
        }
    }
    for span in new_marks {
        result.markers.push(Mark {
            owner: new_range.clone(),
            token: span,
            block: true,
            hard_break: None,
        });
    }
    for style in &mut result.styles {
        if style.style == Style::Code && style.range == old_range {
            style.range.end = new_end;
        }
    }
    for block in blocks.iter_mut() {
        if block.kind == BlockKind::Code && block.range == old_range {
            block.range.end = new_end;
            block.last_line = edit_line;
        } else if matches!(
            block.kind,
            BlockKind::Quote
                | BlockKind::List { .. }
                | BlockKind::ListItem { .. }
                | BlockKind::FootnoteDef
        ) && block.range.start <= old_range.start
            && block.range.end >= old_range.end
            && block.last_line == prev_last_line
        {
            let prev_block_range = block.range.clone();
            block.range.end = new_end;
            block.last_line = edit_line;
            for q in &mut result.quotes {
                if *q == prev_block_range {
                    q.end = new_end;
                }
            }
            for item in &mut result.items {
                if *item == prev_block_range {
                    item.end = new_end;
                }
            }
        }
    }
}

/// 计算嵌套在引用/列表内的围栏代码块正文单行前导需要隐藏的容器前缀字节数。
pub(crate) fn nested_code_line_prefix_len(
    line: &str,
    container_quotes: usize,
    open_col: usize,
) -> usize {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut cols = 0usize;
    let mut seen_quotes = 0usize;
    while seen_quotes < container_quotes && pos < bytes.len() {
        let mut scan = pos;
        let mut scan_cols = cols;
        while scan < bytes.len() {
            match bytes[scan] {
                b' ' => {
                    scan += 1;
                    scan_cols += 1;
                }
                b'\t' => {
                    scan += 1;
                    scan_cols += 4 - (scan_cols % 4);
                }
                _ => break,
            }
        }
        let ws_cols = scan_cols - cols;
        // 顶层引用只允许 <= 3 列前导空白；嵌套在列表项内的引用（如 `10. > `）允许在 `open_col` 范围内跳过列表缩进。
        let ws_ok = ws_cols <= 3 || scan_cols <= open_col;
        if !ws_ok || bytes.get(scan) != Some(&b'>') {
            break;
        }
        pos = scan + 1;
        cols = scan_cols + 1;
        if let Some(&after) = bytes.get(pos) {
            if after == b' ' {
                pos += 1;
                cols += 1;
            } else if after == b'\t' {
                pos += 1;
                cols += 4 - (cols % 4);
            }
        }
        seen_quotes += 1;
    }
    if seen_quotes < container_quotes {
        return pos;
    }
    while cols < open_col && pos < bytes.len() {
        match bytes[pos] {
            b' ' => {
                pos += 1;
                cols += 1;
            }
            b'\t' => {
                let next_cols = cols + (4 - (cols % 4));
                if next_cols <= open_col {
                    pos += 1;
                    cols = next_cols;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    pos
}

/// 解析引用式链接定义 `[label]: dest "title"` 的各子区间。
fn parse_link_def(text: &str, start: usize, end: usize) -> Option<LinkDefSpan> {
    let raw = text.get(start..end)?;
    let lead = raw.bytes().take_while(|&b| b == b' ').count();
    if lead > 3 || !raw[lead..].starts_with('[') {
        return None;
    }
    let label_rel_end = link_label_end(&raw[lead..])?;
    let colon_rel = lead + label_rel_end + 1;
    if raw.as_bytes().get(colon_rel) != Some(&b':') {
        return None;
    }
    let open = start + lead..start + lead + 1;
    let label = start + lead + 1..start + lead + label_rel_end;
    if text[label.clone()].trim().is_empty() {
        return None;
    }
    let close = start + lead + label_rel_end..start + colon_rel + 1;
    let mut cursor = colon_rel + 1;
    let after_colon = raw.get(cursor..)?;
    cursor += after_colon
        .bytes()
        .take_while(|b| b.is_ascii_whitespace())
        .count();
    let rest = raw.get(cursor..)?;
    if rest.is_empty() {
        return None;
    }
    let (dest_start_rel, dest_end_rel) = if rest.starts_with('<') {
        let gt = rest[1..].find('>')?;
        (cursor, cursor + gt + 2)
    } else {
        let len = rest
            .bytes()
            .take_while(|b| !b.is_ascii_whitespace())
            .count();
        (cursor, cursor + len)
    };
    if dest_end_rel <= dest_start_rel {
        return None;
    }
    let dest = start + dest_start_rel..start + dest_end_rel;
    let dest_str = text[dest.clone()].trim_matches(|c| c == '<' || c == '>');
    let is_data_url = dest_str
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
        && dest_str.len() > 64;

    let tail = raw.get(dest_end_rel..)?;
    let tail_ws = tail
        .bytes()
        .take_while(|b| b.is_ascii_whitespace())
        .count();
    let title_slice = tail.get(tail_ws..)?;
    let tail_trimmed = title_slice.trim_end();
    let title = if tail_trimmed.is_empty() {
        None
    } else if let Some(close_byte) = match tail_trimmed.as_bytes()[0] {
        b'"' => Some(b'"'),
        b'\'' => Some(b'\''),
        b'(' => Some(b')'),
        _ => None,
    } {
        if tail_trimmed.len() >= 2 && tail_trimmed.as_bytes().last() == Some(&close_byte) {
            let title_start = start + dest_end_rel + tail_ws;
            let title_end = title_start + tail_trimmed.len();
            Some(title_start..title_end)
        } else {
            return None;
        }
    } else {
        return None;
    };

    Some(LinkDefSpan {
        range: start..end,
        open,
        label,
        close,
        dest,
        title,
        is_data_url,
    })
}

/// 从被 `pulldown-cmark` 合并进段落的续行中拆分出独立的引用链接定义与脚注定义。
fn split_swallowed_defs(
    text: &str,
    starts: &[usize],
    blocks: &mut Vec<Block>,
    result: &mut Markdown,
) {
    let protected = merge_spans(
        blocks
            .iter()
            .filter(|b| {
                matches!(
                    b.kind,
                    BlockKind::Code
                        | BlockKind::Html
                        | BlockKind::Math
                        | BlockKind::Table
                        | BlockKind::FrontMatter
                        | BlockKind::FootnoteDef
                )
            })
            .map(|b| b.range.clone())
            .collect(),
    );
    let mut existing_fn_starts: std::collections::HashSet<usize> = result
        .footnote_defs
        .iter()
        .map(|d| d.range.start)
        .collect();
    let mut existing_link_starts: std::collections::HashSet<usize> =
        result.link_defs.iter().map(|d| d.range.start).collect();

    let mut extracted_link_ranges: Vec<Span> = Vec::new();
    let mut new_blocks: Vec<Block> = Vec::with_capacity(blocks.len());
    let mut changed = false;

    for block in blocks.drain(..) {
        let is_splittable = block.kind == BlockKind::Paragraph
            && block.first_line < block.last_line
            && !enclosed_by_merged(&protected, &block.range);
        if !is_splittable {
            new_blocks.push(block);
            continue;
        }

        enum LineDef {
            Plain,
            Link(LinkDefSpan),
            Footnote(FootnoteDefSpan),
        }

        let mut line_defs: Vec<(usize, usize, usize, usize, LineDef)> = Vec::new();
        let mut any_def = false;
        for line_ix in block.first_line..=block.last_line {
            let line_start = starts[line_ix].max(block.range.start);
            let raw_end = starts
                .get(line_ix + 1)
                .copied()
                .unwrap_or(text.len())
                .min(block.range.end);
            let trimmed_end = text
                .get(line_start..raw_end)
                .map_or(raw_end, |s| line_start + s.trim_end_matches(['\r', '\n']).len());

            let item = if !existing_fn_starts.contains(&line_start)
                && let Some((open_span, label_span, close_span, content_span)) =
                    parse_footnote_def_header(text, line_start, trimmed_end)
            {
                any_def = true;
                existing_fn_starts.insert(line_start);
                let key = normalize_footnote_key(&text[label_span.clone()]);
                LineDef::Footnote(FootnoteDefSpan {
                    range: line_start..content_span.end.max(close_span.end),
                    open: open_span,
                    label: label_span,
                    close: close_span,
                    content: content_span,
                    key,
                })
            } else if !existing_link_starts.contains(&line_start)
                && let Some(def) = parse_link_def(text, line_start, trimmed_end)
            {
                any_def = true;
                existing_link_starts.insert(line_start);
                LineDef::Link(def)
            } else {
                LineDef::Plain
            };
            line_defs.push((line_ix, line_start, raw_end, trimmed_end, item));
        }

        if !any_def {
            new_blocks.push(block);
            continue;
        }
        changed = true;
        let mut plain_start: Option<(usize, usize)> = None;
        let mut plain_end: Option<(usize, usize)> = None;
        let flush_plain = |new_blocks: &mut Vec<Block>,
                           p_start: &mut Option<(usize, usize)>,
                           p_end: &mut Option<(usize, usize)>| {
            if let (Some((fl, rs)), Some((ll, re))) = (p_start.take(), p_end.take()) {
                new_blocks.push(Block {
                    range: rs..re,
                    first_line: fl,
                    last_line: ll,
                    kind: BlockKind::Paragraph,
                });
            }
        };

        for (line_ix, line_start, raw_end, trimmed_end, item) in line_defs {
            match item {
                LineDef::Plain => {
                    plain_start.get_or_insert((line_ix, line_start));
                    plain_end = Some((line_ix, trimmed_end));
                }
                LineDef::Link(def) => {
                    flush_plain(&mut new_blocks, &mut plain_start, &mut plain_end);
                    extracted_link_ranges.push(def.range.clone());
                    result.link_defs.push(def);
                    new_blocks.push(Block {
                        range: line_start..raw_end,
                        first_line: line_ix,
                        last_line: line_ix,
                        kind: BlockKind::LinkDef,
                    });
                }
                LineDef::Footnote(def) => {
                    flush_plain(&mut new_blocks, &mut plain_start, &mut plain_end);
                    result.footnote_defs.push(def);
                    new_blocks.push(Block {
                        range: line_start..raw_end,
                        first_line: line_ix,
                        last_line: line_ix,
                        kind: BlockKind::FootnoteDef,
                    });
                }
            }
        }
        flush_plain(&mut new_blocks, &mut plain_start, &mut plain_end);
    }

    *blocks = new_blocks;
    if changed && !extracted_link_ranges.is_empty() {
        let merged = merge_spans(extracted_link_ranges);
        result.links.retain(|l| !overlaps_merged(&merged, &l.range));
        result.styles.retain(|s| !overlaps_merged(&merged, &s.range));
        result.markers.retain(|m| !overlaps_merged(&merged, &m.token));
        result
            .replacements
            .retain(|r| !overlaps_merged(&merged, &r.range));
        result.emojis.retain(|e| !overlaps_merged(&merged, &e.range));
        result.abbrs.retain(|a| !overlaps_merged(&merged, &a.range));
        result.rubies.retain(|r| !overlaps_merged(&merged, &r.range));
        result
            .pictures
            .retain(|p| !overlaps_merged(&merged, &p.range));
        result
            .footnote_refs
            .retain(|f| !overlaps_merged(&merged, &f.range));
    }
}

pub(super) fn pulldown_options(markdown_options: MarkdownOptions) -> Options {
    let mut options = Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES;
    // pulldown-cmark 0.13 中 ENABLE_GFM 仅控制 GitHub 风格警报框（`> [!NOTE]` 等）。
    if markdown_options.alert {
        options |= Options::ENABLE_GFM;
    }
    if markdown_options.superscript {
        options |= Options::ENABLE_SUPERSCRIPT;
    }
    if markdown_options.subscript {
        options |= Options::ENABLE_SUBSCRIPT;
    }
    options
}

impl Markdown {
    pub fn parse(text: &str) -> Self {
        Self::parse_with(text, MarkdownOptions::default())
    }

    pub fn parse_with(text: &str, options: MarkdownOptions) -> Self {
        Self::parse_live(text, options, None)
    }

    /// 带编辑行守护的 Live 解析：隔离孤立未闭合围栏，并在 `editing_line` 上阻止 Setext / `$$` 早产。
    pub fn parse_live(
        text: &str,
        options: MarkdownOptions,
        editing_line: Option<usize>,
    ) -> Self {
        Self::parse_fragment(text, true, options, editing_line)
    }

    pub(super) fn parse_fragment(
        text: &str,
        document_start: bool,
        markdown_options: MarkdownOptions,
        editing_line: Option<usize>,
    ) -> Self {
        let mut result = Self::default();
        let options = pulldown_options(markdown_options);
        let starts = line_starts(text);
        let mut heading: Option<Heading> = None;
        let mut picture: Option<Picture> = None;
        let mut link: Option<Link> = None;
        let mut blocks: Vec<Block> = Vec::new();
        let mut table_cells: Vec<Span> = Vec::new();
        let mut open: Vec<(BlockKind, usize)> = Vec::new();
        let mut lists: Vec<OpenList> = Vec::new();
        let mut html_stack = Vec::new();
        let mut raw_inline_html: Vec<Span> = Vec::new();
        let mut in_raw_html_block = false;
        let mut in_raw_html_paragraph = false;
        // 跟踪正在解析的脚注定义（首行号、首段消耗状态），对齐 Typora 单块模型。
        let mut active_fn_def: Option<(usize, usize, Option<usize>)> = None;
        // 单独识别文档头，使刚创建的空块和以空行起始的元数据也能编辑。
        let mut front_matter_body = None;
        let mut offset = 0;
        if document_start && let Some((body_start, close_start)) = front_matter_bounds(text) {
            let close_len = text[close_start..]
                .find('\n')
                .map_or(text.len() - close_start, |i| i + 1);
            offset = close_start + close_len;
            front_matter_body = Some(text[body_start..close_start].trim_end_matches(['\r', '\n']));
            let block = 0..offset;
            let fences = [
                0..text[..body_start].trim_end_matches('\n').len(),
                close_start
                    ..close_start + text[close_start..offset].trim_end_matches(['\r', '\n']).len(),
            ];
            add_block_marks(&mut result, &block, fences.clone());
            result.front_matter_lines.extend(fences);
            result.styles.push(Styled {
                range: block.clone(),
                style: Style::FrontMatter,
            });
            result.front_matter = Some(block);
            push_block(&mut blocks, BlockKind::FrontMatter, 0, offset, &starts);
        }
        let base_line = line_of(&starts, offset);
        let guarded =
            super::guard::prepare_fences_and_edit_line(text, offset, base_line, editing_line);
        result.pending_fences = guarded.pending_fences;
        let html_prep = super::html_block::prepare_html_blocks(
            guarded.masked.as_ref(),
            offset,
            &guarded.closed_code_ranges,
        );
        let (table_input, table_break_map) = super::guard::inject_table_break_sentinels(
            html_prep.masked.as_ref(),
            &guarded.closed_code_ranges,
            options,
            markdown_options.inline_math,
        );
        let shifted_closed_code_ranges =
            table_break_map.shift_line_ranges(&guarded.closed_code_ranges);
        let shifted_skip_math_line = guarded
            .skip_math_line
            .map(|l| table_break_map.shift_line(l));
        let (masked, mut math) = super::math::prepare(
            table_input.as_ref(),
            0,
            options,
            super::math::MathParseOptions::from(markdown_options),
            shifted_skip_math_line,
        );
        for formula in &mut math {
            for span in [
                &mut formula.range,
                &mut formula.content,
                &mut formula.open,
                &mut formula.close,
            ] {
                let mapped = html_prep.map.map_span(table_break_map.map_span(span.clone()));
                span.start = offset + mapped.start;
                span.end = offset + mapped.end;
            }
        }
        result.math = math;
        for formula in &result.math {
            if formula.kind == MathKind::Display {
                push_block(&mut blocks, BlockKind::Math, formula.range.start, formula.range.end, &starts);
            }
        }
        let mut math_prefix_marks = Vec::new();
        for formula in result.math.iter().filter(|m| m.kind == MathKind::Display) {
            let start = starts[line_of(&starts, formula.open.start)];
            let prefix = &text[start..formula.open.start];
            if !formula.has_display_container(prefix) {
                continue;
            }
            let mut pos = formula.content.start;
            for line in text[formula.content.clone()].split_inclusive('\n') {
                let hide = formula.display_body_prefix_len(prefix, line);
                if hide > 0 {
                    math_prefix_marks.push((formula.range.clone(), pos..pos + hide));
                }
                pos += line.len();
            }
        }
        for (owner, token) in math_prefix_marks {
            add_block_marks(&mut result, &owner, [token]);
        }
        let (parser_input, sentinel_map) = super::guard::inject_empty_list_sentinels(
            masked.as_ref(),
            shifted_closed_code_ranges.as_ref(),
            options,
        );
        // 编辑守护、HTML 掩码、表格收束哨兵和列表占位符会改变事件流，只有常规解析可以直接复用事件统计词数。
        let mut word_collector = (editing_line.is_none()
            && matches!(html_prep.masked, Cow::Borrowed(_))
            && matches!(table_input, Cow::Borrowed(_))
            && matches!(parser_input, Cow::Borrowed(_)))
        .then(|| {
            let mut collector = VisibleWordCollector::new(markdown_options.code_block_math);
            if let Some(body) = front_matter_body {
                collector.push_piece(body);
                collector.mark_sep();
            }
            collector
        });
        let parser = Parser::new_ext(parser_input.as_ref(), options);
        // 引用定义由解析器收集，不出现在普通事件流中。
        for (_, def) in parser.reference_definitions().iter() {
            let mapped = html_prep.map.map_span(
                table_break_map.map_span(sentinel_map.map_span(def.span.clone())),
            );
            let def_start = offset + mapped.start;
            let def_end = offset + mapped.end;
            let trimmed_end = text
                .get(def_start..def_end)
                .map_or(def_end, |s| def_start + s.trim_end_matches(['\r', '\n']).len());
            // `[^label]: ...` / `[^]: ...` 属于脚注定义，不归入引用链接定义。
            let is_footnote_def = parse_footnote_def_header(text, def_start, trimmed_end).is_some();
            if !is_footnote_def
                && let Some(parsed_def) = parse_link_def(text, def_start, trimmed_end)
            {
                result.link_defs.push(parsed_def);
                push_block(&mut blocks, BlockKind::LinkDef, def_start, def_end, &starts);
            } else {
                push_block(&mut blocks, BlockKind::Paragraph, def_start, def_end, &starts);
            }
        }
        let mut cjk_cursor = CjkEmphasisCursor {
            pre_styles_len: result.styles.len(),
            pre_markers_len: result.markers.len(),
            style_ix: result.styles.len(),
            marker_ix: result.markers.len(),
        };
        let mut literal_run: Option<Span> = None;
        let mut skip_sentinel_paragraph = false;
        for (event, raw_range) in parser.into_offset_iter() {
            let mapped_sentinel = sentinel_map.map_span(raw_range.clone());
            let is_pure_sentinel = raw_range.start < raw_range.end && mapped_sentinel.is_empty();
            if skip_sentinel_paragraph {
                if matches!(event, Event::End(TagEnd::Paragraph)) {
                    skip_sentinel_paragraph = false;
                }
                continue;
            }
            if is_pure_sentinel {
                if matches!(event, Event::Start(Tag::Paragraph)) {
                    skip_sentinel_paragraph = true;
                }
                continue;
            }
            let mapped_table_break = table_break_map.map_span(mapped_sentinel.clone());
            if raw_range.start < raw_range.end && mapped_table_break.is_empty() {
                continue;
            }
            let mapped = html_prep.map.map_span(mapped_table_break);
            let range = offset + mapped.start..offset + mapped.end;
            if let Some(collector) = &mut word_collector {
                collector.feed_event(&event, &range, text, &result.math);
            }
            if in_raw_html_paragraph {
                if matches!(event, Event::End(TagEnd::Paragraph)) {
                    in_raw_html_paragraph = false;
                }
                continue;
            }
            // 只在连续的普通文本事件内补识别标签，代码、链接目标和块边界均隔开处理。
            let literal = matches!(&event, Event::Text(value) if text.get(range.clone()) == Some(value.as_ref()))
                && !matches!(open.last(), Some((BlockKind::Code | BlockKind::FrontMatter, _)));
            if literal_run
                .as_ref()
                .is_some_and(|run| !literal || run.end != range.start)
                && let Some(run) = literal_run.take()
            {
                scan_cjk_emphasis(text, run, &mut cjk_cursor, &mut result);
            }
            if literal {
                literal_run.get_or_insert_with(|| range.clone()).end = range.end;
            }
            // 语义事件范围可能覆盖整个元素。只有通过原文校验的定界符才可隐藏。
            let Some(source) = text.get(range.clone()) else {
                continue;
            };
            let style = match event {
                Event::Start(Tag::Heading { level, .. }) => {
                    let level = level as u8;
                    open.push((BlockKind::Heading(level), range.start));
                    let mut underline = None;
                    heading = Some(Heading {
                        range: range.clone(),
                        level,
                        title: String::new(),
                        underline: None,
                    });
                    let trimmed = source.trim_start_matches(' ');
                    let offset = range.start + source.len() - trimmed.len();
                    let leading = trimmed.bytes().take_while(|b| *b == b'#').count();
                    if leading == level as usize {
                        let end = offset
                            + leading
                            + trimmed[leading..]
                                .bytes()
                                .take_while(|b| matches!(b, b' ' | b'\t'))
                                .count();
                        let tail = source.trim_end_matches([' ', '\t', '\r', '\n']);
                        let hashes = tail.bytes().rev().take_while(|b| *b == b'#').count();
                        let closing = tail.len() - hashes;
                        add_block_marks(&mut result, &range, [offset..end]);
                        if hashes > 0
                            && closing > end - range.start
                            && tail.as_bytes()[closing - 1].is_ascii_whitespace()
                        {
                            add_block_marks(
                                &mut result,
                                &range,
                                [range.start + closing - 1..range.start + tail.len()],
                            );
                        }
                    } else if let Some(i) = source.trim_end_matches(['\r', '\n']).rfind('\n') {
                        // Setext 标题：下划线并入标题块，渲染时按零高度行处理。
                        let line = range.start + i + 1
                            ..range.start + source.trim_end_matches(['\r', '\n']).len();
                        add_block_marks(&mut result, &range, [line.clone()]);
                        result.setext_lines.push(line.clone());
                        underline = Some(line);
                    }
                    if let Some(value) = heading.as_mut() {
                        value.underline = underline;
                    }
                    Some(Style::Heading(level))
                }
                Event::End(TagEnd::Heading(_)) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    if let Some(value) = heading.take() {
                        result.headings.push(value);
                    }
                    None
                }
                // `*` / `**` / `_` / `__` 统一由 `scan_typora_emphasis` 按 Typora 规则解析。
                Event::Start(Tag::Emphasis | Tag::Strong) => None,
                Event::Start(Tag::Strikethrough) => {
                    let count = source.bytes().take_while(|b| *b == b'~').count();
                    if let Some(tokens) = paired(text, &range, count, b"~") {
                        add_marks(&mut result, &range, tokens);
                    }
                    Some(Style::Strike)
                }
                Event::Code(code) => {
                    let count = source.bytes().take_while(|b| *b == b'\x60').count();
                    if let Some(tokens) = paired(text, &range, count, b"\x60") {
                        add_marks(&mut result, &range, tokens);
                    }
                    if let Some(heading) = &mut heading {
                        heading.title.push_str(&code);
                    }
                    if let Some(picture) = &mut picture {
                        picture.alt.push_str(&code);
                    }
                    if let Some(link) = &mut link {
                        link.label.push_str(&code);
                    }
                    Some(Style::Code)
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    let language = match &kind {
                        CodeBlockKind::Fenced(info) => info
                            .split_whitespace()
                            .next()
                            .map(|word| word.trim_start_matches('{').trim_end_matches('}'))
                            .filter(|word| !word.is_empty())
                            .map(str::to_owned),
                        CodeBlockKind::Indented => None,
                    };
                    let mut block_range = range.clone();
                    let mut fenced = false;
                    let mut open_line = range.start..range.start;
                    let mut info_span = range.start..range.start;
                    let mut content = range.clone();
                    let mut close_line = None;
                    if matches!(kind, CodeBlockKind::Indented) {
                        // pulldown-cmark 将缩进代码块起点落在首行容器前缀与 4 列语法缩进之后。
                        let first_line_idx = line_of(&starts, range.start);
                        let first_line_start = starts[first_line_idx];
                        let open_prefix_slice =
                            text.get(first_line_start..range.start).unwrap_or("");
                        let container_quotes = open_prefix_slice
                            .bytes()
                            .filter(|&b| b == b'>')
                            .count();
                        let open_col = display_indent_cols(open_prefix_slice);
                        let in_container = container_quotes > 0
                            || open.iter().any(|(k, _)| {
                                matches!(
                                    k,
                                    BlockKind::ListItem { .. }
                                        | BlockKind::Quote
                                        | BlockKind::FootnoteDef
                                )
                            });
                        if text
                            .get(first_line_start..range.start)
                            .is_some_and(|lead| lead.bytes().all(|b| matches!(b, b' ' | b'\t')))
                        {
                            block_range.start = first_line_start;
                        }
                        content = block_range.clone();
                        // 在实时模式下隐藏缩进代码块每行前导的容器前缀（若嵌套）与 4 列语法缩进，
                        // 并避免在首行起点已跳过前缀时误吞首行自身的字面代码缩进。
                        let mut pos = block_range.start;
                        if let Some(full) = text.get(block_range.clone()) {
                            for (rel_idx, raw_line) in full.split_inclusive('\n').enumerate() {
                                let body = raw_line.trim_end_matches(['\r', '\n']);
                                let hide = if rel_idx == 0 && pos != first_line_start {
                                    0
                                } else if in_container {
                                    nested_code_line_prefix_len(body, container_quotes, open_col)
                                } else {
                                    indented_code_prefix_len(body)
                                };
                                if hide > 0 {
                                    add_block_marks(
                                        &mut result,
                                        &block_range,
                                        [pos..pos + hide],
                                    );
                                }
                                pos += raw_line.len();
                            }
                        }
                    } else if matches!(kind, CodeBlockKind::Fenced(_)) {
                        fenced = true;
                        let open_line_start = starts[line_of(&starts, range.start)];
                        let open_prefix_len = range.start.saturating_sub(open_line_start);
                        let open_prefix_slice =
                            text.get(open_line_start..range.start).unwrap_or("");
                        // 仅当开围栏前面全是空白/引用标记时视为嵌套容器前缀。
                        let container_quotes = open_prefix_slice
                            .bytes()
                            .filter(|&b| b == b'>')
                            .count();
                        let open_col = display_indent_cols(open_prefix_slice);
                        let mut lines = source.split_inclusive('\n');
                        if let Some(first) = lines.next() {
                            let first_body = first.trim_end_matches(['\r', '\n']);
                            open_line = range.start..range.start + first_body.len();
                            let leading = first_body.bytes().take_while(|b| *b == b' ').count();
                            let marker = first_body.as_bytes().get(leading).copied();
                            let length = first_body[leading..]
                                .bytes()
                                .take_while(|ch| Some(*ch) == marker)
                                .count();
                            let after_fence = (leading + length).min(first_body.len());
                            info_span =
                                (range.start + after_fence)..(range.start + first_body.len());
                            let content_start = (range.start + first.len()).min(range.end);
                            let mut content_end = range.end;
                            if let Some(last) = lines.last() {
                                let last_offset = range.end - last.len();
                                let last_body = last.trim_end_matches(['\r', '\n']);
                                let last_prefix = if container_quotes > 0 {
                                    nested_code_line_prefix_len(
                                        last_body,
                                        container_quotes,
                                        open_col,
                                    )
                                } else {
                                    0
                                };
                                let closing = last_body[last_prefix..].trim();
                                if length >= 3
                                    && closing.len() >= length
                                    && closing.bytes().all(|ch| Some(ch) == marker)
                                {
                                    close_line = Some(
                                        last_offset..last_offset + last_body.len(),
                                    );
                                    content_end = last_offset.max(content_start);
                                }
                            }
                            content = content_start..content_end;
                            // 仅当围栏代码块真正嵌套在引用/列表/脚注容器内时，才隐藏每行正文前导的容器前缀与续行缩进；
                            // 顶层围栏误带 1–3 个前导空格时不隐藏正文前导空格，消除实时与源码模式的缩进割裂。
                            let in_container = container_quotes > 0
                                || open.iter().any(|(k, _)| {
                                    matches!(
                                        k,
                                        BlockKind::ListItem { .. }
                                            | BlockKind::Quote
                                            | BlockKind::FootnoteDef
                                    )
                                });
                            if in_container
                                && open_prefix_len > 0
                                && content.start < content.end
                                && let Some(body_slice) = text.get(content.clone())
                            {
                                let mut pos = content.start;
                                for raw_line in body_slice.split_inclusive('\n') {
                                    let line_body = raw_line.trim_end_matches(['\r', '\n']);
                                    let hide = nested_code_line_prefix_len(
                                        line_body,
                                        container_quotes,
                                        open_col,
                                    );
                                    if hide > 0 {
                                        add_block_marks(
                                            &mut result,
                                            &block_range,
                                            [pos..pos + hide],
                                        );
                                    }
                                    pos += raw_line.len();
                                }
                            }
                        }
                    }
                    open.push((BlockKind::Code, block_range.start));
                    result.code_blocks.push(CodeBlock {
                        range: block_range.clone(),
                        fenced,
                        language,
                        open_line,
                        info_span,
                        content,
                        close_line,
                    });
                    result.styles.push(Styled {
                        range: block_range,
                        style: Style::Code,
                    });
                    None
                }
                Event::End(TagEnd::CodeBlock) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::BlockQuote(kind)) => {
                    let outer_quotes = open
                        .iter()
                        .filter(|(k, _)| *k == BlockKind::Quote)
                        .count();
                    if let Some(bq_kind) = kind {
                        let first_line = source.split('\n').next().unwrap_or(source);
                        if let Some(pos) = first_line.find("[!")
                            && let Some(end_rel) = first_line[pos..].find(']')
                        {
                            let tag_span =
                                (range.start + pos)..(range.start + pos + end_rel + 1);
                            result.alerts.push(AlertSpan {
                                quote: range.clone(),
                                tag: tag_span.clone(),
                                kind: map_block_quote_kind(bq_kind),
                            });
                            // 将 `[!KIND]` 作为行内可展开标记，光标进入或点击标题行时可原地修改类型。
                            let owner = tag_span.clone();
                            add_marks(&mut result, &owner, [tag_span]);
                        }
                    }
                    let quote_end =
                        trim_trailing_blank_or_quote_lines(text, range.start, range.end, outer_quotes);
                    let quote_range = range.start..quote_end;
                    let quote_source = &text[quote_range.clone()];
                    open.push((BlockKind::Quote, quote_range.start));
                    result.quotes.push(quote_range.clone());
                    let mut start = quote_range.start;
                    for line in quote_source.split_inclusive('\n') {
                        let at_line_start =
                            start == 0 || text.as_bytes().get(start - 1) == Some(&b'\n');
                        let skip = if at_line_start { outer_quotes } else { 0 };
                        if let Some((gt, end)) = nth_quote_marker(line, skip) {
                            add_block_marks(
                                &mut result,
                                &(start..start + line.len()),
                                [start + gt..start + end],
                            );
                        }
                        start += line.len();
                    }
                    Some(Style::Quote)
                }
                Event::End(TagEnd::BlockQuote(_)) => {
                    close_block_trimmed(&mut open, &mut blocks, text, range.end, &starts);
                    None
                }
                Event::Start(Tag::List(start)) => {
                    // 父项部分消费制表符 `\t` 时，pulldown-cmark 的 `container_start - outer_indent`
                    // 可能回退 1 字节落到前一行末尾的 `\n`，归一化回本行行首以避免首行号错位。
                    let list_start = range.start
                        + source
                            .bytes()
                            .take_while(|&b| matches!(b, b'\r' | b'\n'))
                            .count();
                    lists.push(OpenList {
                        next_number: start,
                        last_item_line: None,
                    });
                    open.push((
                        BlockKind::List { ordered: start.is_some() },
                        list_start,
                    ));
                    None
                }
                Event::End(TagEnd::List(_)) => {
                    lists.pop();
                    close_block_trimmed(&mut open, &mut blocks, text, range.end, &starts);
                    None
                }
                Event::Start(Tag::Item) => {
                    let outer_quotes = open.iter().filter(|(k, _)| *k == BlockKind::Quote).count();
                    let nl_lead = source
                        .bytes()
                        .take_while(|&b| matches!(b, b'\r' | b'\n'))
                        .count();
                    let item_start = range.start + nl_lead;
                    let item_source = &source[nl_lead..];
                    let item_end =
                        trim_trailing_blank_or_quote_lines(text, item_start, range.end, outer_quotes);
                    let item_range = item_start..item_end;
                    open.push((
                        BlockKind::ListItem {
                            ordered: lists.last().is_some_and(|list| list.next_number.is_some()),
                        },
                        item_range.start,
                    ));
                    result.items.push(item_range.clone());
                    // pulldown-cmark 会将标记前 1..=3 个 outer_indent 空白并入 Tag::Item 起点
                    // （如宽松列表续段后的 4 空格子项、顶层 1–3 空格列表或引用内缩进列表），
                    // 定位标记与编号前需先跳过这段行首水平空白。
                    let lead = item_source
                        .bytes()
                        .take_while(|&b| matches!(b, b' ' | b'\t'))
                        .count();
                    let marker_start = item_start + lead;
                    let marker_source = &item_source[lead..];
                    let prefix = prefix_marker(marker_source, "-+*.");
                    if let Some(list) = lists.last_mut()
                        && let Some(counter) = &mut list.next_number
                    {
                        // 块树按可见空段拆开松散列表，编号在相同的边界重新读取源码起始值。
                        let previous = list
                            .last_item_line
                            .replace(line_of(&starts, item_end.saturating_sub(1)));
                        if let Some(previous) = previous
                            && prefix > 0
                            && visible_gap_lines(
                                text,
                                &starts,
                                previous + 1..line_of(&starts, marker_start),
                                0..starts.len(),
                                outer_quotes,
                            )
                            .next()
                            .is_some()
                            && let Ok(number) = marker_source[..prefix - 1].trim().parse()
                        {
                            *counter = number;
                        }
                    }
                    let trailing = if prefix > 0 {
                        let after = &marker_source.as_bytes()[prefix..];
                        match after.first().copied() {
                            Some(b'\t') => 1,
                            Some(b' ') => {
                                let spaces = after.iter().take_while(|&&b| b == b' ').count();
                                // 遵循 CommonMark 规则：标记后超过 4 个空格属于缩进代码块，仅消费 1 个空格；
                                // 1..=4 个空格全部归入标记对齐空白（兼容 pretty_indent）。
                                if spaces > 4 { 1 } else { spaces }
                            }
                            _ => 0,
                        }
                    } else {
                        0
                    };
                    // 仅当标记后紧跟空白时才视为有效列表标记，裸 `-` / `*` / `+` / `1.` 不触发圆点渲染。
                    if prefix > 0 && trailing > 0 {
                        if prefix == 1 && marker_source.starts_with(['-', '+', '*']) {
                            result.styles.push(Styled {
                                range: marker_start..marker_start + 1,
                                style: Style::Bullet,
                            });
                        }
                        let marker = marker_start..marker_start + prefix + trailing;
                        let last = marker_source.as_bytes()[prefix - 1];
                        let ordered = matches!(last, b'.' | b')');
                        let visual_num = if ordered {
                            if let Some(counter) =
                                lists.last_mut().and_then(|list| list.next_number.as_mut())
                            {
                                let current = *counter;
                                *counter = counter.saturating_add(1);
                                Some(current)
                            } else {
                                marker_source[..prefix - 1].trim().parse().ok()
                            }
                        } else {
                            None
                        };
                        add_block_marks(&mut result, &marker, [marker.clone()]);
                        result.item_marks.push(ItemMark {
                            item: item_range,
                            marker,
                            ordered,
                            number: visual_num,
                            delimiter: if ordered { last as char } else { '.' },
                            content: marker_start + prefix + trailing,
                        });
                    }
                    None
                }
                Event::End(TagEnd::Item) => {
                    close_block_trimmed(&mut open, &mut blocks, text, range.end, &starts);
                    None
                }
                Event::Start(Tag::FootnoteDefinition(_)) => {
                    if let Some((open_span, label_span, close_span, content_span)) =
                        parse_footnote_def_header(text, range.start, range.end)
                    {
                        let key = normalize_footnote_key(&text[label_span.clone()]);
                        result.footnote_defs.push(FootnoteDefSpan {
                            range: range.start..content_span.end.max(close_span.end),
                            open: open_span,
                            label: label_span,
                            close: close_span,
                            content: content_span,
                            key,
                        });
                    }
                    let def_line = line_of(&starts, range.start);
                    active_fn_def = Some((range.start, def_line, None));
                    open.push((BlockKind::FootnoteDef, range.start));
                    None
                }
                Event::End(TagEnd::FootnoteDefinition) => {
                    active_fn_def = None;
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::Paragraph) => {
                    if let Some((def_start, def_line, ref mut first_para_end)) = active_fn_def
                        && first_para_end.is_none()
                        && line_of(&starts, range.start) == def_line
                    {
                        // 脚注首段复用外层 FootnoteDef 块，不再生成重复 Paragraph。
                        *first_para_end = Some(0);
                        if let Some(def) = result
                            .footnote_defs
                            .iter_mut()
                            .rev()
                            .find(|d| d.range.start == def_start)
                        {
                            let trimmed_end =
                                range.start + source.trim_end_matches(['\r', '\n']).len();
                            def.range.end = trimmed_end.max(def.close.end);
                            def.content.end = trimmed_end.max(def.content.start);
                        }
                        continue;
                    }
                    if is_standalone_block_html_paragraph(source) {
                        let trimmed_end = range.start + source.trim_end_matches(['\r', '\n']).len();
                        if trimmed_end > range.start {
                            let html_range = range.start..trimmed_end;
                            result.html_blocks.push(HtmlBlock {
                                range: html_range.clone(),
                            });
                            push_block(
                                &mut blocks,
                                BlockKind::Html,
                                html_range.start,
                                html_range.end,
                                &starts,
                            );
                            in_raw_html_paragraph = true;
                        }
                        continue;
                    }
                    if source.trim().eq_ignore_ascii_case("[toc]") {
                        let pos = range.start + source.find('[').unwrap();
                        add_block_marks(&mut result, &range, [pos..pos + 5]);
                    }
                    open.push((BlockKind::Paragraph, range.start));
                    None
                }
                Event::End(TagEnd::Paragraph) => {
                    if let Some((_, _, ref mut first_para_end)) = active_fn_def
                        && *first_para_end == Some(0)
                    {
                        // 首段未压入 open 栈，仅记录结束位置；外层 FootnoteDef 留到 TagEnd::FootnoteDefinition 闭合，
                        // 以完整包裹后续缩进段落、代码块等多段落脚注内容。
                        *first_para_end = Some(range.end);
                        continue;
                    }
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::Link { link_type, dest_url, .. }) => {
                    let mut destination = None;
                    if source.starts_with('[') {
                        if let Some(label_end) = link_label_end(source) {
                            let tail_start = range.start + label_end;
                            if link_type == LinkType::Inline {
                                destination = extract_inline_link_url(&source[label_end..], tail_start);
                            }
                            add_marks(
                                &mut result,
                                &range,
                                [
                                    range.start..range.start + 1,
                                    tail_start..range.end,
                                ],
                            );
                        }
                    } else if source.starts_with('<') && source.ends_with('>') {
                        // `<url>` 自动链接：只隐藏尖括号，URL 本身仍是链接文字。
                        add_marks(
                            &mut result,
                            &range,
                            [range.start..range.start + 1, range.end - 1..range.end],
                        );
                    }
                    link = Some(Link {
                        range: range.clone(),
                        target: dest_url.into_string(),
                        label: String::new(),
                        destination,
                    });
                    Some(Style::Link)
                }
                Event::End(TagEnd::Link) => {
                    if let Some(value) = link.take() {
                        result.links.push(value);
                    }
                    None
                }
                Event::Start(Tag::Image { dest_url, .. }) => {
                    let target = super::image_syntax::raw_unangled_backslash_image_dest(source)
                        .unwrap_or_else(|| dest_url.into_string());
                    picture = Some(Picture {
                        range,
                        target,
                        alt: String::new(),
                        block: false,
                        sizing: PictureSizing::default(),
                    });
                    continue;
                }
                Event::End(TagEnd::Image) => {
                    if let Some(mut value) = picture.take() {
                        value.block = picture_is_block(text, &value.range);
                        push_marks(
                            &mut result,
                            &value.range,
                            [value.range.clone()],
                            value.block,
                        );
                        result.pictures.push(value);
                    }
                    None
                }
                Event::Text(value) => {
                    let first_math = result.math.partition_point(|formula| formula.range.end <= range.start);
                    let overlaps_math = result
                        .math
                        .get(first_math)
                        .is_some_and(|formula| formula.range.start < range.end);
                    let value = if overlaps_math {
                        let in_raw_block = matches!(
                            open.last(),
                            Some((BlockKind::Code | BlockKind::FrontMatter, _))
                        );
                        if !in_raw_block
                            && masked.as_ref().get(mapped_sentinel.clone()) == Some(value.as_ref())
                        {
                            // `math::prepare` 会掩码公式字节导致 `literal` 为 false；
                            // 仅跳过公式区间本身，避免同行 `$E=mc^2$` 连带跳过公式前后的 `:emoji:`。
                            let mut cursor = range.start;
                            let mut idx = first_math;
                            while let Some(formula) = result.math.get(idx) {
                                let formula_start = formula.range.start;
                                let formula_end = formula.range.end;
                                if formula_start >= range.end {
                                    break;
                                }
                                if cursor < formula_start
                                    && let Some(gap) = text.get(cursor..formula_start)
                                {
                                    scan_emoji(gap, cursor, &mut result);
                                }
                                cursor = cursor.max(formula_end);
                                idx += 1;
                            }
                            if cursor < range.end
                                && let Some(gap) = text.get(cursor..range.end)
                            {
                                scan_emoji(gap, cursor, &mut result);
                            }
                        }
                        source
                    } else {
                        if literal {
                            scan_emoji(source, range.start, &mut result);
                        }
                        let previous_end = result.replacements.last().map_or(0, |item| item.range.end);
                        if let Some(replacement) =
                            text_replacement(text, range.clone(), &value, previous_end)
                        {
                            result.replacements.push(replacement);
                        }
                        value.as_ref()
                    };
                    if let Some(heading) = &mut heading {
                        heading.title.push_str(value);
                    }
                    if let Some(picture) = &mut picture {
                        picture.alt.push_str(value);
                    }
                    if let Some(link) = &mut link {
                        link.label.push_str(value);
                    }
                    None
                }
                Event::HardBreak => {
                    // 只给紧邻换行的两个以上 ASCII 空格标注箭头所需的类型。
                    let suffix = source.trim_end_matches(['\r', '\n']);
                    let kind = if suffix.ends_with("  ") {
                        HardBreakKind::Spaces
                    } else if suffix == "\\" {
                        HardBreakKind::Backslash
                    } else {
                        HardBreakKind::OtherWhitespace
                    };
                    result.markers.push(Mark {
                        token: range.start..range.start + suffix.len(),
                        owner: range.clone(),
                        block: true,
                        hard_break: Some(kind),
                    });
                    None
                }
                Event::FootnoteReference(_) => {
                    if source.starts_with("[^") && source.ends_with(']') && source.len() >= 3 {
                        let open_span = range.start..range.start + 2;
                        let label_span = range.start + 2..range.end - 1;
                        let close_span = range.end - 1..range.end;
                        let key = normalize_footnote_key(&text[label_span.clone()]);
                        add_marks(&mut result, &range, [open_span.clone(), close_span.clone()]);
                        result.footnote_refs.push(FootnoteRefSpan {
                            range: range.clone(),
                            open: open_span,
                            label: label_span,
                            close: close_span,
                            key,
                        });
                    }
                    Some(Style::Footnote)
                }
                Event::Start(Tag::Superscript) => {
                    if let Some(tokens) = paired(text, &range, 1, b"^") {
                        add_marks(&mut result, &range, tokens);
                    }
                    Some(Style::Superscript)
                }
                Event::Start(Tag::Subscript) => {
                    if let Some(tokens) = paired(text, &range, 1, b"~") {
                        add_marks(&mut result, &range, tokens);
                    }
                    Some(Style::Subscript)
                }
                Event::TaskListMarker(checked) => {
                    result.tasks.push(Task {
                        range: range.clone(),
                        checked,
                    });
                    Some(Style::Task(checked))
                }
                Event::Start(Tag::Table(_)) => {
                    open.push((BlockKind::Table, range.start));
                    result.tables.push(range);
                    continue;
                }
                Event::Start(Tag::TableCell) => {
                    table_cells.push(range);
                    continue;
                }
                Event::End(TagEnd::Table) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::InlineHtml(_) if is_line_break_tag(source) => {
                    result.replacements.push(Replacement {
                        range,
                        text: String::new(),
                        line_break: true,
                    });
                    continue;
                }
                Event::InlineHtml(_) if inline_html_tag(source).is_some() => {
                    let (name, closing) = inline_html_tag(source).unwrap();
                    if !closing {
                        html_stack.push((name, range));
                    } else if html_stack.last().is_some_and(|(tag, _)| *tag == name) {
                        let (_, opening) = html_stack.pop().unwrap();
                        let owner = opening.start..range.end;
                        let mut styles = match name.as_str() {
                            "u" | "ins" => vec![Style::Underline],
                            "kbd" => vec![Style::Keyboard],
                            "s" | "del" | "strike" => vec![Style::Strike],
                            "sup" => vec![Style::Superscript],
                            "sub" => vec![Style::Subscript],
                            "small" => vec![Style::Small],
                            "big" => vec![Style::Big],
                            "b" | "strong" => vec![Style::Strong],
                            "i" | "em" => vec![Style::Emphasis],
                            "code" => vec![Style::Code],
                            "abbr" => vec![Style::Abbr],
                            _ => Vec::new(),
                        };
                        if name == "abbr"
                            && let Some(title) = html_attr(&text[opening.clone()], "title")
                            && !title.is_empty()
                        {
                            result.abbrs.push(AbbrSpan {
                                range: owner.clone(),
                                title,
                            });
                        }
                        let mut has_bg = false;
                        if let Some(css) = html_style(&text[opening.clone()]) {
                            apply_inline_html_css(&css, &mut styles, &mut has_bg);
                        }
                        if name == "mark" && !has_bg {
                            styles.push(Style::Highlight);
                        }
                        for style in styles {
                            result.styles.push(Styled {
                                range: owner.clone(),
                                style,
                            });
                        }
                        add_marks(&mut result, &owner, [opening, range]);
                    }
                    continue;
                }
                Event::Start(Tag::HtmlBlock) => {
                    let pre_idx = html_prep.blocks.partition_point(|b| b.end <= range.start);
                    if let Some(html_range) = html_prep.blocks.get(pre_idx).filter(|b| {
                        b.start >= range.start
                            && b.start < range.end
                            && text
                                .get(range.start..b.start)
                                .is_some_and(|lead| {
                                    lead.bytes().all(|c| matches!(c, b' ' | b'\t' | b'>'))
                                })
                    }) {
                        result.html_blocks.push(HtmlBlock {
                            range: html_range.clone(),
                        });
                        push_block(
                            &mut blocks,
                            BlockKind::Html,
                            html_range.start,
                            html_range.end,
                            &starts,
                        );
                        in_raw_html_block = true;
                        continue;
                    }
                    let tags = find_html_img_tags(source);
                    let comment_only = source.trim_start().starts_with("<!--")
                        && source.trim_end_matches(['\r', '\n', ' ', '\t']).ends_with("-->");
                    let is_paired_details = html_prep
                        .paired_details_starts
                        .contains(&starts[line_of(&starts, range.start)])
                        && is_details_markdown_wrapper(source);
                    if !comment_only
                        && !(!tags.is_empty() && is_pure_html_images(source, &tags))
                        && !is_paired_details
                    {
                        let trimmed_end = range.start + source.trim_end_matches(['\r', '\n']).len();
                        if trimmed_end > range.start {
                            let html_range = range.start..trimmed_end;
                            result.html_blocks.push(HtmlBlock {
                                range: html_range.clone(),
                            });
                            push_block(
                                &mut blocks,
                                BlockKind::Html,
                                html_range.start,
                                html_range.end,
                                &starts,
                            );
                            in_raw_html_block = true;
                        }
                    }
                    continue;
                }
                Event::End(TagEnd::HtmlBlock) => {
                    in_raw_html_block = false;
                    continue;
                }
                Event::Html(_) if in_raw_html_block => {
                    continue;
                }
                Event::Html(_) | Event::InlineHtml(_)
                    if source.trim_start().starts_with("<!--") =>
                {
                    add_marks(&mut result, &range, [range.clone()]);
                    continue;
                }
                Event::Html(_) => {
                    let tags = find_html_img_tags(source);
                    if !tags.is_empty() && is_pure_html_images(source, &tags) {
                        let standalone_single = tags.len() == 1;
                        if standalone_single {
                            let tag_slice = &source[tags[0].clone()];
                            if let Some(parsed) = parse_html_img(tag_slice) {
                                let trimmed_end = source.trim_end().len();
                                let img_start = range.start + tags[0].start;
                                let img_end = range.start + trimmed_end;
                                let img_range = img_start..img_end;
                                let is_block = picture_is_block(text, &img_range);
                                if is_block {
                                    push_block(
                                        &mut blocks,
                                        BlockKind::Paragraph,
                                        range.start,
                                        range.start + trimmed_end.max(1),
                                        &starts,
                                    );
                                }
                                push_marks(
                                    &mut result,
                                    &img_range,
                                    [img_range.clone()],
                                    is_block,
                                );
                                result.pictures.push(Picture {
                                    range: img_range,
                                    target: parsed.src,
                                    alt: parsed.alt,
                                    block: is_block,
                                    sizing: parsed.sizing,
                                });
                            }
                        } else {
                            for tag in tags {
                                if let Some(parsed) = parse_html_img(&source[tag.clone()]) {
                                    let img_range =
                                        (range.start + tag.start)..(range.start + tag.end);
                                    let is_block = picture_is_block(text, &img_range);
                                    push_marks(
                                        &mut result,
                                        &img_range,
                                        [img_range.clone()],
                                        is_block,
                                    );
                                    result.pictures.push(Picture {
                                        range: img_range,
                                        target: parsed.src,
                                        alt: parsed.alt,
                                        block: is_block,
                                        sizing: parsed.sizing,
                                    });
                                }
                            }
                        }
                    }
                    continue;
                }
                Event::InlineHtml(_) if parse_html_img(source).is_some() => {
                    if let Some(parsed) = parse_html_img(source) {
                        let is_block = picture_is_block(text, &range);
                        push_marks(&mut result, &range, [range.clone()], is_block);
                        result.pictures.push(Picture {
                            range,
                            target: parsed.src,
                            alt: parsed.alt,
                            block: is_block,
                            sizing: parsed.sizing,
                        });
                    }
                    continue;
                }
                Event::InlineHtml(_) => {
                    raw_inline_html.push(range);
                    continue;
                }
                Event::Rule => {
                    let token =
                        range.start..range.start + source.trim_end_matches(['\r', '\n']).len();
                    add_block_marks(&mut result, &range, [token]);
                    push_block(
                        &mut blocks,
                        BlockKind::Rule,
                        range.start,
                        range.end,
                        &starts,
                    );
                    Some(Style::Rule)
                }
                _ => None,
            };
            if let Some(style) = style {
                result.styles.push(Styled { range, style });
            }
        }
        if let Some(run) = literal_run {
            scan_cjk_emphasis(text, run, &mut cjk_cursor, &mut result);
        }
        result.word_count = word_collector.map_or_else(
            || count_visible_words(text, document_start, markdown_options),
            |collector| collector.finish(text, &result.math),
        );

        // CommonMark 规定引用定义不能打断段落；当某条引用定义被删掉必要符号退化为普通段落时，
        // 紧随其后且无空行的合法引用定义/脚注定义会被 pulldown-cmark 一并吞入该段落。
        // 去掉用于保持列表和引用结构的公式占位段落，保留公式前后的正常正文。
        let nested_math: Vec<_> = result.math.iter().filter(|formula| {
            let start = starts[line_of(&starts, formula.open.start)];
            formula.has_display_container(&text[start..formula.open.start])
        }).collect();
        if !nested_math.is_empty() {
            let mut paragraphs = Vec::new();
            blocks.retain(|block| {
                if block.kind != BlockKind::Paragraph {
                    return true;
                }
                let index = nested_math.partition_point(|m| m.range.end <= block.range.start);
                let overlaps = nested_math[index..].iter()
                    .take_while(|m| m.range.start < block.range.end);
                let mut start = block.range.start;
                for formula in overlaps {
                    let first = line_of(&starts, formula.open.start);
                    if start < starts[first] {
                        push_block(&mut paragraphs, BlockKind::Paragraph, start, starts[first], &starts);
                    }
                    let last = line_of(&starts, formula.close.start);
                    start = starts.get(last + 1).copied().unwrap_or(text.len());
                }
                if start == block.range.start {
                    return true;
                }
                if start < block.range.end {
                    push_block(&mut paragraphs, BlockKind::Paragraph, start, block.range.end, &starts);
                }
                false
            });
            blocks.extend(paragraphs);
        }

        // 此处按行拆分恢复独立块，对齐 Typora 独立编辑块语义。
        split_swallowed_defs(text, &starts, &mut blocks, &mut result);

        // 对齐 Typora 1.14.9：修补与 pulldown-cmark 拆列结果不一致的表格行行内语法（如 `` `x | y` ``、`\\|`、`$a | b$`）。
        reconcile_typora_table_cells(text, markdown_options, &mut table_cells, &mut result);

        let base_skip = build_skip_ranges(&result);
        scan_ruby_tags(text, &base_skip, &mut result);
        let skip = build_skip_ranges(&result);
        scan_undefined_footnotes(text, &skip, &mut result);
        if markdown_options.superscript || markdown_options.subscript {
            scan_sup_sub(text, markdown_options, &skip, &mut result);
        }
        scan_escapes(text, &skip, &mut result);
        if markdown_options.auto_link {
            scan_bare_urls(text, &skip, &mut result);
        }

        // 兜底识别未被 pulldown-cmark 归为 FootnoteDefinition 的空标签脚注定义（如 `[^]: 内容`）。
        let mut existing_fn_starts: std::collections::HashSet<usize> = result
            .footnote_defs
            .iter()
            .map(|d| d.range.start)
            .collect();
        for block in &mut blocks {
            if block.kind == BlockKind::Paragraph
                && !existing_fn_starts.contains(&block.range.start)
                && let Some((open_span, label_span, close_span, content_span)) =
                    parse_footnote_def_header(text, block.range.start, block.range.end)
            {
                block.kind = BlockKind::FootnoteDef;
                existing_fn_starts.insert(block.range.start);
                let key = normalize_footnote_key(&text[label_span.clone()]);
                result.footnote_defs.push(FootnoteDefSpan {
                    range: block.range.start..content_span.end.max(close_span.end),
                    open: open_span,
                    label: label_span,
                    close: close_span,
                    content: content_span,
                    key,
                });
            }
        }

        result.pictures.sort_by_key(|item| item.range.start);
        result.item_marks.sort_by_key(|mark| mark.item.start);
        result.links.sort_by_key(|link| link.range.start);
        result.footnote_defs.sort_by_key(|def| def.range.start);
        result.footnote_refs.sort_by_key(|r| r.range.start);
        result.link_defs.sort_by_key(|def| def.range.start);
        result.abbrs.sort_by_key(|abbr| abbr.range.start);
        result.rubies.sort_by_key(|ruby| ruby.range.start);
        result.replacements.sort_by_key(|item| item.range.start);
        result.emojis.sort_by_key(|item| item.range.start);
        result.code_blocks.sort_by_key(|b| b.range.start);
        extend_indented_code_for_editing_line(text, &starts, editing_line, &mut result, &mut blocks);
        result.tables.sort_by_key(|t| t.start);
        result.html_blocks.sort_by_key(|b| b.range.start);
        result.tasks.sort_by_key(|task| task.range.start);
        result.markers.sort_by_key(|mark| mark.token.start);
        result.styles.sort_by_key(|item| item.range.start);
        result.quotes.sort_by_key(|q| q.start);
        result.items.sort_by_key(|i| i.start);
        result.alerts.sort_by_key(|a| a.quote.start);
        // 外层块在前，按首行与起始字节严格升序、同起点按结束字节降序，同时满足行号与偏移二分。
        blocks.sort_by(block_sort_cmp);
        merge_adjacent_unordered_lists(text, &starts, &mut blocks);
        result.blocks = blocks;
        if scan_relaxed_images(text, &table_cells, &mut result) {
            result.pictures.sort_by_key(|item| item.range.start);
            result.markers.sort_by_key(|mark| mark.token.start);
            result.styles.sort_by_key(|item| item.range.start);
            result.links.sort_by_key(|link| link.range.start);
        }
        let containers = collect_emphasis_containers(&result, &table_cells);
        scan_typora_emphasis(text, &containers, &mut result);
        if markdown_options.highlight {
            scan_highlights(text, &containers, &raw_inline_html, &mut result);
        }
        result.markers.sort_by_key(|mark| mark.token.start);
        result.styles.sort_by_key(|item| item.range.start);
        result.setext_lines.sort_by_key(|line| line.start);
        result.math_index = super::math::build_doc_index(
            text,
            &result.math,
            &result.code_blocks,
            markdown_options.auto_numbering,
            markdown_options.code_block_math,
        );
        result.scan_inline_pairs(text);
        result.rebuild_indices();
        result
    }

    /// 复用解析器的定界符区间，避免在代码正文中再次解释 Markdown。
    fn scan_inline_pairs(&mut self, text: &str) {
        let mut pairs =
            std::collections::BTreeMap::<(usize, usize), (Option<Span>, Option<Span>)>::new();
        for m in self
            .markers
            .iter()
            .filter(|m| !m.block && m.owner != m.token)
        {
            let p = pairs.entry((m.owner.start, m.owner.end)).or_default();
            if m.token.start == m.owner.start {
                p.0 = Some(m.token.clone());
            }
            if m.token.end == m.owner.end {
                p.1 = Some(m.token.clone());
            }
        }
        for ((a, b), (open, close)) in pairs {
            if let (Some(open), Some(close)) = (open, close)
                && open.end <= close.start
            {
                let open_str = text[open.clone()].to_ascii_lowercase();
                let kind = match open_str.as_str() {
                    "**" | "__" => Style::Strong,
                    "*" | "_" => Style::Emphasis,
                    "~~" => Style::Strike,
                    "==" => Style::Highlight,
                    "^" => Style::Superscript,
                    "~" => Style::Subscript,
                    "<u>" | "<ins>" => Style::Underline,
                    "<kbd>" => Style::Keyboard,
                    "<s>" | "<del>" | "<strike>" => Style::Strike,
                    "<sup>" => Style::Superscript,
                    "<sub>" => Style::Subscript,
                    "<small>" => Style::Small,
                    "<big>" => Style::Big,
                    "<b>" | "<strong>" => Style::Strong,
                    "<i>" | "<em>" => Style::Emphasis,
                    "$" | "$$" | "\\(" => Style::Math,
                    "[" | "<" => Style::Link,
                    "[^" => Style::Footnote,
                    s if s.starts_with("<abbr") => Style::Abbr,
                    s if s.starts_with("<ruby") => Style::Ruby,
                    s if s.starts_with("<ins") => Style::Underline,
                    s if s.starts_with("<mark") => Style::Highlight,
                    s if s.starts_with("<small") => Style::Small,
                    s if s.starts_with("<big") => Style::Big,
                    s if s.starts_with("<code") => Style::Code,
                    s if s.starts_with("<span") => Style::HtmlTextColor(0),
                    _ => Style::Code,
                };
                let content = open.end..close.start;
                if content.is_empty() {
                    self.empty_pairs.push(a..b);
                }
                self.inline_spans.push(InlineSpan {
                    owner: a..b,
                    open,
                    close,
                    content,
                    kind,
                });
            }
        }
        let rule_spans = merge_spans(
            self.styles
                .iter()
                .filter(|s| s.style == Style::Rule)
                .map(|s| s.range.clone())
                .collect(),
        );
        let paired_delim_spans = merge_spans(
            self.inline_spans
                .iter()
                .filter(|s| !s.content.is_empty())
                .flat_map(|s| [s.open.clone(), s.close.clone()])
                .collect(),
        );
        let code_inline_spans = merge_spans(
            self.inline_spans
                .iter()
                .filter(|s| s.kind == Style::Code)
                .map(|s| s.owner.clone())
                .collect(),
        );
        for pair in ["****", "``", "~~~~", "~~ ~~", "====", "<u></u>", "[]()"] {
            for (pos, _) in text.match_indices(pair) {
                let owner = pos..pos + pair.len();
                let in_rule = pair == "****" && contains_merged(&rule_spans, pos);
                if !in_rule
                    && !overlaps_merged(&paired_delim_spans, &owner)
                    && !self
                        .front_matter
                        .as_ref()
                        .is_some_and(|span| span.contains(&pos))
                    && self.code_block_at(pos).is_none()
                    && !contains_merged(&code_inline_spans, pos)
                {
                    self.empty_pairs.push(owner);
                }
            }
        }
        self.empty_pairs.sort_by_key(|r| r.start);
        self.empty_pairs.dedup();
    }

    pub(super) fn rebuild_indices(&mut self) {
        self.marker_ends = prefix_ends(self.markers.iter().map(|mark| mark.token.end));
        self.style_ends = prefix_ends(self.styles.iter().map(|item| item.range.end));
        self.item_ends = prefix_ends(self.items.iter().map(|span| span.end));
        self.quote_ends = prefix_ends(self.quotes.iter().map(|span| span.end));
        self.alert_ends = prefix_ends(self.alerts.iter().map(|alert| alert.quote.end));
        self.item_mark_ends = prefix_ends(self.item_marks.iter().map(|mark| mark.item.end));
        self.block_ends = prefix_ends(self.blocks.iter().map(|block| block.range.end));
        self.block_max_lines = prefix_ends(self.blocks.iter().map(|block| block.last_line));
        self.link_ends = prefix_ends(self.links.iter().map(|link| link.range.end));
        self.footnote_ref_ends = prefix_ends(self.footnote_refs.iter().map(|r| r.range.end));
        self.footnote_def_ends = prefix_ends(self.footnote_defs.iter().map(|d| d.range.end));
        self.inline_span_ends = prefix_ends(self.inline_spans.iter().map(|s| s.owner.end));
        rebuild_owner_index(
            self.markers.iter().map(|mark| mark.owner.clone()),
            &mut self.owners,
            &mut self.owner_ends,
        );
        rebuild_owner_index(
            self.markers
                .iter()
                .filter(|mark| !mark.block)
                .map(|mark| mark.owner.clone()),
            &mut self.inline_owners,
            &mut self.inline_owner_ends,
        );
    }
}

/// 补扫 CommonMark 因未加 `<...>` 且路径含空格而遗漏的 Markdown 图片（对齐 Typora），
/// 支持转义 `alt`（如 `![alt\[1\]](...)`）、配对括号与可选尾部标题。
fn scan_relaxed_images(text: &str, table_cells: &[Span], result: &mut Markdown) -> bool {
    if !text.contains("![") {
        return false;
    }
    let bytes = text.as_bytes();
    // 一次性合并全部排除区间（Front Matter、代码块、HTML 块、引用定义、公式、行内代码、HTML 注释、已解析图片），
    // 彻底消除对每个 `"!["` 逐表线性扫描的 O(N^2) 退化。
    let mut excluded_raw = Vec::with_capacity(
        result.code_blocks.len()
            + result.html_blocks.len()
            + result.link_defs.len()
            + result.math.len()
            + result.pictures.len()
            + 8,
    );
    if let Some(fm) = &result.front_matter {
        excluded_raw.push(fm.clone());
    }
    excluded_raw.extend(result.code_blocks.iter().map(|b| b.range.clone()));
    excluded_raw.extend(result.html_blocks.iter().map(|b| b.range.clone()));
    excluded_raw.extend(result.link_defs.iter().map(|d| d.range.clone()));
    excluded_raw.extend(result.math.iter().map(|m| m.range.clone()));
    excluded_raw.extend(
        result
            .styles
            .iter()
            .filter(|s| s.style == Style::Code)
            .map(|s| s.range.clone()),
    );
    excluded_raw.extend(
        result
            .markers
            .iter()
            .filter(|m| text.get(m.owner.clone()).is_some_and(|s| s.starts_with("<!--")))
            .map(|m| m.owner.clone()),
    );
    excluded_raw.extend(result.pictures.iter().map(|p| p.range.clone()));
    let excluded = merge_spans(excluded_raw);

    let mut blockers_raw = Vec::with_capacity(result.pictures.len() + result.math.len() + 8);
    blockers_raw.extend(result.pictures.iter().map(|p| p.range.clone()));
    blockers_raw.extend(result.math.iter().map(|m| m.range.clone()));
    blockers_raw.extend(
        result
            .styles
            .iter()
            .filter(|s| s.style == Style::Code)
            .map(|s| s.range.clone()),
    );
    let blockers = merge_spans(blockers_raw);

    let mut sorted_cells = table_cells.to_vec();
    sorted_cells.sort_unstable_by_key(|c| c.start);

    let mut newly_added: Vec<Span> = Vec::new();
    let mut pos = 0usize;
    let mut excl_ix = 0usize;

    while pos + 4 <= bytes.len() {
        let Some(rel) = text[pos..].find("![") else {
            break;
        };
        let start = pos + rel;
        pos = start + 2;

        // 跳过被反斜杠转义的 `\![`。
        let mut backslashes = 0usize;
        let mut check = start;
        while check > 0 && bytes[check - 1] == b'\\' {
            backslashes += 1;
            check -= 1;
        }
        if backslashes % 2 == 1 {
            continue;
        }

        while excl_ix < excluded.len() && excluded[excl_ix].end <= start {
            excl_ix += 1;
        }
        if (excl_ix < excluded.len() && excluded[excl_ix].start <= start)
            || newly_added.last().is_some_and(|r| start < r.end)
        {
            continue;
        }

        let Some(label_end_rel) = link_label_end(&text[start + 1..]) else {
            continue;
        };
        let alt_close = start + 1 + label_end_rel;
        if bytes.get(alt_close + 1) != Some(&b'(') {
            continue;
        }
        let dest_start = alt_close + 2;
        if text[start + 2..alt_close].contains('\n') {
            continue;
        }

        // 限制单行扫描上界；位于表格单元格内时不得越过单元格边界。
        let mut line_limit = text[dest_start..]
            .find(['\r', '\n'])
            .map_or(text.len(), |i| dest_start + i);
        let cell_idx = sorted_cells.partition_point(|c| c.end <= start);
        if let Some(cell) = sorted_cells
            .get(cell_idx)
            .filter(|c| c.start <= start && start < c.end)
        {
            line_limit = line_limit.min(cell.end);
        } else {
            let tbl_idx = result.tables.partition_point(|t| t.end <= start);
            if let Some(tbl) = result
                .tables
                .get(tbl_idx)
                .filter(|t| t.start <= start && start < t.end)
            {
                line_limit = line_limit.min(tbl.end);
            }
        }
        if dest_start > line_limit {
            continue;
        }
        let tail = &text[dest_start..line_limit];
        if tail.trim_start().starts_with('<') {
            continue;
        }
        let win_path = super::image_syntax::is_windows_backslash_path(tail.trim_start());

        let mut paren_depth = 0usize;
        let mut esc = false;
        let mut close_rel = None;
        for (i, ch) in tail.char_indices() {
            if esc {
                esc = false;
                continue;
            }
            match ch {
                '\\' if !win_path => esc = true,
                '(' => paren_depth += 1,
                ')' => {
                    if paren_depth == 0 {
                        close_rel = Some(i);
                        break;
                    }
                    paren_depth -= 1;
                }
                _ => {}
            }
        }
        let Some(close_rel) = close_rel else {
            continue;
        };
        let img_end = dest_start + close_rel + 1;
        let img_range = start..img_end;

        // 避免覆盖已有图片或代码块/公式等原子区间。
        if overlaps_merged(&blockers, &img_range) {
            continue;
        }

        let raw_alt = &text[start + 2..alt_close];
        let raw_dest = &text[dest_start..dest_start + close_rel];
        let (target, _) = super::image_syntax::split_relaxed_dest_and_title(raw_dest);
        let alt = super::image_syntax::unescape_md_label(raw_alt);
        let block = picture_is_block(text, &img_range);

        newly_added.push(img_range.clone());
        result.pictures.push(Picture {
            range: img_range,
            target,
            alt,
            block,
            sizing: PictureSizing::default(),
        });
        pos = img_end;
    }

    if newly_added.is_empty() {
        return false;
    }
    // 循环结束后一次性批量清理落在新增图片内部的误判样式/标记/链接，再补充图片自身标记。
    let added_merged = merge_spans(newly_added.clone());
    result
        .styles
        .retain(|s| !enclosed_by_merged(&added_merged, &s.range));
    result
        .markers
        .retain(|m| m.block || !enclosed_by_merged(&added_merged, &m.token));
    result
        .links
        .retain(|l| !enclosed_by_merged(&added_merged, &l.range));
    for pic in result
        .pictures
        .iter()
        .rev()
        .take(newly_added.len())
        .map(|p| (p.range.clone(), p.block))
        .collect::<Vec<_>>()
    {
        push_marks(result, &pic.0, [pic.0.clone()], pic.1);
    }
    true
}

/// 收集需要按 Typora 规则扫描强调/粗体的独立行内容器（段落、标题、脚注首段、表格单元格及紧凑列表项正文）。
fn collect_emphasis_containers(result: &Markdown, table_cells: &[Span]) -> Vec<Span> {
    let mut containers = Vec::new();
    for (idx, block) in result.blocks.iter().enumerate() {
        match block.kind {
            BlockKind::Paragraph | BlockKind::Heading(_) => {
                containers.push(block.range.clone());
            }
            BlockKind::FootnoteDef => {
                if let Ok(def_ix) = result
                    .footnote_defs
                    .binary_search_by_key(&block.range.start, |d| d.range.start)
                {
                    let def = &result.footnote_defs[def_ix];
                    let end = result.blocks[idx + 1..]
                        .iter()
                        .take_while(|child| child.range.start < def.content.end)
                        .find(|child| child.range.start >= def.content.start)
                        .map_or(def.content.end, |child| child.range.start);
                    if def.content.start < end {
                        containers.push(def.content.start..end);
                    }
                }
            }
            BlockKind::ListItem { .. } => {
                let mut children = Vec::new();
                for child in &result.blocks[idx + 1..] {
                    if child.range.start >= block.range.end {
                        break;
                    }
                    if child.range.start >= block.range.start && child.range.end <= block.range.end
                    {
                        children.push(child.range.clone());
                    }
                }
                let children = merge_spans(children);
                let mut pos = block.range.start;
                for child in children {
                    if pos < child.start {
                        containers.push(pos..child.start);
                    }
                    pos = pos.max(child.end);
                }
                if pos < block.range.end {
                    containers.push(pos..block.range.end);
                }
            }
            _ => {}
        }
    }
    containers.extend(table_cells.iter().cloned());
    containers.sort_unstable_by_key(|s| (s.start, s.end));
    containers
}

/// 对标 Typora 1.14.9 补齐与 `pulldown-cmark` 拆列结果不一致的表格行行内语法（如 `` `x | y` ``、`\\|`、`$a | b$`）。
fn reconcile_typora_table_cells(
    text: &str,
    options: MarkdownOptions,
    table_cells: &mut Vec<Span>,
    result: &mut Markdown,
) {
    if result.tables.is_empty() {
        return;
    }

    let shift = |span: &Span, base: usize, limit: usize| -> Option<Span> {
        if span.start < 2 || span.end < span.start {
            return None;
        }
        let s = base + (span.start - 2);
        let e = (base + (span.end - 2)).min(limit);
        (s <= e).then_some(s..e)
    };

    let cell_opts = MarkdownOptions {
        auto_link: false,
        highlight: false,
        superscript: false,
        subscript: false,
        alert: false,
        diagram: false,
        ..options
    };

    table_cells.sort_unstable_by_key(|c| c.start);
    let tables = result.tables.clone();
    let mut dirty_row_regions: Vec<Span> = Vec::new();
    let mut dirty_cell_lines: Vec<Span> = Vec::new();
    let mut added_cells: Vec<Span> = Vec::new();
    let mut added_styles: Vec<Styled> = Vec::new();
    let mut added_markers: Vec<Mark> = Vec::new();
    let mut added_links: Vec<Link> = Vec::new();
    let mut added_pictures: Vec<Picture> = Vec::new();
    let mut added_footnote_refs: Vec<FootnoteRefSpan> = Vec::new();
    let mut added_abbrs: Vec<AbbrSpan> = Vec::new();
    let mut added_replacements: Vec<Replacement> = Vec::new();
    let mut added_emojis: Vec<super::model::EmojiSpan> = Vec::new();
    let mut added_math: Vec<super::model::MathSpan> = Vec::new();

    for tbl_range in tables {
        let Some(tbl_src) = text.get(tbl_range.clone()) else {
            continue;
        };
        let typora_rows = crate::Table::cell_spans_with(tbl_src, options.inline_math);
        if typora_rows.is_empty() {
            continue;
        }

        // 收集当前表格的物理行边界（跳过第 1 行分隔行），逐行比对是否与 pulldown-cmark 分歧。
        let mut line_bounds: Vec<(usize, usize)> = Vec::new();
        let bytes = tbl_src.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            let rel_end = bytes[pos..]
                .iter()
                .position(|&b| b == b'\n')
                .unwrap_or(bytes.len() - pos);
            let mut end = pos + rel_end;
            if end > pos && bytes[end - 1] == b'\r' {
                end -= 1;
            }
            line_bounds.push((tbl_range.start + pos, tbl_range.start + end));
            pos += rel_end + usize::from(pos + rel_end < bytes.len());
        }
        if line_bounds.len() < 2 {
            continue;
        }

        for (row_idx, row_spans) in typora_rows.into_iter().enumerate() {
            let phys_idx = if row_idx == 0 { 0 } else { row_idx + 1 };
            let Some(&(line_start, line_end)) = line_bounds.get(phys_idx) else {
                break;
            };
            let typora_non_empty: Vec<Span> = row_spans
                .into_iter()
                .filter(|r| !r.is_empty())
                .map(|r| (tbl_range.start + r.start)..(tbl_range.start + r.end))
                .collect();

            let first_cell = table_cells.partition_point(|c| c.start < line_start);
            let pulldown_non_empty: Vec<Span> = table_cells[first_cell..]
                .iter()
                .take_while(|c| c.start <= line_end)
                .filter(|c| c.end <= line_end)
                .filter_map(|c| {
                    let raw = text.get(c.clone())?;
                    let lead = raw.len() - raw.trim_start().len();
                    let trail = raw.len() - raw.trim_end().len();
                    let s = c.start + lead;
                    let e = c.end.saturating_sub(trail).max(s);
                    (s < e).then_some(s..e)
                })
                .collect();

            if typora_non_empty == pulldown_non_empty {
                continue;
            }

            // 仅清理当前行单元格正文区域（严格跳过行首引用 `>` 标记），保留外层块级结构标记。
            let row_content_start = typora_non_empty
                .first()
                .map(|s| s.start)
                .into_iter()
                .chain(pulldown_non_empty.first().map(|s| s.start))
                .min()
                .unwrap_or(line_start);
            dirty_row_regions.push(row_content_start..line_end);
            dirty_cell_lines.push(line_start..line_end);

            for cell_span in typora_non_empty {
                added_cells.push(cell_span.clone());
                let Some(cell_text) = text.get(cell_span.clone()) else {
                    continue;
                };
                if cell_text.is_empty() || cell_text.contains('\n') {
                    continue;
                }
                let mut padded = String::with_capacity(2 + cell_text.len());
                padded.push_str("a ");
                padded.push_str(cell_text);
                let parsed = Markdown::parse_with(&padded, cell_opts);
                let base = cell_span.start;
                let limit = cell_span.end;

                for style in parsed.styles {
                    if matches!(
                        style.style,
                        Style::Quote
                            | Style::Bullet
                            | Style::Task(_)
                            | Style::Heading(_)
                            | Style::Rule
                            | Style::FrontMatter
                    ) {
                        continue;
                    }
                    if let Some(range) = shift(&style.range, base, limit) {
                        added_styles.push(Styled {
                            range,
                            style: style.style,
                        });
                    }
                }
                for mark in parsed.markers {
                    if mark.block {
                        continue;
                    }
                    if let (Some(owner), Some(token)) =
                        (shift(&mark.owner, base, limit), shift(&mark.token, base, limit))
                        && !token.is_empty()
                    {
                        added_markers.push(Mark {
                            owner,
                            token,
                            block: false,
                            hard_break: mark.hard_break,
                        });
                    }
                }
                for link in parsed.links {
                    if let Some(range) = shift(&link.range, base, limit) {
                        added_links.push(Link {
                            range,
                            target: link.target,
                            label: link.label,
                            destination: link
                                .destination
                                .as_ref()
                                .and_then(|d| shift(d, base, limit)),
                        });
                    }
                }
                for pic in parsed.pictures {
                    if let Some(range) = shift(&pic.range, base, limit) {
                        added_pictures.push(Picture {
                            range,
                            target: pic.target,
                            alt: pic.alt,
                            block: false,
                            sizing: pic.sizing,
                        });
                    }
                }
                for fref in parsed.footnote_refs {
                    if let (Some(range), Some(open), Some(label), Some(close)) = (
                        shift(&fref.range, base, limit),
                        shift(&fref.open, base, limit),
                        shift(&fref.label, base, limit),
                        shift(&fref.close, base, limit),
                    ) {
                        added_footnote_refs.push(FootnoteRefSpan {
                            range,
                            open,
                            label,
                            close,
                            key: fref.key,
                        });
                    }
                }
                for abbr in parsed.abbrs {
                    if let Some(range) = shift(&abbr.range, base, limit) {
                        added_abbrs.push(AbbrSpan {
                            range,
                            title: abbr.title,
                        });
                    }
                }
                for rep in parsed.replacements {
                    if let Some(range) = shift(&rep.range, base, limit) {
                        added_replacements.push(Replacement {
                            range,
                            text: rep.text,
                            line_break: rep.line_break,
                        });
                    }
                }
                for emoji in parsed.emojis {
                    if let Some(range) = shift(&emoji.range, base, limit) {
                        added_emojis.push(super::model::EmojiSpan {
                            range,
                            glyph: emoji.glyph,
                        });
                    }
                }
                for math in parsed.math {
                    if math.kind != MathKind::Inline {
                        continue;
                    }
                    if let (Some(range), Some(open), Some(close), Some(content)) = (
                        shift(&math.range, base, limit),
                        shift(&math.open, base, limit),
                        shift(&math.close, base, limit),
                        shift(&math.content, base, limit),
                    ) {
                        added_math.push(super::model::MathSpan {
                            range,
                            open,
                            close,
                            content,
                            kind: MathKind::Inline,
                            delimiter: math.delimiter,
                        });
                    }
                }
            }
        }
    }

    if !dirty_row_regions.is_empty() {
        let dirty_rows = merge_spans(dirty_row_regions);
        let dirty_lines = merge_spans(dirty_cell_lines);

        result.styles.retain(|s| {
            matches!(s.style, Style::Quote | Style::Bullet | Style::Task(_))
                || !overlaps_merged(&dirty_rows, &s.range)
        });
        result
            .markers
            .retain(|m| m.block || !overlaps_merged(&dirty_rows, &m.token));
        result
            .links
            .retain(|l| !overlaps_merged(&dirty_rows, &l.range));
        result
            .pictures
            .retain(|p| !overlaps_merged(&dirty_rows, &p.range));
        result
            .footnote_refs
            .retain(|f| !overlaps_merged(&dirty_rows, &f.range));
        result
            .abbrs
            .retain(|a| !overlaps_merged(&dirty_rows, &a.range));
        result
            .replacements
            .retain(|r| !overlaps_merged(&dirty_rows, &r.range));
        result
            .emojis
            .retain(|e| !overlaps_merged(&dirty_rows, &e.range));
        result
            .math
            .retain(|m| m.kind != MathKind::Inline || !overlaps_merged(&dirty_rows, &m.range));
        table_cells.retain(|c| !overlaps_merged(&dirty_lines, c));

        result.styles.extend(added_styles);
        result.markers.extend(added_markers);
        result.links.extend(added_links);
        result.pictures.extend(added_pictures);
        result.footnote_refs.extend(added_footnote_refs);
        result.abbrs.extend(added_abbrs);
        result.replacements.extend(added_replacements);
        result.emojis.extend(added_emojis);
        let has_added_math = !added_math.is_empty();
        result.math.extend(added_math);
        table_cells.extend(added_cells);
        if has_added_math {
            result.math.sort_by_key(|m| m.range.start);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_link_destination_excludes_title_and_angle_delimiters() {
        for (text, expected) in [
            (r#"前 [![图](local.png)](https://example.com/a(b) "标题 )") 后"#, "https://example.com/a(b)"),
            (r#"前 [![图](local.png)](<https://example.com/a\>b> "标题") 后"#, r"https://example.com/a\>b"),
            ("前 [![图](local.png)](https://example.com/a(b)\n \"标题\") 后", "https://example.com/a(b)"),
        ] {
            let mut md = Markdown::parse(text);
            let span = md.links[0].destination.clone().unwrap();
            assert_eq!(&text[span.clone()], expected);
            assert!(md.links_enclosing(&md.pictures[0].range).next().is_some());

            // 局部合并及后续输入需要一起平移目标地址的字节坐标。
            let prefix = "前言\n\n";
            md.merge_block(text, prefix.len()..prefix.len() + text.len(), 2);
            let shifted = span.start + prefix.len()..span.end + prefix.len();
            assert_eq!(md.links.last().unwrap().destination.as_ref(), Some(&shifted));
            md.patch(0..0, "首".len(), true, 0, None);
            let shifted = shifted.start + "首".len()..shifted.end + "首".len();
            assert_eq!(md.links.last().unwrap().destination.as_ref(), Some(&shifted));
        }
        let md = Markdown::parse("前 ![[图](https://example.com)](local.png) 后");
        assert!(!md.links.is_empty());
        assert!(md.links_enclosing(&md.pictures[0].range).next().is_none());
    }

    #[test]
    fn find_html_img_tags_handles_multibyte_after_short_tag() {
        let html = "<p>折叠面板内部内容</p>\n<img src=\"a.png\" alt=\"图\" />\n<b>粗体</b>";
        let tags = find_html_img_tags(html);
        assert_eq!(tags.len(), 1);
        assert_eq!(&html[tags[0].clone()], "<img src=\"a.png\" alt=\"图\" />");
    }

    #[test]
    fn parse_html_block_with_multibyte_short_tag_does_not_panic() {
        let md = "<details>\n<summary>标题</summary>\n<p>折叠面板内部内容</p>\n</details>\n";
        let parsed = Markdown::parse(md);
        assert!(!parsed.html_blocks.is_empty());
    }

    #[test]
    fn inline_br_tags_parse_as_line_break_replacements() {
        let src = "| a | b |\n| - | - |\n| x<br>y<BR/>z<br />w | ok |";
        let md = Markdown::parse(src);
        let brs: Vec<&str> = md
            .replacements
            .iter()
            .filter(|r| r.line_break)
            .map(|r| &src[r.range.clone()])
            .collect();
        assert_eq!(brs, vec!["<br>", "<BR/>", "<br />"]);
    }

    #[test]
    fn hard_break_marks_identify_only_parsed_line_breaks() {
        for (text, expected) in [
            ("甲  \n乙", Some(("  ", "\n", HardBreakKind::Spaces))),
            ("甲   \r\n乙", Some(("   ", "\r\n", HardBreakKind::Spaces))),
            ("甲\\\n乙", Some(("\\", "\n", HardBreakKind::Backslash))),
            ("甲 \t\n乙", Some((" \t", "\n", HardBreakKind::OtherWhitespace))),
            ("甲 \n乙", None),
            ("甲  ", None),
            ("甲  \n", None),
            ("甲  \n\n乙", None),
            ("甲  \n# 乙", None),
            ("甲<br/>\n乙", None),
            ("反引号：\x60甲  \n乙\x60", None),
            ("\x60\x60\x60\n甲  \n乙\n\x60\x60\x60", None),
        ] {
            let parsed = Markdown::parse(text);
            let marks: Vec<_> = parsed
                .markers
                .iter()
                .filter_map(|mark| mark.hard_break.map(|kind| {
                    (&text[mark.token.clone()], &text[mark.token.end..mark.owner.end], kind)
                }))
                .collect();
            assert_eq!(marks, expected.into_iter().collect::<Vec<_>>(), "{text:?}");
        }
    }

    #[test]
    fn hard_break_metadata_survives_patch_and_block_merge() {
        let prefix = "首段\r\n\r\n";
        let start = prefix.len();
        let block = "甲  \r\n乙";
        let text = format!("{prefix}{block}");
        let mut parsed = Markdown::parse(&text);
        let insertion = "新".len();
        let token = start + "甲".len() + insertion..start + "甲  ".len() + insertion;
        parsed.patch(0..0, insertion, true, 0, None);
        let mark = parsed.markers_in(token.clone()).next().unwrap();
        assert_eq!(mark.hard_break, Some(HardBreakKind::Spaces));
        assert_eq!(mark.token, token);
        assert_eq!(mark.owner, token.start..token.end + "\r\n".len());

        parsed.patch(token.start..token.start + 1, 0, true, 0, None);
        assert!(parsed.markers.iter().all(|mark| mark.hard_break.is_none()));
        let block = "甲   \r\n乙";
        let start = start + insertion;
        parsed.merge_block(block, start..start + block.len(), 2);
        let mark = parsed.markers.iter().find(|mark| mark.hard_break.is_some()).unwrap();
        assert_eq!(mark.hard_break, Some(HardBreakKind::Spaces));
        assert_eq!(mark.token, start + "甲".len()..start + "甲   ".len());
        assert_eq!(mark.owner.end, start + "甲   \r\n".len());
    }

    #[test]
    fn ordered_list_item_marks_use_visual_sequential_numbers() {
        let fixed_one = "1. 第一项\n1. 第二项\n1. 第三项\n";
        let md = Markdown::parse(fixed_one);
        let nums: Vec<Option<u64>> = md.item_marks.iter().map(|m| m.number).collect();
        assert_eq!(nums, vec![Some(1), Some(2), Some(3)]);

        let custom_start = "5. 起始五\n1. 顺延六\n   1. 子一\n   1. 子二\n1. 顺延七\n";
        let md2 = Markdown::parse(custom_start);
        let nums2: Vec<Option<u64>> = md2.item_marks.iter().map(|m| m.number).collect();
        assert_eq!(nums2, vec![Some(5), Some(6), Some(1), Some(2), Some(7)]);
    }

    #[test]
    fn deep_lists_long_lists_and_deep_quotes_never_truncate_depth_or_marks() {
        // 1. 20 层嵌套列表：item_depth 与 item_mark_at 在任意深度均不截断。
        let mut deep_list = String::new();
        for depth in 0..20 {
            deep_list.push_str(&"  ".repeat(depth));
            deep_list.push_str(&format!("- L{depth}\n"));
        }
        let md_deep = Markdown::parse(&deep_list);
        for depth in 0..20 {
            let needle = format!("- L{depth}");
            let pos = deep_list.find(&needle).unwrap();
            assert_eq!(
                md_deep.item_depth(pos),
                depth + 1,
                "深度 {depth} 列表项的 item_depth 不应截断"
            );
            let mark = md_deep.item_mark_at(pos).expect("深层列表项应命中 ItemMark");
            assert_eq!(&deep_list[mark.marker.clone()], "- ");
        }

        // 2. 长列表外层包含 >70 个子项后紧跟续行：突破旧 .take(16) / .take(64) 上限。
        let mut long_list = String::from("- parent\n");
        for i in 0..75 {
            long_list.push_str(&format!("  - child {i}\n"));
        }
        long_list.push_str("  - tail\n");
        let md_long = Markdown::parse(&long_list);
        let tail_pos = long_list.find("- tail").unwrap();
        assert_eq!(md_long.item_depth(tail_pos), 2);
        let tail_mark = md_long.item_mark_at(tail_pos).unwrap();
        assert_eq!(&long_list[tail_mark.marker.clone()], "- ");
        let tail_line = long_list[..tail_pos].bytes().filter(|&b| b == b'\n').count();
        assert!(md_long.blocks_at_line(tail_line).count() >= 3);

        // 3. 20 层嵌套引用：quote_depth 不截断。
        let deep_quote = format!("{}深层引用\n", "> ".repeat(20));
        let md_q = Markdown::parse(&deep_quote);
        let text_pos = deep_quote.find("深层引用").unwrap();
        assert_eq!(md_q.quote_depth(text_pos), 20);
    }

    #[test]
    fn pretty_indent_list_marker_hides_alignment_spaces_but_preserves_indented_code() {
        let src = "-   正文\n1.  有序\n-     code\n-\t制表\n";
        let md = Markdown::parse(src);
        assert_eq!(md.item_marks.len(), 4);
        assert_eq!(&src[md.item_marks[0].marker.clone()], "-   ");
        assert_eq!(&src[md.item_marks[0].content..md.item_marks[0].content + "正文".len()], "正文");
        assert_eq!(&src[md.item_marks[1].marker.clone()], "1.  ");
        assert_eq!(&src[md.item_marks[1].content..md.item_marks[1].content + "有序".len()], "有序");
        // 标记后 5 空格按 CommonMark 仅消费 1 空格，其余 4 空格留给缩进代码块。
        assert_eq!(&src[md.item_marks[2].marker.clone()], "- ");
        assert_eq!(&src[md.item_marks[3].marker.clone()], "-\t");
    }

    #[test]
    fn emoji_next_to_inline_math_in_heading_is_scanned_while_math_content_is_skipped() {
        let opts = MarkdownOptions {
            highlight: true,
            superscript: true,
            subscript: true,
            inline_math: true,
            ..MarkdownOptions::default()
        };
        let src = "#### [样本] :smile:、$E=mc^2$ 与 :rocket: 的标题 $:tada:$";
        let md = Markdown::parse_with(src, opts);
        let found: Vec<_> = md
            .emojis
            .iter()
            .map(|e| (&src[e.range.clone()], e.glyph))
            .collect();
        assert_eq!(found, vec![(":smile:", "😄"), (":rocket:", "🚀")]);
    }

    #[test]
    fn four_star_line_becomes_rule_after_leaving_edit_line_while_keeping_empty_bold_editable() {
        // 仍在编辑该行时，编辑行守护保留空加粗占位，不提前变成水平分割线。
        let editing = Markdown::parse_live("****", MarkdownOptions::all(), Some(0));
        assert!(!editing.blocks.iter().any(|b| b.kind == BlockKind::Rule));
        assert!(!editing.styles.iter().any(|s| s.style == Style::Rule));
        assert!(editing.empty_pairs.contains(&(0..4)));

        // 按 Enter 离开编辑行或直接加载文件时，**** 对齐 Typora 解析为水平分割线且不写入 empty_pairs。
        for (doc, edit_line) in [
            ("****\n\n", Some(2)),
            ("****\n\n", None),
            ("Hello\n\n****\n\n", Some(4)),
            ("> ****\n> ", Some(1)),
            ("- ****\n- ", Some(1)),
        ] {
            let md = Markdown::parse_live(doc, MarkdownOptions::all(), edit_line);
            assert!(
                md.blocks.iter().any(|b| b.kind == BlockKind::Rule),
                "`{doc:?}` 应解析为水平分割线"
            );
            assert!(
                md.styles.iter().any(|s| s.style == Style::Rule),
                "`{doc:?}` 应生成 Style::Rule"
            );
            let pos = doc.find("****").unwrap();
            assert!(
                !md.empty_pairs.iter().any(|r| r.start <= pos && pos < r.end),
                "`{doc:?}` 的 **** 已是分割线，不应残留 empty_pairs 阻止隐藏标记"
            );
        }

        // 行内空加粗与空删除线仍保留在 empty_pairs 中。
        let inline = Markdown::parse_live("前文 **** 后文", MarkdownOptions::all(), None);
        assert!(!inline.blocks.iter().any(|b| b.kind == BlockKind::Rule));
        let inline_pos = "前文 ".len();
        assert!(inline.empty_pairs.contains(&(inline_pos..inline_pos + 4)));

        let strike_empty = Markdown::parse_live("前文 ~~~~ 后文", MarkdownOptions::all(), None);
        let strike_pos = "前文 ".len();
        assert!(strike_empty.empty_pairs.contains(&(strike_pos..strike_pos + 4)));
    }

    #[test]
    fn typora_emphasis_matches_reference_lines() {
        fn styles_of(doc: &str, opts: MarkdownOptions) -> (Markdown, Vec<(&str, Style)>) {
            let md = Markdown::parse_live(doc, opts, None);
            let list: Vec<_> = md
                .styles
                .iter()
                .filter(|s| matches!(s.style, Style::Strong | Style::Emphasis))
                .map(|s| (&doc[s.range.clone()], s.style))
                .collect();
            (md, list)
        }

        // 1. Typora 1.14.9：多重星号切分（整行）。
        let line1 = "多重星号切分（CommonMark Rule of 3）：***a***、****a****、*****a*****、******a******";
        let (md1, s1) = styles_of(line1, MarkdownOptions::all());
        assert_eq!(
            s1,
            vec![
                ("***a***", Style::Emphasis),
                ("**a**", Style::Strong),
                ("****", Style::Strong),
                ("****", Style::Strong),
                ("*****", Style::Strong),
                ("*****", Style::Strong),
                ("******", Style::Strong),
                ("******", Style::Strong),
            ]
        );
        // `****a****` 的两个空粗体进入 empty_pairs，`*****a*****` 与 `******a******` 的外层定界符正常隐藏。
        let empty1: Vec<_> = md1.empty_pairs.iter().map(|r| &line1[r.clone()]).collect();
        assert_eq!(empty1, vec!["****", "****"]);

        // 2. Typora 1.14.9：不对称交叉（整行）。
        let line2 = "不对称交叉：a*b**c***d、foo**bar*baz*、*foo**bar**、*foo**bar***、**foo*bar***";
        let (md2, s2) = styles_of(line2, MarkdownOptions::all());
        assert_eq!(
            s2,
            vec![
                ("*b**c***", Style::Emphasis),
                ("**c**", Style::Strong),
                ("**bar*baz*、*foo**", Style::Strong),
                ("*baz*", Style::Emphasis),
                ("**、*foo**", Style::Strong),
                ("***、**foo*", Style::Emphasis),
                ("**、**", Style::Strong),
            ]
        );
        assert!(md2.empty_pairs.is_empty());

        // 3. Typora 1.14.9：英文引号边界对照（整行）。
        let line3 = "英文边界对照：a**\"b\"**c、a**\"b\"c**d、a**b\"c\"**d";
        let (md3, s3) = styles_of(line3, MarkdownOptions::all());
        assert_eq!(
            s3,
            vec![
                ("**\"b\"**", Style::Strong),
                ("**\"b\"c**", Style::Strong),
                ("**b\"c\"**", Style::Strong),
            ]
        );
        assert!(md3.empty_pairs.is_empty());

        // 4. 词内下划线、通配符、乘法星号、嵌套代码/链接与转义。
        for plain in [
            "foo_bar_baz",
            "MAX_RETRY_COUNT_V2",
            "2 * 3 * 4 = 24",
            "*.md 和 *.txt",
            r"\*not italic\*",
        ] {
            let (_, styles) = styles_of(plain, MarkdownOptions::all());
            assert!(styles.is_empty(), "`{plain}` 不应产生强调，实际: {styles:?}");
        }
        let (_, nested) = styles_of("**foo_bar_** 与 **粗体 `a*b` [链接](https://x.com/a*b)**", MarkdownOptions::all());
        assert_eq!(
            nested,
            vec![
                ("**foo_bar_**", Style::Strong),
                ("**粗体 `a*b` [链接](https://x.com/a*b)**", Style::Strong),
            ]
        );
    }

    #[test]
    fn relaxed_images_and_empty_html_src_parse_consistently() {
        // 1. 行内未加尖括号且含中文、空格、配对括号的本地路径。
        let inline_doc = "不存在的本地图：![缺失本地图片](./assets/不存在的 中文 (1).png)";
        let md = Markdown::parse(inline_doc);
        assert_eq!(md.pictures.len(), 1);
        assert_eq!(md.pictures[0].alt, "缺失本地图片");
        assert_eq!(md.pictures[0].target, "./assets/不存在的 中文 (1).png");
        assert!(!md.pictures[0].block);
        assert_eq!(
            &inline_doc[md.pictures[0].range.clone()],
            "![缺失本地图片](./assets/不存在的 中文 (1).png)"
        );

        // 2. 独立块级图 + 转义 alt + 尾部 title。
        let block_doc = "![alt\\[1\\]](./a b/c (2).png \"标题\")\n";
        let md_block = Markdown::parse(block_doc);
        assert_eq!(md_block.pictures.len(), 1);
        assert_eq!(md_block.pictures[0].alt, "alt[1]");
        assert_eq!(md_block.pictures[0].target, "./a b/c (2).png");
        assert!(md_block.pictures[0].block);

        // 3. 路径内下划线不应误判为强调样式。
        let under_doc = "![图](./assets/my_dir _v2_ file.png)";
        let md_under = Markdown::parse(under_doc);
        assert_eq!(md_under.pictures.len(), 1);
        assert!(
            md_under.styles.iter().all(|s| !matches!(s.style, Style::Emphasis | Style::Strong)),
            "图片路径内不应残留强调样式: {:?}",
            md_under.styles
        );

        // 4. 代码块、行内代码与转义 `\![` 不应触发放宽图片解析。
        let ignored = "`![code](./a b.png)`\n\\![esc](./a b.png)\n\n```\n![fence](./a b.png)\n```\n";
        assert!(Markdown::parse(ignored).pictures.is_empty());

        // 5. 表格单元格内的未转义空格图片不得越过 `|`。
        let tbl = "| 图 | 后 |\n| --- | --- |\n| ![缺失](./a b.png) | 文本 |\n";
        let md_tbl = Markdown::parse(tbl);
        assert_eq!(md_tbl.pictures.len(), 1);
        assert_eq!(md_tbl.pictures[0].target, "./a b.png");

        // 6. 空 `src=""` 或仅含 `alt` 的 HTML `<img>` 统一纳入 `pictures`。
        let html_doc = "<img src=\"\" alt=\"空地址\" /> 和 <img alt=\"仅alt\" />";
        let md_html = Markdown::parse(html_doc);
        assert_eq!(md_html.pictures.len(), 2);
        assert_eq!(md_html.pictures[0].target, "");
        assert_eq!(md_html.pictures[0].alt, "空地址");
        assert_eq!(md_html.pictures[1].target, "");
        assert_eq!(md_html.pictures[1].alt, "仅alt");
    }

    #[test]
    fn outer_indent_list_items_emit_item_marks_styles_and_numbers() {
        // 1. 宽松列表 2 空格续段后的 4 空格子项：对齐 Typora 1.14.9 为二级列表而非代码块。
        let loose = "- 宽松项 1 第一段\n\n  宽松项 1 第二段（2 空格缩进；严格模式 vs 4 空格对齐）\n\n    - 缩进 4 空格的子项（注意不要误判成代码块）";
        let line4_start = loose.rfind('\n').unwrap() + 1;
        let line4 = &loose[line4_start..];
        let body_start = loose.find("缩进 4 空格的子项").unwrap();
        let md = Markdown::parse_with(loose, MarkdownOptions::all());
        assert!(md.code_blocks.is_empty(), "不得误判为代码块");
        assert_eq!(md.item_marks.len(), 2, "应生成外层与子项两个 ItemMark");
        assert_eq!(md.item_depth_on_line(line4_start, line4), 2);
        let sub_mark = md
            .item_mark_on_line(line4_start, line4)
            .expect("4 空格子项应命中 ItemMark");
        assert_eq!(&loose[sub_mark.marker.clone()], "- ");
        assert_eq!(sub_mark.content, body_start);
        assert_eq!(
            md.list_indent_hide_range(line4_start, line4),
            Some(line4_start..line4_start + 4)
        );
        assert_eq!(md.live_content_start(line4_start, line4), body_start);
        let bullet_count = md
            .styles
            .iter()
            .filter(|s| s.style == Style::Bullet)
            .count();
        assert_eq!(bullet_count, 2);
        let tree = crate::BlockTree::build(loose, &md);
        assert_eq!(tree.items.len(), 1);
        assert!(matches!(tree.items[0].kind, crate::TopBlockKind::List { ordered: false }));

        // 2. 紧凑 4 空格子项、有序列表 5 空格子项、顶层 1–3 空格有序/无序列表、引用内缩进列表与 Tab 子项。
        let tight_4sp = "- 父项\n    - 紧凑四空格子项";
        let md_tight = Markdown::parse(tight_4sp);
        let t_ls = tight_4sp.find('\n').unwrap() + 1;
        assert_eq!(md_tight.item_marks.len(), 2);
        assert_eq!(md_tight.item_depth_on_line(t_ls, &tight_4sp[t_ls..]), 2);
        assert_eq!(
            &tight_4sp[md_tight.item_mark_on_line(t_ls, &tight_4sp[t_ls..]).unwrap().marker.clone()],
            "- "
        );

        let ol_5sp = "1. 有序一\n\n   续段\n\n     1. 五空格有序子一\n     1. 五空格有序子二";
        let md_ol = Markdown::parse(ol_5sp);
        assert!(md_ol.code_blocks.is_empty());
        let nums: Vec<Option<u64>> = md_ol.item_marks.iter().map(|m| m.number).collect();
        assert_eq!(nums, vec![Some(1), Some(1), Some(2)]);

        let top_indented = "  - 顶层两空格\n\n   3. 顶层三空格有序一\n   1. 顶层三空格有序二";
        let md_top = Markdown::parse(top_indented);
        assert_eq!(md_top.item_marks.len(), 3);
        assert_eq!(md_top.item_depth_on_line(0, "  - 顶层两空格"), 1);
        assert_eq!(
            md_top.item_marks.iter().map(|m| m.number).collect::<Vec<_>>(),
            vec![None, Some(3), Some(4)]
        );

        let quoted = ">   - 引用缩进一级\n>     - 引用缩进二级";
        let md_q = Markdown::parse(quoted);
        let q_l2 = quoted.find('\n').unwrap() + 1;
        assert_eq!(md_q.item_marks.len(), 2);
        assert_eq!(md_q.item_depth_on_line(0, &quoted[..q_l2 - 1]), 1);
        assert_eq!(md_q.item_depth_on_line(q_l2, &quoted[q_l2..]), 2);
        assert_eq!(
            md_q.live_content_start(q_l2, &quoted[q_l2..]),
            quoted.find("引用缩进二级").unwrap()
        );

        let task_sub = "- 父项\n\n  续段\n\n    - [x] 四空格子任务";
        let md_task = Markdown::parse(task_sub);
        let task_ls = task_sub.rfind('\n').unwrap() + 1;
        assert_eq!(md_task.item_marks.len(), 2);
        assert_eq!(md_task.tasks.len(), 1);
        assert!(md_task.tasks[0].checked);
        assert_eq!(
            md_task.live_content_start(task_ls, &task_sub[task_ls..]),
            task_sub.find("四空格子任务").unwrap()
        );
        assert_eq!(
            md_task
                .styles
                .iter()
                .filter(|s| s.style == Style::Bullet)
                .count(),
            2
        );

        let tab_sub = "- 父项\n\n  续段\n\n\t- 制表子项";
        let md_tab = Markdown::parse(tab_sub);
        let tab_ls = tab_sub.rfind('\n').unwrap() + 1;
        assert_eq!(md_tab.item_marks.len(), 2);
        assert_eq!(md_tab.item_depth_on_line(tab_ls, &tab_sub[tab_ls..]), 2);
        assert_eq!(
            &tab_sub[md_tab.item_mark_on_line(tab_ls, &tab_sub[tab_ls..]).unwrap().marker.clone()],
            "- "
        );

        // 3. CommonMark 边界反向验证：`- ` 下 6 空格（扣除父项 2 列后仍余 4 空格）保持为缩进代码块。
        let six_sp_code = "- 项 1\n\n  第二段\n\n      - 缩进 6 空格";
        let md_code = Markdown::parse(six_sp_code);
        assert_eq!(md_code.item_marks.len(), 1);
        assert_eq!(md_code.code_blocks.len(), 1);
    }

    #[test]
    fn parses_inline_html_compound_style_shorthands_and_colors() {
        let src = r#"示例：<span style="color:#1a73e8;background:#e8f0fe;font-weight:bold;text-decoration:underline">复合 style 样式</span>"#;
        let md = Markdown::parse(src);
        let styles: Vec<Style> = md.styles.iter().map(|s| s.style).collect();
        assert!(styles.contains(&Style::HtmlTextColor(0x1a73e8ff)), "{styles:?}");
        assert!(styles.contains(&Style::HtmlBackground(0xe8f0feff)), "{styles:?}");
        assert!(styles.contains(&Style::Strong), "{styles:?}");
        assert!(styles.contains(&Style::Underline), "{styles:?}");

        let extended = concat!(
            r#"<span style="font-family:微软雅黑体; COLOR: #0af ! important; BACKGROUND: no-repeat rgba(26, 115, 232, 0.2); FONT-WEIGHT: 600; FONT-STYLE: italic; TEXT-DECORATION: underline line-through">全套</span> "#,
            r#"<span style="color: red; background-color: #11223380">命名与八位色</span> "#,
            r#"<mark style="background: transparent">无底色标记</mark>"#,
        );
        let md_ext = Markdown::parse(extended);
        let styles_in = |needle: &str| -> Vec<Style> {
            let pos = extended.find(needle).unwrap();
            md_ext
                .styles
                .iter()
                .filter(|s| s.range.contains(&pos))
                .map(|s| s.style)
                .collect()
        };
        let full = styles_in("全套");
        assert!(full.contains(&Style::HtmlTextColor(0x00aaffff)), "{full:?}");
        assert!(full.contains(&Style::HtmlBackground(0x1a73e833)), "{full:?}");
        assert!(full.contains(&Style::Strong), "{full:?}");
        assert!(full.contains(&Style::Emphasis), "{full:?}");
        assert!(full.contains(&Style::Underline), "{full:?}");
        assert!(full.contains(&Style::Strike), "{full:?}");

        let named = styles_in("命名与八位色");
        assert!(named.contains(&Style::HtmlTextColor(0xff0000ff)), "{named:?}");
        assert!(named.contains(&Style::HtmlBackground(0x11223380)), "{named:?}");

        let transparent_mark = styles_in("无底色标记");
        assert!(
            !transparent_mark
                .iter()
                .any(|s| matches!(s, Style::Highlight | Style::HtmlBackground(_))),
            "transparent 背景不应回退为默认高亮或绘制不可见胶囊：{transparent_mark:?}"
        );
    }

    #[test]
    fn html_img_sizing_clamps_extreme_values_and_rejects_invalid() {
        let md = Markdown::parse(
            r#"<img src="a.png" width="999999" height="-50" style="zoom: 99999%;" />"#,
        );
        assert_eq!(md.pictures.len(), 1);
        let s = md.pictures[0].sizing;
        assert_eq!(s.width, Some(IMAGE_DIM_MAX_PX));
        assert_eq!(s.height, None);
        assert_eq!(s.zoom, Some(IMAGE_ZOOM_MAX));

        let md_extreme = Markdown::parse(
            r#"<img src="b.png" width="NaN" height="1e38" style="zoom: 1e35;" />"#,
        );
        assert_eq!(md_extreme.pictures.len(), 1);
        let se = md_extreme.pictures[0].sizing;
        assert_eq!(se.width, None);
        assert_eq!(se.height, Some(IMAGE_DIM_MAX_PX));
        assert_eq!(se.zoom, Some(IMAGE_ZOOM_MAX));

        assert_eq!(parse_css_px("0.5px"), Some(IMAGE_DIM_MIN_PX));
        assert_eq!(parse_css_px("2rem"), Some(32.0));
        assert_eq!(parse_css_px("50%"), None);
        assert_eq!(parse_css_px("-10px"), None);
        assert_eq!(parse_css_px("NaN"), None);
        assert_eq!(parse_css_zoom("0.001%"), Some(IMAGE_ZOOM_MIN));
        assert_eq!(parse_css_zoom("-50%"), None);
        assert_eq!(parse_css_zoom("NaN"), None);
    }

    #[test]
    fn table_terminates_before_non_pipe_lines_across_top_level_quotes_lists_and_inline_spans() {
        let opts = MarkdownOptions::all();

        // 1. 顶层标准表 + 紧邻富文本多行段落（含加粗、链接、行内公式）
        let doc1 = "| A | B |\n| --- | --- |\n| 1 | 2 |\n紧邻**加粗**与[链接](https://a.com)和$x+y$\n第二行软折行\n";
        let md1 = Markdown::parse_with(doc1, opts);
        assert_eq!(md1.tables.len(), 1);
        let t1 = crate::Table::parse_with(&doc1[md1.tables[0].clone()], true).unwrap();
        assert_eq!(t1.rows, vec![vec!["A", "B"], vec!["1", "2"]]);
        let p1_start = doc1.find("紧邻").unwrap();
        assert!(md1.blocks.iter().any(|b| {
            b.kind == BlockKind::Paragraph && b.range.start == p1_start && b.range.end > p1_start
        }));
        assert!(md1.styles.iter().any(|s| s.style == Style::Strong && s.range.start >= p1_start));
        assert!(md1.links.iter().any(|l| l.range.start >= p1_start));
        assert!(md1.math.iter().any(|m| m.range.start >= p1_start));

        // 2. 仅表头表 + 紧邻段落
        let doc2 = "| H1 | H2 |\n| --- | --- |\n表头后紧邻段落";
        let md2 = Markdown::parse_with(doc2, opts);
        assert_eq!(md2.tables.len(), 1);
        assert_eq!(
            crate::Table::parse(&doc2[md2.tables[0].clone()]).unwrap().rows,
            vec![vec!["H1", "H2"]]
        );
        assert!(md2.blocks.iter().any(|b| b.kind == BlockKind::Paragraph));

        // 3. 紧邻 `a \| b` / `` `x | y` `` / `$a | b$` 均收束表格；`$1 | $2` 仍保留为数据行
        for trailing in [r"a \| b", "`x | y`", "$a | b$"] {
            let doc = format!("a | b\n- | -\n1 | 2\n{trailing}\n");
            let md = Markdown::parse_with(&doc, opts);
            assert_eq!(md.tables.len(), 1, "trailing={trailing}");
            assert_eq!(
                crate::Table::parse_with(&doc[md.tables[0].clone()], true)
                    .unwrap()
                    .rows,
                vec![vec!["a", "b"], vec!["1", "2"]],
                "trailing={trailing}"
            );
            let pos = doc.find(trailing).unwrap();
            assert!(
                md.blocks.iter().any(|b| {
                    b.kind == BlockKind::Paragraph && b.range.start <= pos && pos < b.range.end
                }),
                "trailing={trailing} 应另起段落"
            );
            if trailing == "$a | b$" {
                assert!(
                    md.math.iter().any(|m| m.range.start == pos),
                    "`$a | b$` 段落应正确解析为行内公式"
                );
            }
        }
        let currency = "a | b\n- | -\n1 | 2\n$1 | $2\n";
        let md_cur = Markdown::parse_with(currency, opts);
        assert_eq!(
            crate::Table::parse_with(&currency[md_cur.tables[0].clone()], true)
                .unwrap()
                .rows,
            vec![vec!["a", "b"], vec!["1", "2"], vec!["$1", "$2"]]
        );

        // 4. 引用块内嵌套表格 + 紧邻引用段落：收束表格且外层引用块不断裂
        let quoted = "> | A | B |\n> | --- | --- |\n> | 1 | 2 |\n> 引用内紧邻段落\n";
        let md_q = Markdown::parse_with(quoted, opts);
        assert_eq!(md_q.tables.len(), 1);
        assert_eq!(md_q.quotes.len(), 1, "引用块不应被表格收束哨兵拆断");
        assert_eq!(
            crate::Table::parse(&quoted[md_q.tables[0].clone()])
                .unwrap()
                .rows,
            vec![vec!["A", "B"], vec!["1", "2"]]
        );
        let q_para = quoted.find("引用内紧邻段落").unwrap();
        assert!(md_q.blocks.iter().any(|b| {
            b.kind == BlockKind::Paragraph && b.range.start <= q_para && q_para < b.range.end
        }));

        // 5. 列表内嵌套表格 + 紧邻列表子段
        let listed = "- | A | B |\n  | --- | --- |\n  | 1 | 2 |\n  列表内紧邻子段\n";
        let md_l = Markdown::parse_with(listed, opts);
        assert_eq!(md_l.tables.len(), 1);
        assert_eq!(md_l.items.len(), 1);
        assert_eq!(
            crate::Table::parse(&listed[md_l.tables[0].clone()])
                .unwrap()
                .rows,
            vec![vec!["A", "B"], vec!["1", "2"]]
        );
        let l_para = listed.find("列表内紧邻子段").unwrap();
        assert!(md_l.blocks.iter().any(|b| {
            b.kind == BlockKind::Paragraph && b.range.start <= l_para && l_para < b.range.end
        }));

        // 6. 列表内嵌引用表格 + 紧邻引用段落：哨兵保留列表缩进与 `>`，外层列表与引用均不断裂
        let list_quoted = "- > | A | B |\n  > | --- | --- |\n  > | 1 | 2 |\n  > 列表内引用段落\n";
        let md_lq = Markdown::parse_with(list_quoted, opts);
        assert_eq!(md_lq.tables.len(), 1);
        assert_eq!(md_lq.items.len(), 1, "外层列表项不应被哨兵打断");
        assert_eq!(md_lq.quotes.len(), 1, "内层引用块不应被哨兵拆断");
        assert_eq!(
            crate::Table::parse(&list_quoted[md_lq.tables[0].clone()])
                .unwrap()
                .rows,
            vec![vec!["A", "B"], vec!["1", "2"]]
        );
        let lq_para = list_quoted.find("列表内引用段落").unwrap();
        assert!(md_lq.blocks.iter().any(|b| {
            b.kind == BlockKind::Paragraph && b.range.start <= lq_para && lq_para < b.range.end
        }));

        // 7. 围栏代码块内伪表格不受哨兵影响
        let fenced = "```md\na | b\n- | -\n1 | 2\nplain\n```\n";
        let md_f = Markdown::parse_with(fenced, opts);
        assert!(md_f.tables.is_empty());
        assert_eq!(md_f.code_blocks.len(), 1);
    }
}
