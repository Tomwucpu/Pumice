//! 对标 Typora 1.14.9 的 HTML/SVG 块预扫描与 Type 2 注释掩码（支持 `O(log K)` 字节回映）。
//!
//! 在 `guard::prepare_fences_and_edit_line` 之后、`math::prepare` 与 `inject_empty_list_sentinels` 之前执行：
//! 1. 按 Typora `BLOCK_OPEN_REG` 与 `depth` 嵌套状态机识别块边界：遇 `depth <= 0`（`CLOSE_INCLUDE`）或空行（`CLOSE_EXCLUDE`）立即结束；
//! 2. 相邻且无空行分隔（`tail == 0`）、同容器前缀的 HTML/SVG 块合并为单一 `HtmlBlock`；
//! 3. 保留完整配对且 `</summary>` 后紧跟空行的顶层 Markdown `<details>` 折叠容器，异常/未配对 `<details>` 与 `</details>` 回退为普通 `HtmlBlock`；
//! 4. 将命中的原始区间在临时副本中掩码为 CommonMark §4.6 Type 2 注释块 `<!-- ... -->`，借其「可打断段落、闭合行即刻结束、内部语法完全隔离」性质消除吞并下文与解析串扰。

use std::{borrow::Cow, collections::HashSet};

use super::guard::has_valid_list_ancestor_chain;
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
    }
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
    offset: usize,
) -> (Vec<bool>, HashSet<usize>) {
    let mut exempt = vec![false; lines.len()];
    let mut paired_starts = HashSet::new();
    // `Some(...)` 表示可豁免为 Markdown 折叠容器的 `<details>`，`None` 表示普通 HTML `<details>`，防止内层 `</details>` 错配外层。
    let mut open_stack: Vec<Option<(usize, usize)>> = Vec::new();

    for (idx, &(rel_start, body)) in lines.iter().enumerate() {
        if is_in_closed_code(closed_code_ranges, idx) {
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

struct ScannedHtmlBlock {
    start_line: usize,
    end_line: usize,
    /// 起点相对 `source`（含容器前缀之后，保持与 `pulldown-cmark` 相同语义）。
    start: usize,
    /// 终点相对 `source`（不含末行 `\r`/`\n`）。
    end: usize,
}

fn can_open_html_block(
    lines: &[(usize, &str)],
    prefixes: &[LinePrefix],
    exempt_details: &[bool],
    closed_code_ranges: &[(usize, usize)],
    line_idx: usize,
) -> Option<(String, LinePrefix)> {
    if is_in_closed_code(closed_code_ranges, line_idx) || exempt_details[line_idx] {
        return None;
    }
    let pre = prefixes[line_idx];
    let body = lines[line_idx].1;
    let content = &body[pre.content_start..];
    if content.is_empty() {
        return None;
    }
    if pre.indent_cols > 3
        && !has_valid_list_ancestor_chain(
            lines,
            line_idx,
            &body[..pre.quote_len],
            pre.indent_cols,
        )
    {
        return None;
    }
    let tag = match_block_open_tag(content)?;
    Some((tag, pre))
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
    let prefixes: Vec<LinePrefix> = lines.iter().map(|&(_, b)| inspect_line_prefix(b)).collect();
    let (exempt_details, paired_details_starts) =
        collect_paired_details_wrappers(&lines, &prefixes, closed_code_ranges, offset);

    let mut scanned: Vec<ScannedHtmlBlock> = Vec::new();
    let mut line_idx = 0usize;
    while line_idx < lines.len() {
        let Some((open_tag, open_pre)) =
            can_open_html_block(&lines, &prefixes, &exempt_details, closed_code_ranges, line_idx)
        else {
            line_idx += 1;
            continue;
        };

        let start_line = line_idx;
        let start = lines[start_line].0 + open_pre.content_start;
        let end_line: usize;
        let mut tail_blank: bool;

        let mut scanner = TagScanner::new(&open_tag);
        let mut cur = start_line;
        loop {
            let body = lines[cur].1;
            let pre = prefixes[cur];
            let content = &body[pre.content_start..];
            if cur > start_line {
                // 退出引用容器或遇空行：按 CLOSE_EXCLUDE 结束当前块且不含当前行。
                if pre.quote_depth < open_pre.quote_depth || content.is_empty() {
                    end_line = cur - 1;
                    tail_blank = true;
                    break;
                }
            }
            scanner.scan_line(content);
            if scanner.depth <= 0 && !scanner.in_comment && !scanner.in_tag && scanner.raw_tag.is_none()
            {
                end_line = cur;
                tail_blank = cur + 1 >= lines.len()
                    || prefixes[cur + 1].quote_depth < open_pre.quote_depth
                    || lines[cur + 1].1[prefixes[cur + 1].content_start..].is_empty();
                break;
            }
            if cur + 1 >= lines.len() {
                end_line = cur;
                tail_blank = true;
                break;
            }
            cur += 1;
        }

        // 若当前块结束于 `CLOSE_INCLUDE` 且下一行紧邻（无空行、同引用层）又开启 HTML/SVG 块，按 Typora 规则合并。
        let mut merged_end_line = end_line;
        let mut next_idx = end_line + 1;
        while !tail_blank && next_idx < lines.len() {
            let Some((next_tag, next_pre)) =
                can_open_html_block(&lines, &prefixes, &exempt_details, closed_code_ranges, next_idx)
            else {
                break;
            };
            if next_pre.quote_depth != open_pre.quote_depth {
                break;
            }
            let mut next_scanner = TagScanner::new(&next_tag);
            let mut ncur = next_idx;
            loop {
                let nbody = lines[ncur].1;
                let npre = prefixes[ncur];
                let ncontent = &nbody[npre.content_start..];
                if ncur > next_idx && (npre.quote_depth < open_pre.quote_depth || ncontent.is_empty())
                {
                    merged_end_line = ncur - 1;
                    tail_blank = true;
                    break;
                }
                next_scanner.scan_line(ncontent);
                if next_scanner.depth <= 0
                    && !next_scanner.in_comment
                    && !next_scanner.in_tag
                    && next_scanner.raw_tag.is_none()
                {
                    merged_end_line = ncur;
                    tail_blank = ncur + 1 >= lines.len()
                        || prefixes[ncur + 1].quote_depth < open_pre.quote_depth
                        || lines[ncur + 1].1[prefixes[ncur + 1].content_start..].is_empty();
                    break;
                }
                if ncur + 1 >= lines.len() {
                    merged_end_line = ncur;
                    tail_blank = true;
                    break;
                }
                ncur += 1;
            }
            next_idx = merged_end_line + 1;
        }

        let end = lines[merged_end_line].0 + lines[merged_end_line].1.len();
        scanned.push(ScannedHtmlBlock {
            start_line,
            end_line: merged_end_line,
            start,
            end,
        });
        line_idx = merged_end_line + 1;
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
            let p_len = prefixes[l].content_start.min(body.len());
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
                let p_len = prefixes[l].content_start.min(body.len());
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
}
