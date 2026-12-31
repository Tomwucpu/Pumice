//! 对标 Typora 1.14.9 的 HTML/SVG 块预扫描与 Type 2 注释掩码（支持 `O(log K)` 字节回映）。
//!
//! 在 `guard::prepare_fences_and_edit_line` 之后、`math::prepare` 与 `inject_empty_list_sentinels` 之前执行：
//! 1. 按 Typora `BLOCK_OPEN_REG` 与 `depth` 嵌套状态机识别块边界：遇 `depth <= 0`（`CLOSE_INCLUDE`）或空行（`CLOSE_EXCLUDE`）立即结束；
//! 2. 相邻且无空行分隔（`tail == 0`）、同容器前缀的 HTML/SVG 块合并为单一 `HtmlBlock`；
//! 3. 保留完整配对且 `</summary>` 后紧跟空行的顶层 Markdown `<details>` 折叠容器，异常/未配对 `<details>` 与 `</details>` 回退为普通 `HtmlBlock`；
//! 4. 将命中的原始区间在临时副本中掩码为 CommonMark §4.6 Type 2 注释块 `<!-- ... -->`，借其「可打断段落、闭合行即刻结束、内部语法完全隔离」性质消除吞并下文与解析串扰。

use std::{borrow::Cow, collections::HashSet};

use super::model::Span;

/// 在掩码副本中插入补齐字节（用于单行/首末行短于 Type 2 注释定界符的情况）的记录。
struct PadEntry {
    /// 补齐段在掩码副本中的起始偏移。
    aug_start: usize,
    /// 补齐段在原始输入中的锚点偏移。
    orig_pos: usize,
    /// 插入的补齐字节数。
    pad_len: usize,
    /// 截至当前条目（含）的累计补齐字节数。
    cum_pad: usize,
}

/// 掩码副本偏移 ↔ 原始 `guarded.masked` 偏移的 `O(log K)` 回映表。
pub(super) struct HtmlMaskMap {
    patches: Vec<PadEntry>,
}

impl HtmlMaskMap {
    pub(super) fn identity() -> Self {
        Self {
            patches: Vec::new(),
        }
    }

    #[inline]
    pub(super) fn map_offset(&self, aug_off: usize) -> usize {
        if self.patches.is_empty() {
            return aug_off;
        }
        let idx = self
            .patches
            .partition_point(|e| e.aug_start + e.pad_len <= aug_off);
        let prev_cum = idx.checked_sub(1).map_or(0, |i| self.patches[i].cum_pad);
        if let Some(entry) = self.patches.get(idx)
            && aug_off > entry.aug_start
        {
            return entry.orig_pos;
        }
        aug_off.saturating_sub(prev_cum)
    }

    #[inline]
    pub(super) fn map_span(&self, aug_range: Span) -> Span {
        self.map_offset(aug_range.start)..self.map_offset(aug_range.end)
    }
}

pub(super) struct HtmlBlockPrep<'a> {
    pub masked: Cow<'a, str>,
    pub map: HtmlMaskMap,
    /// 已按 `offset` 平移且按起点升序排列的预扫描 `HtmlBlock` 原始字节区间（去尾换行）。
    pub blocks: Vec<Span>,
    /// 完整配对且允许折叠为 `TopBlockKind::Details` 的开/闭标签行起点（已按 `offset` 平移）。
    pub paired_details_starts: HashSet<usize>,
}

#[derive(Clone, Copy)]
struct LinePrefix {
    /// 引用前缀（仅含 `>` 层）的字节长度，供祖先列表校验使用。
    quote_len: usize,
    /// 引用嵌套层数。
    quote_depth: usize,
    /// 正文（首个非空白字节）相对行首的偏移（掩码时原样保留）。
    content_start: usize,
    /// 紧跟引用前缀后的空白列数（CommonMark Tab 按 4 列对齐）。
    indent_cols: usize,
    /// 当前列表项的起始行及正文缩进列。
    list_item: Option<(usize, usize)>,
    /// 列表标记后的正文起点，用于保护与标记同行的注释。
    item_content_start: Option<usize>,
}

fn inspect_line_prefix(body: &str) -> LinePrefix {
    let bytes = body.as_bytes();
    let mut quote_len = 0usize;
    let mut quote_depth = 0usize;
    while quote_len < bytes.len() {
        let ws = bytes[quote_len..]
            .iter()
            .take_while(|&&b| b == b' ')
            .count();
        if ws <= 3 && bytes.get(quote_len + ws) == Some(&b'>') {
            quote_depth += 1;
            quote_len += ws + 1;
            if matches!(bytes.get(quote_len), Some(b' ' | b'\t')) {
                quote_len += 1;
            }
            continue;
        }
        break;
    }

    let after_quote = &body[quote_len..];
    let ws_len = after_quote
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let indent_cols = crate::list::indent_columns_cm(&after_quote[..ws_len]);
    LinePrefix {
        quote_len,
        quote_depth,
        content_start: quote_len + ws_len,
        indent_cols,
        list_item: None,
        item_content_start: None,
    }
}

fn indent_at_quote_depth(body: &str, line: LinePrefix, depth: usize) -> usize {
    if depth == line.quote_depth {
        return line.indent_cols;
    }
    // 内层引用的第一个 `>` 也必须缩进到外层列表项正文中。
    let indent = body[..line.quote_len].split('>').nth(depth).unwrap_or("");
    if depth > 0 {
        indent.strip_prefix([' ', '\t']).unwrap_or(indent).len()
    } else {
        indent.len()
    }
}

fn belongs_to_html_container(body: &str, line: LinePrefix, open: LinePrefix) -> bool {
    line.quote_depth >= open.quote_depth
        && open.list_item.is_none_or(|(_, content_col)| {
            indent_at_quote_depth(body, line, open.quote_depth) >= content_col
        })
}

/// 以列表项正文缩进为边界，区分同一项中的相邻 HTML 和退回外层的 HTML。
fn track_list_items(
    lines: &[(usize, &str)],
    prefixes: &mut [LinePrefix],
    closed_code_ranges: &[(usize, usize)],
    comments: &[bool],
) {
    let mut items: Vec<(usize, usize, usize)> = Vec::new();
    for (idx, (&(_, body), pre)) in lines.iter().zip(prefixes).enumerate() {
        let content = &body[pre.content_start..];
        // 空行可保留松散列表的父项，围栏和注释的正文不改变容器归属。
        let fence = closed_code_ranges.partition_point(|&(_, close)| close < idx);
        if content.is_empty()
            || (idx > 0 && comments[idx - 1] && comments[idx])
            || closed_code_ranges
                .get(fence)
                .is_some_and(|&(open, _)| open < idx)
        {
            continue;
        }
        while items.last().is_some_and(|&(depth, _, col)| {
            depth > pre.quote_depth || col > indent_at_quote_depth(body, *pre, depth)
        }) {
            items.pop();
        }
        pre.list_item = items
            .last()
            .filter(|&&(depth, _, _)| depth == pre.quote_depth)
            .map(|&(_, line, col)| (line, col));
        let indent = pre.indent_cols - pre.list_item.map_or(0, |(_, col)| col);
        if indent > 3 {
            continue;
        }

        if (content.starts_with(['-', '+', '*']) || content.as_bytes()[0].is_ascii_digit())
            && let Some(marker) = crate::list::parse_prefix(&body[pre.quote_len..])
            && !marker.marker.is_empty()
            && marker.quote.is_empty()
            && (!marker.ordered || marker.marker.trim_end().len() <= 10)
            && !super::guard::is_ascii_thematic_break(content)
        {
            // 超过四个空格的标记后只消费一个空格，其余缩进属于正文。
            let marker_end = pre.content_start + marker.marker.trim_end().len();
            let mut start = pre.quote_len + marker.content;
            if body[start..].starts_with(' ') {
                start = marker_end + 1;
            }
            let col = crate::list::indent_columns_cm(&body[pre.quote_len..start]);
            items.push((pre.quote_depth, idx, col));
            pre.list_item = Some((idx, col));
            pre.item_content_start = Some(start);
        }
    }
}

fn standalone_comment_end(
    lines: &[(usize, &str)],
    prefixes: &[LinePrefix],
    idx: usize,
) -> Option<usize> {
    let open = prefixes[idx];
    let start = open.item_content_start.unwrap_or(open.content_start);
    let rest = lines[idx].1[start..].strip_prefix("<!--")?;
    let max_indent = open.list_item.map_or(3, |(_, col)| col + 3);
    if open.indent_cols > max_indent {
        return None;
    }
    if rest.contains("-->") {
        return Some(idx);
    }
    for end in idx + 1..lines.len() {
        let line = prefixes[end];
        let body = lines[end].1;
        let content = &body[line.content_start..];
        if !belongs_to_html_container(body, line, open)
            && !(content.is_empty() && line.quote_depth == open.quote_depth)
        {
            return Some(end - 1);
        }
        if content.contains("-->") {
            return Some(end);
        }
    }
    Some(lines.len() - 1)
}

/// CommonMark 事件额外保护跨行内联注释，并为折叠容器预扫描排除注释中的标签。
fn comment_lines(source: &str, lines: &[(usize, &str)]) -> Vec<bool> {
    use pulldown_cmark::{Event, Parser, Tag};

    let mut comments = vec![false; lines.len()];
    if source.contains("<!--") {
        for (event, range) in Parser::new(source).into_offset_iter() {
            if matches!(event, Event::Start(Tag::HtmlBlock) | Event::InlineHtml(_))
                && source[range.clone()].starts_with("<!--")
            {
                let start = lines.partition_point(|&(pos, _)| pos <= range.start) - 1;
                let end = lines.partition_point(|&(pos, _)| pos < range.end);
                comments[start..end].fill(true);
            }
        }
    }
    comments
}

/// Typora 1.14.9 `BLOCK_OPEN_REG` 标签集合（大小写不敏感）。
fn is_typora_block_tag(tag_lower: &str) -> bool {
    matches!(
        tag_lower,
        "!doctype"
            | "div"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "table"
            | "figure"
            | "details"
            | "left"
            | "right"
            | "center"
            | "footer"
            | "header"
            | "nav"
            | "ol"
            | "ul"
            | "article"
            | "address"
            | "dl"
            | "applet"
            | "map"
            | "aside"
            | "audio"
            | "bdo"
            | "blockquote"
            | "form"
            | "select"
            | "dialog"
            | "picture"
            | "embed"
            | "object"
            | "iframe"
            | "main"
            | "pre"
            | "section"
            | "svg"
            | "textarea"
            | "video"
            | "template"
            | "head"
            | "canvas"
            | "base"
            | "datalist"
            | "meta"
            | "script"
            | "style"
            | "noscript"
            | "title"
            | "menu"
            | "hr"
    )
}

fn is_void_tag(tag_lower: &str) -> bool {
    matches!(
        tag_lower,
        "!doctype"
            | "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn is_raw_text_tag(tag_lower: &str) -> bool {
    matches!(tag_lower, "script" | "style")
}

/// 这些元素自身可以呈现内容，即使没有子节点也不视为空标签。
pub fn html_tag_has_own_content(tag: &str) -> bool {
    ["img", "svg", "hr", "video", "audio", "iframe", "embed", "object", "input"]
        .iter()
        .any(|name| name.eq_ignore_ascii_case(tag))
}

/// 匹配行首（剥离容器前缀与可选缩进后）是否满足 Typora `BLOCK_OPEN_REG`。
fn match_block_open_tag(content: &str) -> Option<String> {
    let bytes = content.as_bytes();
    if bytes.first() != Some(&b'<') {
        return None;
    }
    let after_lt = &content[1..];
    if after_lt.starts_with("!--") || after_lt.starts_with('/') {
        return None;
    }
    let name_len = if after_lt.len() >= 8 && after_lt.as_bytes()[..8].eq_ignore_ascii_case(b"!doctype")
    {
        8
    } else {
        after_lt
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric())
            .count()
    };
    if name_len == 0 {
        return None;
    }
    if let Some(&next) = after_lt.as_bytes().get(name_len)
        && !matches!(next, b'/' | b'>')
        && !next.is_ascii_whitespace()
    {
        return None;
    }
    let tag_lower = after_lt[..name_len].to_ascii_lowercase();
    is_typora_block_tag(&tag_lower).then_some(tag_lower)
}

fn is_details_open_line(content: &str) -> bool {
    let trimmed = content.trim();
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

fn is_summary_line(content: &str) -> bool {
    let lower = content.trim().to_ascii_lowercase();
    lower.starts_with("<summary") && lower.ends_with("</summary>")
}

fn is_details_close_line(content: &str) -> bool {
    content.trim().eq_ignore_ascii_case("</details>")
}

fn is_in_closed_code(closed_code_ranges: &[(usize, usize)], rel_line: usize) -> bool {
    let i = closed_code_ranges.partition_point(|&(_, close)| close < rel_line);
    closed_code_ranges
        .get(i)
        .is_some_and(|&(open, _)| open <= rel_line)
}

/// 预扫描顶层完整配对且 `</summary>` 后紧跟空行的 Markdown `<details>` 折叠容器。
///
/// 返回 `(exempt_lines, paired_details_starts)`：
/// - `exempt_lines` 标记 `<details>`、`<summary>` 与配对 `</details>` 行（不纳入 `HtmlBlock` 掩码）；
/// - `paired_details_starts` 存储开/闭外框行的 `offset` 绝对起点，供 `parse.rs` 精准豁免。
fn collect_paired_details_wrappers(
    lines: &[(usize, &str)],
    prefixes: &[LinePrefix],
    closed_code_ranges: &[(usize, usize)],
    comments: &[bool],
    offset: usize,
) -> (Vec<bool>, HashSet<usize>) {
    let mut exempt = vec![false; lines.len()];
    let mut paired_starts = HashSet::new();
    // `Some(...)` 表示可豁免为 Markdown 折叠容器的 `<details>`，`None` 表示普通 HTML `<details>`，防止内层 `</details>` 错配外层。
    let mut open_stack: Vec<Option<(usize, usize)>> = Vec::new();

    for (idx, &(rel_start, body)) in lines.iter().enumerate() {
        if comments[idx] || is_in_closed_code(closed_code_ranges, idx) {
            continue;
        }
        let pre = prefixes[idx];
        if pre.quote_depth != 0 || pre.indent_cols > 3 {
            continue;
        }
        let content = &body[pre.content_start..];
        if is_details_open_line(content) {
            let is_md_wrapper = idx + 2 < lines.len()
                && !is_in_closed_code(closed_code_ranges, idx + 1)
                && prefixes[idx + 1].quote_depth == 0
                && prefixes[idx + 1].indent_cols <= 3
                && is_summary_line(&lines[idx + 1].1[prefixes[idx + 1].content_start..])
                && lines[idx + 2].1.trim().is_empty();
            if is_md_wrapper {
                open_stack.push(Some((idx, rel_start)));
            } else {
                open_stack.push(None);
            }
        } else if is_details_close_line(content)
            && let Some(Some((open_idx, open_start))) = open_stack.pop()
        {
            exempt[open_idx] = true;
            exempt[open_idx + 1] = true;
            exempt[idx] = true;
            paired_starts.insert(offset + open_start);
            paired_starts.insert(offset + rel_start);
        }
    }
    (exempt, paired_starts)
}

/// 跨行跟踪开闭标签嵌套深度、注释、引号属性与 `<script>`/`<style>` 原文模式。
#[derive(Clone)]
struct TagScanner<'a> {
    target: &'a str,
    depth: isize,
    in_comment: bool,
    in_tag: bool,
    in_tag_is_open_target: bool,
    in_tag_is_raw_open: Option<&'static str>,
    quote: Option<u8>,
    last_non_ws: u8,
    raw_tag: Option<&'static str>,
    stop_at_root_end: bool,
    root_end: Option<usize>,
}

impl<'a> TagScanner<'a> {
    fn new(target: &'a str) -> Self {
        Self {
            target,
            depth: 0,
            in_comment: false,
            in_tag: false,
            in_tag_is_open_target: false,
            in_tag_is_raw_open: None,
            quote: None,
            last_non_ws: 0,
            raw_tag: None,
            stop_at_root_end: false,
            root_end: None,
        }
    }

    fn scan_line(&mut self, content: &str) {
        let bytes = content.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if self.in_comment {
                if let Some(rel) = content[i..].find("-->") {
                    i += rel + 3;
                    self.in_comment = false;
                } else {
                    return;
                }
                continue;
            }
            if let Some(raw_name) = self.raw_tag {
                let needle_len = 2 + raw_name.len();
                let mut found = None;
                let mut scan = i;
                while let Some(rel) = content[scan..].find("</") {
                    let pos = scan + rel;
                    let after = &content[pos + 2..];
                    if after.len() >= raw_name.len()
                        && after.as_bytes()[..raw_name.len()].eq_ignore_ascii_case(raw_name.as_bytes())
                        && after.as_bytes().get(raw_name.len()).is_some_and(|&b| {
                            b == b'>' || b.is_ascii_whitespace() || b == b'/'
                        })
                    {
                        found = Some(pos);
                        break;
                    }
                    scan = pos + 2;
                }
                let Some(close_pos) = found else {
                    return;
                };
                if raw_name == self.target {
                    self.depth -= 1;
                }
                self.raw_tag = None;
                let gt_rel = content[close_pos + needle_len..].find('>');
                if let Some(gt) = gt_rel {
                    i = close_pos + needle_len + gt + 1;
                    if self.stop_at_root_end && self.depth == 0 {
                        self.root_end = Some(i);
                        return;
                    }
                } else {
                    return;
                }
                continue;
            }
            if self.in_tag {
                let b = bytes[i];
                if let Some(q) = self.quote {
                    if b == q {
                        self.quote = None;
                        self.last_non_ws = b;
                    }
                    i += 1;
                    continue;
                }
                if b == b'"' || b == b'\'' {
                    self.quote = Some(b);
                    self.last_non_ws = b;
                    i += 1;
                    continue;
                }
                if b == b'>' {
                    let self_closing = self.last_non_ws == b'/';
                    if self.in_tag_is_open_target && self_closing {
                        self.depth -= 1;
                    }
                    if let Some(raw_name) = self.in_tag_is_raw_open.take()
                        && !self_closing
                    {
                        self.raw_tag = Some(raw_name);
                    }
                    self.in_tag = false;
                    self.in_tag_is_open_target = false;
                    self.last_non_ws = 0;
                    i += 1;
                    if self.stop_at_root_end && self.depth == 0 && self.raw_tag.is_none() {
                        self.root_end = Some(i);
                        return;
                    }
                    continue;
                }
                if !b.is_ascii_whitespace() {
                    self.last_non_ws = b;
                }
                i += 1;
                continue;
            }

            let Some(rel) = content[i..].find('<') else {
                return;
            };
            let pos = i + rel;
            let tail = &content[pos..];
            if tail.starts_with("<!--") {
                if let Some(end_rel) = tail[4..].find("-->") {
                    i = pos + 4 + end_rel + 3;
                } else {
                    self.in_comment = true;
                    return;
                }
                continue;
            }
            let Some(&next) = tail.as_bytes().get(1) else {
                return;
            };
            if next == b'/' {
                let after = &tail[2..];
                let name_len = after
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                if name_len > 0
                    && after
                        .as_bytes()
                        .get(name_len)
                        .is_none_or(|&b| b == b'>' || b.is_ascii_whitespace() || b == b'/')
                {
                    if after[..name_len].eq_ignore_ascii_case(self.target) {
                        self.depth -= 1;
                    }
                    self.in_tag = true;
                    self.in_tag_is_open_target = false;
                    self.in_tag_is_raw_open = None;
                    self.quote = None;
                    self.last_non_ws = 0;
                    i = pos + 2 + name_len;
                    continue;
                }
                i = pos + 2;
                continue;
            }
            let is_doctype = tail.len() >= 9
                && tail.as_bytes()[1..9].eq_ignore_ascii_case(b"!doctype");
            if is_doctype {
                self.in_tag = true;
                self.in_tag_is_open_target = false;
                self.in_tag_is_raw_open = None;
                self.quote = None;
                self.last_non_ws = 0;
                i = pos + 9;
                continue;
            }
            let after = &tail[1..];
            let name_len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric())
                .count();
            if name_len > 0
                && after
                    .as_bytes()
                    .get(name_len)
                    .is_none_or(|&b| b == b'>' || b.is_ascii_whitespace() || b == b'/')
            {
                let name = &after[..name_len];
                let lower = name.to_ascii_lowercase();
                let is_void = is_void_tag(&lower);
                let is_target_open = !is_void && lower == self.target;
                if is_target_open {
                    self.depth += 1;
                }
                self.in_tag = true;
                self.in_tag_is_open_target = is_target_open;
                self.in_tag_is_raw_open = if is_raw_text_tag(&lower) {
                    if lower == "script" {
                        Some("script")
                    } else {
                        Some("style")
                    }
                } else {
                    None
                };
                self.quote = None;
                self.last_non_ws = 0;
                i = pos + 1 + name_len;
                continue;
            }
            i = pos + 1;
        }
    }
}

/// 返回常见块级 HTML 元素的首个完整根节点边界，供选区在相邻根之间拆分。
pub(crate) fn first_html_root_end(source: &str) -> Option<usize> {
    let tag = match_block_open_tag(source)?;
    let mut scanner = TagScanner::new(&tag);
    scanner.stop_at_root_end = true;
    scanner.scan_line(source);
    scanner.root_end
}

struct ScannedHtmlBlock {
    start_line: usize,
    end_line: usize,
    /// 起点相对 `source`（含容器前缀之后，保持与 `pulldown-cmark` 相同语义）。
    start: usize,
    /// 终点相对 `source`（不含末行 `\r`/`\n`）。
    end: usize,
}

/// 逆序查找不在闭合围栏代码块内的最后一个 `</table` 行号（用于跨空行前瞻早退）。
fn find_last_table_close_line(
    lines: &[(usize, &str)],
    closed_code_ranges: &[(usize, usize)],
) -> Option<usize> {
    for (idx, &(_, body)) in lines.iter().enumerate().rev() {
        if is_in_closed_code(closed_code_ranges, idx) {
            continue;
        }
        let bytes = body.as_bytes();
        let mut i = 0usize;
        while i + 7 <= bytes.len() {
            if bytes[i..i + 7].eq_ignore_ascii_case(b"</table")
                && bytes
                    .get(i + 7)
                    .is_none_or(|&b| b == b'>' || b == b'/' || b.is_ascii_whitespace())
            {
                return Some(idx);
            }
            i += 1;
        }
    }
    None
}

/// 当未闭合 `<table>` 遇空行时，在同容器内前瞻寻找配对闭合的 `</table>` 行号。
///
/// 返回 `Ok(close_line)` 表示找到配对闭合；返回 `Err((stop_line, saw_close))` 表示至容器退出或 EOF 仍未闭合。
fn find_table_close_across_blanks(
    lines: &[(usize, &str)],
    prefixes: &[LinePrefix],
    from: usize,
    open: LinePrefix,
    scanner_state: &TagScanner<'_>,
) -> Result<usize, (usize, bool)> {
    let mut scanner = scanner_state.clone();
    let mut saw_close = false;
    let mut last_checked = from.saturating_sub(1);
    for cur in from..lines.len() {
        last_checked = cur;
        let body = lines[cur].1;
        let pre = prefixes[cur];
        let content = &body[pre.content_start..];
        let is_same_container_blank = content.is_empty() && pre.quote_depth == open.quote_depth;
        if !belongs_to_html_container(body, pre, open) && !is_same_container_blank {
            return Err((cur, saw_close));
        }
        if content.is_empty() {
            continue;
        }
        let prev_depth = scanner.depth;
        scanner.scan_line(content);
        if scanner.depth < prev_depth {
            saw_close = true;
        }
        if scanner.depth <= 0
            && !scanner.in_comment
            && !scanner.in_tag
            && scanner.raw_tag.is_none()
        {
            return Ok(cur);
        }
    }
    Err((last_checked + 1, saw_close))
}

fn scan_html_block_end(
    lines: &[(usize, &str)],
    prefixes: &[LinePrefix],
    start: usize,
    tag: &str,
    last_table_close_line: Option<usize>,
    no_root_table_close_until: &mut usize,
) -> usize {
    let open = prefixes[start];
    let mut scanner = TagScanner::new(tag);
    for cur in start..lines.len() {
        let body = lines[cur].1;
        let pre = prefixes[cur];
        let content = &body[if cur == start {
            pre.item_content_start.unwrap_or(pre.content_start)
        } else {
            pre.content_start
        }..];
        // 退出引用、列表容器或遇空行时，当前行留给后面的 Markdown；
        // 编辑器保留空白正文，并继续支持配对表格内部的空行。
        if cur > start {
            let is_same_container_blank =
                content.is_empty() && pre.quote_depth == open.quote_depth;
            if !belongs_to_html_container(body, pre, open) && !is_same_container_blank {
                return cur - 1;
            }
            if content.is_empty() {
                // 编辑器清空正文后，保留只含开闭标签及空正文行的合法 HTML 块。
                if cur == start + 1
                    && scanner.depth == 1
                    && !scanner.in_tag
                    && !scanner.in_comment
                    && lines[start].1[open.item_content_start.unwrap_or(open.content_start)..]
                        .trim_end()
                        .ends_with('>')
                    && let Some(close) = (cur + 1..lines.len()).find(|&idx| {
                        !lines[idx].1[prefixes[idx].content_start..].is_empty()
                            || prefixes[idx].quote_depth != open.quote_depth
                    })
                    && belongs_to_html_container(lines[close].1, prefixes[close], open)
                    && lines[close].1[prefixes[close].content_start..]
                        .trim_end()
                        .strip_prefix("</")
                        .and_then(|close| close.strip_suffix('>'))
                        .is_some_and(|name| name.trim_end().eq_ignore_ascii_case(tag))
                {
                    return close;
                }
                if tag == "table"
                    && scanner.depth > 0
                    && last_table_close_line.is_some_and(|last| last > cur)
                    && !(open.quote_depth == 0
                        && open.list_item.is_none()
                        && cur < *no_root_table_close_until)
                {
                    match find_table_close_across_blanks(lines, prefixes, cur + 1, open, &scanner) {
                        Ok(closed_line) => return closed_line,
                        Err((stop_line, saw_close)) => {
                            if !saw_close && open.quote_depth == 0 && open.list_item.is_none() {
                                *no_root_table_close_until =
                                    (*no_root_table_close_until).max(stop_line);
                            }
                        }
                    }
                }
                return cur - 1;
            }
        }
        scanner.scan_line(content);
        if scanner.depth <= 0
            && !scanner.in_comment
            && !scanner.in_tag
            && scanner.raw_tag.is_none()
        {
            return cur;
        }
    }
    lines.len() - 1
}

/// 对 `guarded.masked` 执行 Typora 1.14.9 语义的 HTML/SVG 块预扫描并构造 Type 2 注释掩码。
pub(super) fn prepare_html_blocks<'a>(
    source: &'a str,
    offset: usize,
    closed_code_ranges: &[(usize, usize)],
) -> HtmlBlockPrep<'a> {
    if !source.contains('<') {
        return HtmlBlockPrep {
            masked: Cow::Borrowed(source),
            map: HtmlMaskMap::identity(),
            blocks: Vec::new(),
            paired_details_starts: HashSet::new(),
        };
    }

    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut raw_lens: Vec<usize> = Vec::new();
    let mut pos = 0usize;
    for raw in source.split_inclusive('\n') {
        let body = raw.trim_end_matches(['\r', '\n']);
        lines.push((pos, body));
        raw_lens.push(raw.len());
        pos += raw.len();
    }
    let mut prefixes: Vec<LinePrefix> = lines.iter().map(|&(_, b)| inspect_line_prefix(b)).collect();
    let comments = comment_lines(source, &lines);
    track_list_items(&lines, &mut prefixes, closed_code_ranges, &comments);
    let (exempt_details, paired_details_starts) =
        collect_paired_details_wrappers(&lines, &prefixes, closed_code_ranges, &comments, offset);
    let open_at = |idx: usize| {
        let pre = prefixes[idx];
        let content_col = pre.list_item.map_or(0, |(_, col)| col);
        if comments[idx]
            || exempt_details[idx]
            || is_in_closed_code(closed_code_ranges, idx)
            || pre.indent_cols.saturating_sub(content_col) > 3
        {
            return None;
        }
        match_block_open_tag(&lines[idx].1[pre.item_content_start.unwrap_or(pre.content_start)..])
    };

    let last_table_close_line = source
        .as_bytes()
        .windows(6)
        .any(|w| w.eq_ignore_ascii_case(b"<table"))
        .then(|| find_last_table_close_line(&lines, closed_code_ranges))
        .flatten();
    let mut no_root_table_close_until = 0usize;

    let mut scanned: Vec<ScannedHtmlBlock> = Vec::new();
    let mut line_idx = 0usize;
    while line_idx < lines.len() {
        // 前一块 HTML 按 Typora 提前结束时，CommonMark 可能未单独报告紧随其后的注释。
        if !is_in_closed_code(closed_code_ranges, line_idx)
            && let Some(end) = standalone_comment_end(&lines, &prefixes, line_idx)
        {
            line_idx = end + 1;
            continue;
        }
        let Some(open_tag) = open_at(line_idx) else {
            line_idx += 1;
            continue;
        };

        let start_line = line_idx;
        let open_pre = prefixes[start_line];
        let start = lines[start_line].0 + open_pre.item_content_start.unwrap_or(open_pre.content_start);
        let mut end_line = scan_html_block_end(
            &lines,
            &prefixes,
            start_line,
            &open_tag,
            last_table_close_line,
            &mut no_root_table_close_until,
        );
        // 相邻块只有同属一个引用层和列表项时才合并。
        while end_line + 1 < lines.len() {
            let next_idx = end_line + 1;
            let Some(next_tag) = open_at(next_idx) else {
                break;
            };
            let next_pre = prefixes[next_idx];
            if next_pre.quote_depth != open_pre.quote_depth
                || next_pre.list_item != open_pre.list_item
            {
                break;
            }
            end_line = scan_html_block_end(
                &lines,
                &prefixes,
                next_idx,
                &next_tag,
                last_table_close_line,
                &mut no_root_table_close_until,
            );
        }

        let end = lines[end_line].0 + lines[end_line].1.len();
        scanned.push(ScannedHtmlBlock {
            start_line,
            end_line,
            start,
            end,
        });
        line_idx = end_line + 1;
    }

    if scanned.is_empty() {
        return HtmlBlockPrep {
            masked: Cow::Borrowed(source),
            map: HtmlMaskMap::identity(),
            blocks: Vec::new(),
            paired_details_starts,
        };
    }

    // 构造保留容器前缀与行结构（换行符完全不动）的 CommonMark Type 2 `<!-- ... -->` 掩码副本。
    let mut out = String::with_capacity(source.len() + scanned.len() * 8);
    let mut patches: Vec<PadEntry> = Vec::new();
    let mut cum_pad = 0usize;
    let mut cursor = 0usize;
    let mut blocks = Vec::with_capacity(scanned.len());

    for blk in &scanned {
        let block_byte_start = lines[blk.start_line].0;
        if cursor < block_byte_start {
            out.push_str(&source[cursor..block_byte_start]);
            cursor = block_byte_start;
        }

        if blk.start_line == blk.end_line {
            let l = blk.start_line;
            let (l_start, body) = lines[l];
            // 掩码时保留引用与全部前导缩进，保证列表项/引用内的 HTML 块不被提前拉回顶层。
            let pre = prefixes[l];
            let p_len = pre.item_content_start.unwrap_or(pre.content_start).min(body.len());
            out.push_str(&body[..p_len]);
            let inner_len = body.len() - p_len;
            if inner_len >= 7 {
                out.push_str("<!--");
                for _ in 0..(inner_len - 7) {
                    out.push(' ');
                }
                out.push_str("-->");
            } else {
                let pad_len = 7 - inner_len;
                let orig_pos = l_start + body.len();
                let aug_start = orig_pos + cum_pad;
                cum_pad += pad_len;
                patches.push(PadEntry {
                    aug_start,
                    orig_pos,
                    pad_len,
                    cum_pad,
                });
                out.push_str("<!---->");
            }
            let raw_end = l_start + raw_lens[l];
            out.push_str(&source[l_start + body.len()..raw_end]);
            cursor = raw_end;
        } else {
            for l in blk.start_line..=blk.end_line {
                let (l_start, body) = lines[l];
                let pre = prefixes[l];
                let p_len = if l == blk.start_line {
                    pre.item_content_start.unwrap_or(pre.content_start)
                } else {
                    pre.content_start
                }.min(body.len());
                out.push_str(&body[..p_len]);
                let inner_len = body.len() - p_len;
                if l == blk.start_line {
                    if inner_len >= 4 {
                        out.push_str("<!--");
                        for _ in 0..(inner_len - 4) {
                            out.push(' ');
                        }
                    } else {
                        let pad_len = 4 - inner_len;
                        let orig_pos = l_start + body.len();
                        let aug_start = orig_pos + cum_pad;
                        cum_pad += pad_len;
                        patches.push(PadEntry {
                            aug_start,
                            orig_pos,
                            pad_len,
                            cum_pad,
                        });
                        out.push_str("<!--");
                    }
                } else if l == blk.end_line {
                    if inner_len >= 3 {
                        for _ in 0..(inner_len - 3) {
                            out.push(' ');
                        }
                        out.push_str("-->");
                    } else {
                        let pad_len = 3 - inner_len;
                        let orig_pos = l_start + body.len();
                        let aug_start = orig_pos + cum_pad;
                        cum_pad += pad_len;
                        patches.push(PadEntry {
                            aug_start,
                            orig_pos,
                            pad_len,
                            cum_pad,
                        });
                        out.push_str("-->");
                    }
                } else {
                    for _ in 0..inner_len {
                        out.push(' ');
                    }
                }
                let raw_end = l_start + raw_lens[l];
                out.push_str(&source[l_start + body.len()..raw_end]);
                cursor = raw_end;
            }
        }
        blocks.push(offset + blk.start..offset + blk.end);
    }

    if cursor < source.len() {
        out.push_str(&source[cursor..]);
    }

    HtmlBlockPrep {
        masked: Cow::Owned(out),
        map: HtmlMaskMap { patches },
        blocks,
        paired_details_starts,
    }
}

#[cfg(test)]
mod tests {
    use crate::{BlockTree, Markdown, Style, TopBlockKind};

    #[test]
    fn html_examples_inside_multiline_comments_do_not_interrupt_the_comment() {
        for (src, visible_blocks) in [
            ("<!--\n<div></div>\n# hidden\n-->\n# shown\n", 0),
            (
                "<div>visible</div>\n<!--\n<div></div>\n# hidden\n-->\n# shown\n",
                1,
            ),
            ("- <!--\n  <div></div>\n  # hidden\n  -->\n# shown\n", 0),
            ("> <!--\n> <div></div>\n> # hidden\n> -->\n# shown\n", 0),
        ] {
            // 注释中的标签和标题都不能出现在块模型里。
            let md = Markdown::parse(src);
            assert_eq!(md.html_blocks.len(), visible_blocks, "{src}");
            assert_eq!(
                md.headings
                    .iter()
                    .map(|h| h.title.as_str())
                    .collect::<Vec<_>>(),
                ["shown"],
                "{src}"
            );
        }
    }

    #[test]
    fn list_dedent_ends_html_scanning_and_prevents_cross_container_merges() {
        for src in [
            "- item\n  <div>inside\n# outside\n",
            "12. item\n    <div>inside\n# outside\n",
            "- item\n  <div>inside\n> # outside\n",
            "> - item\n>   <div>inside\n>> # outside\n",
        ] {
            let md = Markdown::parse(src);
            assert_eq!(md.headings[0].title, "outside");
            assert_eq!(&src[md.html_blocks[0].range.clone()], "<div>inside");
        }

        let src = "- item\n  <div>a</div>\n  <div>b</div>\n<div>outside</div>\n";
        let md = Markdown::parse(src);
        let blocks = md
            .html_blocks
            .iter()
            .map(|b| &src[b.range.clone()])
            .collect::<Vec<_>>();
        // 同一项中的相邻 HTML 仍应合并，外层 HTML 则单独渲染。
        assert_eq!(
            blocks,
            ["<div>a</div>\n  <div>b</div>", "<div>outside</div>"]
        );
    }

    #[test]
    fn closing_tag_stops_html_and_svg_blocks_without_swallowing_following_markdown() {
        let div_doc = "前文 **粗体**\n<div class=\"box\">\n  内容\n</div>\n后文 *斜体*\n";
        let md = Markdown::parse(div_doc);
        assert_eq!(md.html_blocks.len(), 1);
        assert_eq!(&div_doc[md.html_blocks[0].range.clone()], "<div class=\"box\">\n  内容\n</div>");
        assert!(md.styles.iter().any(|s| s.style == Style::Strong && &div_doc[s.range.clone()] == "**粗体**"));
        assert!(md.styles.iter().any(|s| s.style == Style::Emphasis && &div_doc[s.range.clone()] == "*斜体*"));

        let svg_doc = "前文\n<svg width=\"40\" height=\"40\">\n  <rect width=\"40\" height=\"40\"/>\n</svg>\n后文 *斜体*\n";
        let md_svg = Markdown::parse(svg_doc);
        assert_eq!(md_svg.html_blocks.len(), 1);
        assert!(svg_doc[md_svg.html_blocks[0].range.clone()].starts_with("<svg"));
        assert!(svg_doc[md_svg.html_blocks[0].range.clone()].ends_with("</svg>"));
        assert!(md_svg.styles.iter().any(|s| s.style == Style::Emphasis && &svg_doc[s.range.clone()] == "*斜体*"));

        // 列表项内 `<svg>` 闭合后不吞并后续续行（紧凑列表项内 `*after*` 仍按 Markdown 解析）。
        let list_svg = "- item\n  <svg width=\"16\" height=\"16\">\n  <rect width=\"16\" height=\"16\"/>\n  </svg>\n  *after*\n";
        let md_list = Markdown::parse(list_svg);
        assert_eq!(md_list.html_blocks.len(), 1);
        assert!(list_svg[md_list.html_blocks[0].range.clone()].ends_with("</svg>"));
        assert!(!list_svg[md_list.html_blocks[0].range.clone()].contains("after"));
        assert!(md_list.styles.iter().any(|s| s.style == Style::Emphasis && &list_svg[s.range.clone()] == "*after*"));
    }

    #[test]
    fn blank_line_above_below_and_inside_html_svg_and_media_blocks() {
        // 单行 `<video>` 紧贴正文、注释紧贴 `<svg>` 均能正确成块。
        let single_video = "前文\n<video src=\"a.mp4\" controls></video>\n后文 *x*\n";
        let md_v = Markdown::parse(single_video);
        assert_eq!(md_v.html_blocks.len(), 1);
        assert_eq!(&single_video[md_v.html_blocks[0].range.clone()], "<video src=\"a.mp4\" controls></video>");
        assert!(md_v.styles.iter().any(|s| s.style == Style::Emphasis));

        let comment_svg = "<!-- 单行注释 -->\n<svg width=\"20\" height=\"20\">\n<circle cx=\"10\" cy=\"10\" r=\"8\"/>\n</svg>\n";
        let md_cs = Markdown::parse(comment_svg);
        assert_eq!(md_cs.html_blocks.len(), 1);
        assert!(comment_svg[md_cs.html_blocks[0].range.clone()].starts_with("<svg"));

        // 块内空行按 CLOSE_EXCLUDE 结束当前块，后文按普通 Markdown 解析；孤立 `</div>` 回退为独立 HtmlBlock 不消失。
        let inner_blank = "<div>\n第一行\n\n后文 **粗体**\n</div>\n";
        let md_ib = Markdown::parse(inner_blank);
        assert_eq!(md_ib.html_blocks.len(), 2);
        assert_eq!(&inner_blank[md_ib.html_blocks[0].range.clone()], "<div>\n第一行");
        assert_eq!(&inner_blank[md_ib.html_blocks[1].range.clone()], "</div>");
        assert!(md_ib.styles.iter().any(|s| s.style == Style::Strong));
    }

    #[test]
    fn adjacent_html_blocks_merge_without_blank_line_and_split_with_blank_line() {
        let merged = "<script>\nconst a = 1;\n</script>\n<style>\n.x { color: red; }\n</style>\n";
        let md_m = Markdown::parse(merged);
        assert_eq!(md_m.html_blocks.len(), 1);
        assert!(merged[md_m.html_blocks[0].range.clone()].starts_with("<script>"));
        assert!(merged[md_m.html_blocks[0].range.clone()].ends_with("</style>"));

        let split = "<script>\nconst a = 1;\n</script>\n\n<style>\n.x { color: red; }\n</style>\n";
        let md_s = Markdown::parse(split);
        assert_eq!(md_s.html_blocks.len(), 2);

        let adj_divs = "<div>一</div>\n<div>二</div>\n";
        let md_d = Markdown::parse(adj_divs);
        assert_eq!(md_d.html_blocks.len(), 1);

        let split_divs = "<div>一</div>\n\n<div>二</div>\n";
        let md_sd = Markdown::parse(split_divs);
        assert_eq!(md_sd.html_blocks.len(), 2);
    }

    #[test]
    fn nesting_quoted_close_tags_short_tags_and_code_fences() {
        let nested = "<div title=\"</div>\">\n  <div>内层</div>\n</div>\n后文 *ok*\n";
        let md = Markdown::parse(nested);
        assert_eq!(md.html_blocks.len(), 1);
        assert!(nested[md.html_blocks[0].range.clone()].ends_with("</div>"));
        assert!(md.styles.iter().any(|s| s.style == Style::Emphasis && &nested[s.range.clone()] == "*ok*"));

        // 短标签（< 7 字节）补齐掩码后仍精确回映后方公式与正文偏移。
        let short_and_math = "<p>\n正文\n</p>\n\n$a+b$\n";
        let md_sm = Markdown::parse_with(short_and_math, crate::MarkdownOptions::all());
        assert_eq!(md_sm.html_blocks.len(), 1);
        assert_eq!(&short_and_math[md_sm.html_blocks[0].range.clone()], "<p>\n正文\n</p>");
        assert_eq!(md_sm.math.len(), 1);
        assert_eq!(&short_and_math[md_sm.math[0].range.clone()], "$a+b$");

        // 围栏代码块内的 HTML/SVG 不被误识别为 HtmlBlock。
        let fenced = "```html\n<div>\n  <svg></svg>\n</div>\n```\n";
        let md_f = Markdown::parse(fenced);
        assert!(md_f.html_blocks.is_empty());
        assert_eq!(md_f.code_blocks.len(), 1);
    }

    #[test]
    fn details_preserves_well_formed_wrapper_and_falls_back_when_malformed_or_unpaired() {
        let good = "<details>\n<summary>标题</summary>\n\n正文\n\n</details>\n";
        let md_g = Markdown::parse(good);
        assert!(md_g.html_blocks.is_empty());
        let tree_g = BlockTree::build(good, &md_g);
        assert_eq!(tree_g.items.len(), 1);
        assert_eq!(tree_g.items[0].kind, TopBlockKind::Details);

        // `<details>` 与 `<summary>` 之间存在空行 -> 回退普通 HtmlBlock，不消失成 Empty。
        let gap = "<details>\n\n<summary>标题</summary>\n\n正文\n\n</details>\n";
        let md_gap = Markdown::parse(gap);
        assert!(md_gap.html_blocks.iter().any(|b| gap[b.range.clone()].contains("<details>")));
        assert!(md_gap.html_blocks.iter().any(|b| gap[b.range.clone()].contains("</details>")));

        // 孤立未配对 `</details>` -> 回退普通 HtmlBlock。
        let orphan = "前文\n\n</details>\n\n后文\n";
        let md_o = Markdown::parse(orphan);
        assert_eq!(md_o.html_blocks.len(), 1);
        assert_eq!(&orphan[md_o.html_blocks[0].range.clone()], "</details>");
    }

    #[test]
    fn html_table_keeps_single_block_across_internal_blank_lines_and_containers() {
        let user_table = "<table>\n  <thead>\n    <tr>\n      <th>模块</th>\n      <th colspan=\"2\">跨列合并表头</th>\n      <th colspan=\"3\">跨列合并表头</th>\n    </tr>\n  </thead>\n\n  <tbody>\n    <tr>\n      <td rowspan=\"2\">跨行合并</td>\n      <td>单元格 A</td>\n      <td>单元格 B</td>\n    </tr>\n    <tr>\n      <td>单元格 C</td>\n      <td>单元格 D</td>\n    </tr>\n  </tbody>\n</table>\n\n后文 *ok*\n";
        let md = Markdown::parse(user_table);
        assert_eq!(md.html_blocks.len(), 1, "跨空行表格应合并为单一 HtmlBlock");
        let block = &user_table[md.html_blocks[0].range.clone()];
        assert!(block.starts_with("<table>"));
        assert!(block.ends_with("</table>"));
        assert!(md.styles.iter().any(|s| s.style == Style::Emphasis && &user_table[s.range.clone()] == "*ok*"));

        // 多空行与大写 `<TABLE>` 同样保持单块。
        let multi_blank = "<TABLE>\n  <thead><tr><th>A</th></tr></thead>\n\n\n  <tbody><tr><td>B</td></tr></tbody>\n</TABLE>\n";
        let md_mb = Markdown::parse(multi_blank);
        assert_eq!(md_mb.html_blocks.len(), 1);
        assert!(multi_blank[md_mb.html_blocks[0].range.clone()].ends_with("</TABLE>"));

        // 嵌套 `<table>` 内含空行。
        let nested = "<table>\n  <tr><td>\n    <table>\n      <thead><tr><th>内</th></tr></thead>\n\n      <tbody><tr><td>值</td></tr></tbody>\n    </table>\n  </td></tr>\n\n  <tr><td>外</td></tr>\n</table>\n";
        let md_n = Markdown::parse(nested);
        assert_eq!(md_n.html_blocks.len(), 1);
        assert!(nested[md_n.html_blocks[0].range.clone()].ends_with("</table>"));

        // 引用块与列表项内含空行的 `<table>`。
        let quoted = "> <table>\n> <thead><tr><th>A</th></tr></thead>\n>\n> <tbody><tr><td>B</td></tr></tbody>\n> </table>\n";
        let md_q = Markdown::parse(quoted);
        assert_eq!(md_q.html_blocks.len(), 1);
        assert!(quoted[md_q.html_blocks[0].range.clone()].ends_with("</table>"));

        let quoted_break = "> <table>\n> <thead><tr><th>A</th></tr></thead>\n\n> <tbody><tr><td>B</td></tr></tbody>\n> </table>\n";
        let md_qb = Markdown::parse(quoted_break);
        assert!(md_qb.html_blocks.len() >= 2, "退出引用块的空行不应被跨过");

        let list_tbl = "- item\n  <table>\n  <thead><tr><th>A</th></tr></thead>\n\n  <tbody><tr><td>B</td></tr></tbody>\n  </table>\n";
        let md_l = Markdown::parse(list_tbl);
        assert_eq!(md_l.html_blocks.len(), 1);
        assert!(list_tbl[md_l.html_blocks[0].range.clone()].ends_with("</table>"));
    }

    #[test]
    fn unclosed_html_table_stops_at_blank_line_without_swallowing_following_markdown() {
        let unclosed = "<table>\n  <thead><tr><th>A</th></tr></thead>\n\n# 后续标题\n\n正文 **粗体**\n";
        let md = Markdown::parse(unclosed);
        assert_eq!(md.html_blocks.len(), 1);
        assert!(!unclosed[md.html_blocks[0].range.clone()].contains("后续标题"));
        assert_eq!(md.headings.len(), 1);
        assert_eq!(md.headings[0].title, "后续标题");
        assert!(md.styles.iter().any(|s| s.style == Style::Strong));

        // 注释里的 `</table>` 不能欺骗前瞻护栏。
        let commented = "<table>\n  <tr><td>未闭合</td></tr>\n\n# 标题\n<!-- </table> -->\n";
        let md_c = Markdown::parse(commented);
        assert_eq!(md_c.html_blocks.len(), 1);
        assert_eq!(md_c.headings.len(), 1);
        assert_eq!(md_c.headings[0].title, "标题");

        // 外层未闭合 + 内层完整跨空行 `<table>`：外层在空行处收束，内层完整成块。
        let outer_unclosed = "<table>\n  <tr><td>外</td></tr>\n\n<table>\n  <thead><tr><th>内</th></tr></thead>\n\n  <tbody><tr><td>值</td></tr></tbody>\n</table>\n";
        let md_o = Markdown::parse(outer_unclosed);
        assert_eq!(md_o.html_blocks.len(), 2);
        assert!(outer_unclosed[md_o.html_blocks[0].range.clone()].ends_with("</tr>"));
        assert!(outer_unclosed[md_o.html_blocks[1].range.clone()].starts_with("<table>"));
        assert!(outer_unclosed[md_o.html_blocks[1].range.clone()].ends_with("</table>"));
    }
}
