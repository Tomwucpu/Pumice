//! 统一剪贴板清洗、嵌套容器前缀解析/剥离/补齐、围栏升级与上下文感知粘贴规划引擎。
//! 对标 Typora 1.14.18 `UserOp.pasteHandler` / `noChangeLine` 行为。

use super::{
    EditOptions, EditPlan, edit, effective_newline,
    inline::{empty_paragraph_trailing_separator, plan_paste},
    noop, replace,
    wrapped_block::display_math_body_range,
};
use crate::{
    BlockKind, CodeBlock, ListItemKind, Markdown, MathKind, Selection, Span, Style,
    list::{ListDoc, indent_columns_cm, indent_columns_cm_from},
    parse_prefix,
};

/// 粘贴模式（区分富粘贴、纯文本粘贴与拖放/多图片段插入）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PasteMode {
    /// `Ctrl+V`：启用剪贴板清洗、首尾空行裁剪、URL 自动建链（仅散文）、TSV 转表、列表合并、容器前缀补齐与围栏升级。
    #[default]
    Rich,
    /// `Ctrl+Shift+V` / 多行 IME 上屏：跳过 URL 建链与 TSV 转表，仍执行清洗、首尾空行裁剪、容器前缀补齐、围栏升级与单行保护。
    Plain,
    /// 多文件/多图拖放片段插入：仅按当前容器补齐后续行前缀，不做 URL/TSV/列表改写，也不裁切首尾空格或换行。
    PrefixedSnippet,
}

/// 目标行所处外层容器链的续行前缀与空行前缀。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerPrefix {
    /// 非空续行前缀（例如 `""`、`"> "`、`"  "`、`">   "`、`"  > "`、`">   > "`、`"    > "`）。
    pub line_prefix: String,
    /// 纯空分隔行前缀（有 `>` 时截断到最后一个 `>`，如 `">"`、`"  >"`、`">   >"`；无 `>` 时为 `""`）。
    pub blank_prefix: String,
    /// 包裹该位置的引用层级数。
    pub quote_depth: usize,
    /// 是否处于列表项内。
    pub in_list: bool,
}

impl ContainerPrefix {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.line_prefix.is_empty()
    }

    /// 给定行尾换行符 `nl`，对 `payload` 的第 2..N 行施加容器前缀（首行原样保留）。
    pub fn apply_after_first_line(&self, payload: &str, nl: &str) -> String {
        if self.line_prefix.is_empty() && !payload.contains('\n') && !payload.contains('\r') {
            return payload.to_owned();
        }
        let normalized = payload.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines = normalized.split('\n');
        let Some(first) = lines.next() else {
            return String::new();
        };
        let mut out = String::with_capacity(normalized.len() + self.line_prefix.len() * 4);
        out.push_str(first);
        for raw_line in lines {
            out.push_str(nl);
            if raw_line.trim().is_empty() {
                out.push_str(&self.blank_prefix);
            } else {
                out.push_str(&self.line_prefix);
                out.push_str(raw_line);
            }
        }
        out
    }

    /// 对 `payload` 的所有行（含首行）施加容器前缀。
    pub fn apply_all_lines(&self, payload: &str, nl: &str) -> String {
        let normalized = payload.replace("\r\n", "\n").replace('\r', "\n");
        let mut out = String::with_capacity(normalized.len() + self.line_prefix.len() * 4);
        for (i, raw_line) in normalized.split('\n').enumerate() {
            if i > 0 {
                out.push_str(nl);
            }
            if raw_line.trim().is_empty() {
                out.push_str(&self.blank_prefix);
            } else {
                out.push_str(&self.line_prefix);
                out.push_str(raw_line);
            }
        }
        out
    }
}

/// 清洗剪贴板文本（对标 Typora 1.14.18）：
/// - 统一 `\r\n` / `\r` 为 `\n`；
/// - 移除控制字符 `[\u{0000}-\u{0008}\u{000B}-\u{001F}]`（保留 `\t` 与 `\n`）及零宽空格 `\u{200B}`；
/// - 将不间断空格 `\u{00A0}` 替换为普通空格 `' '`；
/// - `trim_blank_edges` 为 `true` 时裁掉首尾连续换行符 `\n`（保留首行行首空格/Tab 缩进）。
pub fn sanitize_clipboard_text(raw: &str, trim_blank_edges: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\u{00A0}' => out.push(' '),
            '\u{200B}' => {}
            c if ('\u{0000}'..='\u{0008}').contains(&c)
                || ('\u{000B}'..='\u{001F}').contains(&c) => {}
            c => out.push(c),
        }
    }
    if trim_blank_edges {
        let trimmed = out.trim_matches('\n');
        if trimmed.len() != out.len() {
            return trimmed.to_owned();
        }
    }
    out
}

/// 返回小于 `offset` 的最近 UTF-8 字符边界（`offset == 0` 时返回 `0`），用于选区尾端安全探测。
fn prev_char_boundary(text: &str, offset: usize) -> usize {
    let at = offset.min(text.len()).saturating_sub(1);
    text.floor_char_boundary(at)
}

/// 定位 `offset` 所在行的 `(line_start, line_end_no_cr, line_raw_end_no_lf)`。
fn line_bounds(text: &str, offset: usize) -> (usize, usize, usize) {
    let at = text.floor_char_boundary(offset.min(text.len()));
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let end = start + text[start..raw_end].trim_end_matches('\r').len();
    (start, end, raw_end)
}

/// 从 `line_prefix` 生成纯空分隔行前缀：存在 `>` 时截断到最后一个 `>`，否则返回空串。
pub(crate) fn blank_prefix_from_line_prefix(line_prefix: &str) -> String {
    match line_prefix.rfind('>') {
        Some(pos) => line_prefix[..=pos].to_owned(),
        None => String::new(),
    }
}

/// 判断字节偏移 `at` 是否处于 `span` 所涵盖的容器范围内（包含文末无换行或行尾边界）。
fn span_covers_offset(text: &str, span: &Span, at: usize) -> bool {
    if span.is_empty() {
        return false;
    }
    if span.start <= at && at < span.end {
        return true;
    }
    at == span.end && text.as_bytes().get(span.end.saturating_sub(1)) != Some(&b'\n')
}

/// 解析单行开头的 `>` 引用标记及可选单个尾随空白，返回 `(消耗字节数, 消耗列数)`。
fn consume_one_quote_marker(slice: &str, col: usize, max_lead_ws: usize) -> Option<(usize, usize)> {
    let bytes = slice.as_bytes();
    let mut i = 0;
    let mut c = col;
    while i < bytes.len() {
        match bytes[i] {
            b' ' => {
                i += 1;
                c += 1;
            }
            b'\t' => {
                i += 1;
                c += 4 - (c % 4);
            }
            _ => break,
        }
    }
    if c - col > max_lead_ws || bytes.get(i) != Some(&b'>') {
        return None;
    }
    i += 1;
    c += 1;
    if let Some(&after) = bytes.get(i) {
        if after == b' ' {
            i += 1;
            c += 1;
        } else if after == b'\t' {
            i += 1;
            c += 4 - (c % 4);
        }
    }
    Some((i, c))
}

/// 解析单行开头的列表标记（无序 `-`/`*`/`+` 或有序 `1.`/`1)` + 空白），返回消耗字节数与列宽。
fn consume_one_list_marker(slice: &str, col: usize) -> Option<(usize, usize)> {
    let bytes = slice.as_bytes();
    let mut i = 0;
    let mut c = col;
    while i < bytes.len() {
        match bytes[i] {
            b' ' => {
                i += 1;
                c += 1;
            }
            b'\t' => {
                i += 1;
                c += 4 - (c % 4);
            }
            _ => break,
        }
    }
    let marker_start = i;
    let bullet = bytes.get(i).is_some_and(|b| matches!(b, b'-' | b'*' | b'+'))
        && bytes
            .get(i + 1)
            .is_some_and(|b| matches!(b, b' ' | b'\t'));
    if bullet {
        i += 1;
        c += 1;
    } else if bytes.get(i).is_some_and(u8::is_ascii_digit) {
        let digits = bytes[i..].iter().take_while(|b| b.is_ascii_digit()).count();
        let delim = bytes.get(i + digits).copied();
        let trailing = bytes
            .get(i + digits + 1)
            .is_some_and(|b| matches!(b, b' ' | b'\t'));
        if !matches!(delim, Some(b'.' | b')')) || !trailing {
            return None;
        }
        i += digits + 1;
        c += digits + 1;
    } else {
        return None;
    }
    if bytes.get(i) == Some(&b'\t') {
        i += 1;
        c += 4 - (c % 4);
    } else {
        let spaces = bytes[i..].iter().take_while(|&&b| b == b' ').count();
        // CommonMark §5.2：列表标记后接 ≥5 个空格时属于缩进代码块，仅消费 1 个空格作为标记尾随空白。
        let consumed_spaces = if spaces >= 5 { 1 } else { spaces };
        i += consumed_spaces;
        c += consumed_spaces;
    }
    (i > marker_start).then_some((i, c))
}

/// 将任意嵌套的前缀切片（如 `"- > "`、`"> - "`、`"10. > "`、`">   "`）转为续行容器前缀（如 `"  > "`、`">   "`、`"    > "`）。
pub(crate) fn prefix_slice_to_continuation(prefix: &str) -> ContainerPrefix {
    let mut line_prefix = String::new();
    let mut pos = 0usize;
    let mut col = 0usize;
    let mut quote_depth = 0usize;
    let mut in_list = false;

    while pos < prefix.len() {
        let rest = &prefix[pos..];
        let mut ws_end = 0usize;
        let mut ws_col = col;
        for &b in rest.as_bytes() {
            match b {
                b' ' => {
                    ws_end += 1;
                    ws_col += 1;
                }
                b'\t' => {
                    ws_end += 1;
                    ws_col += 4 - (ws_col % 4);
                }
                _ => break,
            }
        }
        let after_ws = &rest[ws_end..];
        if after_ws.is_empty() {
            line_prefix.push_str(&" ".repeat(ws_col - col));
            break;
        }
        if let Some(after_gt) = after_ws.strip_prefix('>') {
            line_prefix.push_str(&" ".repeat(ws_col - col));
            line_prefix.push('>');
            quote_depth += 1;
            pos += ws_end + 1;
            col = ws_col + 1;
            if let Some(ch) = after_gt.chars().next() {
                if ch == ' ' {
                    line_prefix.push(' ');
                    pos += 1;
                    col += 1;
                } else if ch == '\t' {
                    let step = 4 - (col % 4);
                    line_prefix.push_str(&" ".repeat(step));
                    pos += 1;
                    col += step;
                } else {
                    line_prefix.push(' ');
                }
            } else {
                line_prefix.push(' ');
            }
            continue;
        }
        if let Some((consumed, next_col)) = consume_one_list_marker(rest, col) {
            in_list = true;
            line_prefix.push_str(&" ".repeat(next_col - col));
            pos += consumed;
            col = next_col;
            continue;
        }
        // 非容器字符（不应出现在正常前缀中），安全停止。
        break;
    }

    let blank_prefix = blank_prefix_from_line_prefix(&line_prefix);
    ContainerPrefix {
        line_prefix,
        blank_prefix,
        quote_depth,
        in_list,
    }
}

/// 基于 `md.blocks` 外层容器链与当前行前缀，计算任意字节偏移处的权威 `ContainerPrefix`。
/// 完整支持引用、列表、任务列表、Alert、脚注以及 `- > `、`- > - `、`> - > `、`10. > ` 等任意混合嵌套。
pub fn container_prefix_at(
    text: &str,
    md: &Markdown,
    at: usize,
    opts: &EditOptions,
) -> ContainerPrefix {
    let at = at.min(text.len());
    let (line_start, line_end, _) = line_bounds(text, at);
    let line = &text[line_start..line_end];

    let mut containers: Vec<&crate::Block> = md
        .blocks
        .iter()
        .filter(|b| {
            matches!(
                b.kind,
                BlockKind::Quote | BlockKind::ListItem { .. } | BlockKind::FootnoteDef
            ) && (span_covers_offset(text, &b.range, at)
                || span_covers_offset(text, &b.range, line_start))
        })
        .collect();

    // 去重并按外层到内层排序。
    containers.sort_by_key(|b| (b.range.start, std::cmp::Reverse(b.range.end)));
    containers.dedup_by_key(|b| (b.kind, b.range.start, b.range.end));

    // 若解析器因编辑守护/未闭合空行未产生 ListItem/Quote 块，回退到 `parse_prefix`。
    if containers.is_empty() {
        if let Some(pre) = parse_prefix(line) {
            if !pre.marker.is_empty() {
                let lp = pre.item_continuation_indent(opts.indent);
                let bp = blank_prefix_from_line_prefix(&lp);
                return ContainerPrefix {
                    line_prefix: lp,
                    blank_prefix: bp,
                    quote_depth: pre.quote_depth(),
                    in_list: true,
                };
            }
            if !pre.quote.is_empty() {
                let lp = if pre.quote.ends_with([' ', '\t']) {
                    pre.quote.clone()
                } else {
                    format!("{} ", pre.quote)
                };
                let bp = blank_prefix_from_line_prefix(&lp);
                return ContainerPrefix {
                    line_prefix: lp,
                    blank_prefix: bp,
                    quote_depth: pre.quote_depth(),
                    in_list: false,
                };
            }
        }
        return ContainerPrefix::default();
    }

    // 仅存在非嵌套单层引用或单层列表时保留既有 Tab/缩进风格；混合嵌套按外到内精确累加列宽。
    let has_mixed = {
        let mut seen_item = false;
        let mut mixed = false;
        for c in &containers {
            match c.kind {
                BlockKind::ListItem { .. } => seen_item = true,
                BlockKind::Quote if seen_item => {
                    mixed = true;
                    break;
                }
                _ => {}
            }
        }
        mixed
    };
    let has_footnote = containers.iter().any(|c| c.kind == BlockKind::FootnoteDef);

    if !has_mixed && !has_footnote {
        let last = containers.last().unwrap();
        match last.kind {
            BlockKind::Quote => {
                // 若当前行自身已包含匹配层数的引用前缀，优先保留原风格（如 `"> "` 或 `"> > "`），
                // 避免把 `">  "` 改坏。
                if let Some(pre) = parse_prefix(line)
                    && pre.quote_depth() == containers.len()
                    && !pre.quote.is_empty()
                {
                    let lp = if pre.quote.ends_with([' ', '\t']) {
                        pre.quote
                    } else {
                        format!("{} ", pre.quote)
                    };
                    let bp = blank_prefix_from_line_prefix(&lp);
                    return ContainerPrefix {
                        line_prefix: lp,
                        blank_prefix: bp,
                        quote_depth: containers.len(),
                        in_list: false,
                    };
                }
                let lp = "> ".repeat(containers.len());
                let bp = blank_prefix_from_line_prefix(&lp);
                return ContainerPrefix {
                    line_prefix: lp,
                    blank_prefix: bp,
                    quote_depth: containers.len(),
                    in_list: false,
                };
            }
            BlockKind::ListItem { .. } => {
                let (o_ls, o_le, _) = line_bounds(text, last.range.start);
                let owner_line = &text[o_ls..o_le];
                if let Some(pre) = parse_prefix(owner_line)
                    && !pre.marker.is_empty()
                {
                    let lp = pre.item_continuation_indent(opts.indent);
                    let bp = blank_prefix_from_line_prefix(&lp);
                    return ContainerPrefix {
                        line_prefix: lp,
                        blank_prefix: bp,
                        quote_depth: pre.quote_depth(),
                        in_list: true,
                    };
                }
            }
            _ => {}
        }
    }

    // 通用外到内容器链（覆盖 `- > `、`- > - `、`> - > `、`10. > `、脚注定义及任意嵌套）。
    let mut line_prefix = String::new();
    let mut quote_depth = 0usize;
    let mut in_list = false;
    let mut cur_col = 0usize;
    let mut prev_owner_line: Option<usize> = None;
    let mut prev_end_rel: usize = 0;

    for c in &containers {
        match c.kind {
            BlockKind::Quote => {
                // 若引用紧贴在外层列表项同一行（如 `10. > foo`），确保已保留外层列表标记宽并跳过 `>` 后单个空白。
                line_prefix.push_str("> ");
                quote_depth += 1;
                cur_col += 2;
                let (q_ls, q_le, _) = line_bounds(text, c.range.start);
                let q_rel = c.range.start.saturating_sub(q_ls);
                let after_gt_ws = usize::from(matches!(
                    text[q_ls..q_le].as_bytes().get(q_rel + 1),
                    Some(b' ' | b'\t')
                ));
                prev_owner_line = Some(q_ls);
                prev_end_rel = q_rel + 1 + after_gt_ws;
            }
            BlockKind::ListItem { .. } => {
                in_list = true;
                let (c_ls, c_le, _) = line_bounds(text, c.range.start);
                let c_line = &text[c_ls..c_le];
                // 跳过同层已消费的外层引用/列表前缀，准确捕捉相对缩进（如 `- a\n   - b` 的额外 1 空格）。
                let rel_start = if prev_owner_line == Some(c_ls) {
                    prev_end_rel.min(c.range.start.saturating_sub(c_ls))
                } else {
                    let (_, after_q) = strip_n_quotes_prefix(c_line, quote_depth);
                    let consumed_q = c_line.len() - after_q.len();
                    if consumed_q > 0 && consumed_q <= c.range.start.saturating_sub(c_ls) {
                        consumed_q
                    } else {
                        c.range.start.saturating_sub(c_ls)
                    }
                };
                let slice = &c_line[rel_start.min(c_line.len())..];
                let item_start_col = cur_col;
                if let Some((consumed, next_col)) = consume_one_list_marker(slice, item_start_col) {
                    let width = next_col.saturating_sub(item_start_col);
                    line_prefix.push_str(&" ".repeat(width.max(2)));
                    cur_col += width.max(2);
                    prev_owner_line = Some(c_ls);
                    prev_end_rel = (rel_start + consumed).min(c_line.len());
                } else {
                    line_prefix.push_str("  ");
                    cur_col += 2;
                }
            }
            BlockKind::FootnoteDef => {
                // 若当前行是脚注续行且已有更深缩进，保留 4 空格基础缩进即可满足 CommonMark。
                line_prefix.push_str("    ");
                cur_col += 4;
            }
            _ => {}
        }
    }

    // 若当前行在末尾仍带有未进入 `md.blocks` 的同行内嵌引用（如新建 `- > `），补齐。
    if quote_depth == 0
        && in_list
        && let Some(pre) = parse_prefix(line)
        && !pre.marker.is_empty()
        && line[pre.body_start()..].starts_with('>')
    {
        // 仅当 `>` 不是普通文本比较符（如 `md.blocks` 已确认不存在 Quote 时忽略）。
        let _ = pre;
    }

    let blank_prefix = blank_prefix_from_line_prefix(&line_prefix);
    ContainerPrefix {
        line_prefix,
        blank_prefix,
        quote_depth,
        in_list,
    }
}

fn strip_n_quotes_prefix(line: &str, max_quotes: usize) -> (usize, &str) {
    let mut pos = 0usize;
    let mut col = 0usize;
    let mut count = 0usize;
    while count < max_quotes {
        if let Some((consumed, next_col)) = consume_one_quote_marker(&line[pos..], col, usize::MAX)
        {
            pos += consumed;
            col = next_col;
            count += 1;
        } else {
            break;
        }
    }
    (count, &line[pos..])
}

/// 获取闭合围栏/数学/HTML 块某一正文行的容器前缀（`line_prefix` + `blank_prefix`）。
fn literal_block_container_prefix(
    text: &str,
    md: &Markdown,
    block_open_start: usize,
    first_body_line_start: usize,
    first_body_line_end: usize,
    opts: &EditOptions,
) -> ContainerPrefix {
    let (open_ls, _, _) = line_bounds(text, block_open_start);
    let open_prefix_slice = &text[open_ls..block_open_start];
    let container_quotes = open_prefix_slice.bytes().filter(|&b| b == b'>').count();
    let open_col = indent_columns_cm(open_prefix_slice);
    let in_container = container_quotes > 0
        || md.item_depth(block_open_start) > 0
        || md.quote_depth(block_open_start) > 0
        || md
            .blocks_at_line(line_count_at(text, block_open_start))
            .any(|b| matches!(b.kind, BlockKind::FootnoteDef));

    if !in_container {
        return ContainerPrefix::default();
    }

    // 若正文首行本身就带有真实容器前缀（保留既有 `>` / Tab / prettyIndent 风格），直接复用。
    if first_body_line_start < first_body_line_end {
        let first_body_line = &text[first_body_line_start..first_body_line_end];
        let hide = crate::markdown::parse::nested_code_line_prefix_len(
            first_body_line,
            container_quotes,
            open_col,
        );
        if hide > 0 {
            let actual = &first_body_line[..hide];
            let bp = blank_prefix_from_line_prefix(actual);
            return ContainerPrefix {
                line_prefix: actual.to_owned(),
                blank_prefix: bp,
                quote_depth: container_quotes,
                in_list: md.item_depth(block_open_start) > 0,
            };
        }
    }

    // 空块或无前缀首行：从开围栏前缀切片推导续行前缀；若纯顶层误缩进 1–3 空格则结合 `container_prefix_at`。
    let derived = prefix_slice_to_continuation(open_prefix_slice);
    if !derived.is_empty() && (derived.quote_depth > 0 || derived.in_list) {
        return derived;
    }
    container_prefix_at(text, md, block_open_start, opts)
}

fn line_count_at(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())]
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
}

/// 剥离选区 `range` 内嵌套字面块（围栏代码块、缩进代码块、块级公式、HTML 块）的隐藏容器前缀，
/// 供实时模式复制（`Ctrl+C`、右键复制代码块内容、卡片复制按钮）使用，避免复制到 `> ` / `  ` 等前缀。
pub fn strip_container_prefixes_in_range(text: &str, md: &Markdown, range: Span) -> String {
    let start = range.start.min(text.len());
    let end = range.end.clamp(start, text.len());
    if start == end {
        return String::new();
    }
    let slice = &text[start..end];
    if !slice.contains('\n') && start > line_bounds(text, start).0 {
        return slice.to_owned();
    }

    let probe = start;
    // 1. 围栏/缩进代码块。
    if let Some(cb) = md
        .code_block_at(probe)
        .or_else(|| probe.checked_sub(1).and_then(|p| md.code_block_at(p)))
        && cb.range.start <= probe
        && end <= cb.range.end
        && start >= cb.content.start.min(cb.range.start)
    {
        return strip_using_markers_or_prefix(text, md, start, end, |ls, le| {
            md.code_line_content_start(cb, ls, le)
        });
    }

    // 2. 块级公式（`$$` / `\[`）。
    if let Some(math) = md
        .math
        .iter()
        .find(|m| {
            m.kind == MathKind::Display
                && m.range.start <= probe
                && probe <= m.range.end
                && end <= m.range.end
        })
    {
        let (open_ls, _, _) = line_bounds(text, math.open.start);
        let open_prefix = &text[open_ls..math.open.start];
        if math.has_display_container(open_prefix) {
            return strip_using_markers_or_prefix(text, md, start, end, |ls, le| {
                ls + math.display_body_prefix_len(open_prefix, &text[ls..le])
            });
        }
    }

    // 3. HTML 块（含 `<div>`/`<table>` 等嵌套在引用或列表内）。
    if let Some(html) = md.html_block_at(probe)
        && end <= html.range.end
    {
        let qd = md.quote_depth(html.range.start);
        let id = md.item_depth(html.range.start);
        if qd > 0 || id > 0 {
            let (open_ls, _, _) = line_bounds(text, html.range.start);
            let open_prefix = &text[open_ls..html.range.start];
            let open_col = indent_columns_cm(open_prefix);
            return strip_using_markers_or_prefix(text, md, start, end, |ls, le| {
                ls + crate::markdown::parse::nested_code_line_prefix_len(
                    &text[ls..le],
                    qd,
                    open_col,
                )
            });
        }
    }

    slice.to_owned()
}

fn strip_using_markers_or_prefix(
    text: &str,
    _md: &Markdown,
    start: usize,
    end: usize,
    body_start_fn: impl Fn(usize, usize) -> usize,
) -> String {
    let mut out = String::with_capacity(end - start);
    let mut pos = start;
    let mut first = true;
    for raw in text[start..end].split_inclusive('\n') {
        let (ls, le, _) = line_bounds(text, pos);
        let line_len = raw.len();
        let body_start = body_start_fn(ls, le).min(pos + raw.trim_end_matches(['\r', '\n']).len());
        if first && pos >= body_start {
            // 选区从行中可见正文开始，第 1 行不剥离。
            out.push_str(raw);
        } else if pos < body_start {
            out.push_str(&text[body_start..pos + line_len]);
        } else {
            out.push_str(raw);
        }
        pos += line_len;
        first = false;
    }
    out
}

/// 判断光标是否位于行内代码跨度或行内公式内（取代脆弱的奇偶反引号计数，兼容 `` \` `` 转义与多反引号）。
pub fn is_in_inline_code_or_math(text: &str, md: &Markdown, at: usize) -> bool {
    let at = at.min(text.len());
    if md
        .inline_spans_enclosing(at, at, false)
        .into_iter()
        .any(|s| {
            matches!(s.kind, Style::Code | Style::Math)
                && s.content.start <= at
                && at <= s.content.end
        })
    {
        return true;
    }
    if md
        .math
        .iter()
        .any(|m| m.kind == MathKind::Inline && m.content.start <= at && at <= m.content.end)
    {
        return true;
    }
    // 兜底：检测当前行光标前是否存在未闭合且未转义的反引号跨度。
    let (ls, _, _) = line_bounds(text, at);
    has_unclosed_backtick(&text[ls..at])
}

fn has_unclosed_backtick(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    let mut i = 0usize;
    let mut open_ticks: Option<usize> = None;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let bs = bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count();
        if bs % 2 == 1 {
            i += 1;
            continue;
        }
        let mut ticks = 1usize;
        while i + ticks < bytes.len() && bytes[i + ticks] == b'`' {
            ticks += 1;
        }
        match open_ticks {
            None => open_ticks = Some(ticks),
            Some(open) if open == ticks => open_ticks = None,
            Some(_) => {}
        }
        i += ticks;
    }
    open_ticks.is_some()
}

/// 判断光标是否位于链接引用定义（`[label]: url`）内。
fn is_in_link_def(text: &str, md: &Markdown, at: usize) -> bool {
    md.link_defs
        .iter()
        .any(|def| span_covers_offset(text, &def.range, at))
        || md
            .blocks
            .iter()
            .any(|b| b.kind == BlockKind::LinkDef && span_covers_offset(text, &b.range, at))
}

/// 判断当前选区是否允许 URL 自动建链（仅常规正文/容器散文选区启用）。
pub fn is_url_paste_allowed(text: &str, md: &Markdown, sel: Selection) -> bool {
    let r = sel.range();
    if r.is_empty() || r.end > text.len() {
        return false;
    }
    let probes = [
        text.floor_char_boundary(r.start.min(text.len())),
        prev_char_boundary(text, r.end),
    ];
    for at in probes {
        if super::is_in_literal_or_hr(text, md, at)
            || is_in_inline_code_or_math(text, md, at)
            || is_in_link_def(text, md, at)
            || md
                .tables
                .iter()
                .any(|t| t.start <= at && at < t.end)
        {
            return false;
        }
    }
    true
}

fn is_autolink_url(pasted: &str) -> bool {
    !pasted.chars().any(char::is_whitespace)
        && ["https://", "http://", "mailto:"]
            .iter()
            .any(|prefix| pasted.strip_prefix(prefix).is_some_and(|v| !v.is_empty()))
}

/// 在当前位置按外层容器链为多行文本补齐前缀（供拖放多图、选区覆写及包裹块共用）。
pub fn prefix_multiline_for_container(
    text: &str,
    md: &Markdown,
    at: usize,
    payload: &str,
    opts: &EditOptions,
) -> String {
    if !payload.contains('\n') && !payload.contains('\r') {
        return payload.to_owned();
    }
    let nl = effective_newline(text, opts.default_line_ending);
    let prefix = container_prefix_at(text, md, at, opts);
    prefix.apply_after_first_line(payload, nl)
}

/// 若光标落在行首隐藏容器前缀内，将其向前钳制到可见正文起点。
fn clamp_selection_out_of_prefix(
    text: &str,
    md: &Markdown,
    mut sel: Selection,
    line_body_start: usize,
) -> Selection {
    let r = sel.range();
    if r.start < line_body_start {
        if r.is_empty() {
            sel = Selection::caret(line_body_start);
        } else {
            let new_start = line_body_start;
            let new_end = r.end.max(line_body_start);
            sel = if sel.head >= sel.anchor {
                Selection {
                    anchor: new_start,
                    head: new_end,
                }
            } else {
                Selection {
                    anchor: new_end,
                    head: new_start,
                }
            };
        }
    }
    let _ = (text, md);
    sel
}

/// 计算围栏代码块开围栏的 `(围栏字符, 围栏长度)`。
fn fenced_code_marker_info(text: &str, block: &CodeBlock) -> Option<(u8, usize)> {
    let open = text.get(block.open_line.clone())?;
    let lead = open.bytes().take_while(|&b| b == b' ').count();
    let ch = *open.as_bytes().get(lead)?;
    if !matches!(ch, b'`' | b'~') {
        return None;
    }
    let len = open.as_bytes()[lead..]
        .iter()
        .take_while(|&&b| b == ch)
        .count();
    (len >= 3).then_some((ch, len))
}

/// 扫描插入后的可见行（剥离容器前缀后）是否出现可提前闭合外层围栏的同种围栏行，返回所需最小新围栏长度。
fn required_upgraded_fence_len(
    visible_lines: &str,
    fence_char: u8,
    current_len: usize,
) -> Option<usize> {
    let mut max_hit = 0usize;
    for raw in visible_lines.split('\n') {
        let line = raw.trim_end_matches('\r');
        let lead = line.bytes().take_while(|&b| b == b' ').count();
        if lead > 3 {
            continue;
        }
        let rest = &line.as_bytes()[lead..];
        let run = rest.iter().take_while(|&&b| b == fence_char).count();
        if run >= current_len && rest[run..].iter().all(|b| b.is_ascii_whitespace()) {
            max_hit = max_hit.max(run);
        }
    }
    (max_hit >= current_len).then_some(max_hit + 1)
}

/// 规划围栏代码块内的粘贴（支持容器前缀补齐、空块闭围栏保护、光标钳制与同种围栏自动升级为单次原子编辑）。
fn plan_fenced_code_paste(
    text: &str,
    sel: Selection,
    md: &Markdown,
    block: &CodeBlock,
    clean: &str,
    nl: &str,
    opts: &EditOptions,
) -> EditPlan {
    let is_empty_closed = block.close_line.as_ref().is_some_and(|c| {
        line_count_at(text, c.start) == line_count_at(text, block.open_line.start) + 1
    });
    let (open_ls, _, _) = line_bounds(text, block.open_line.start);
    let open_prefix_slice = &text[open_ls..block.open_line.start];
    let container_quotes = open_prefix_slice.bytes().filter(|&b| b == b'>').count();
    let open_col = indent_columns_cm(open_prefix_slice);
    let close_ls = block.close_line.as_ref().map(|c| line_bounds(text, c.start).0);
    let close_prefix_len_for = |close_span: &Span| -> usize {
        let cls = line_bounds(text, close_span.start).0;
        if close_span.start > cls {
            close_span.start - cls
        } else if container_quotes > 0 || open_col > 0 {
            crate::markdown::parse::nested_code_line_prefix_len(
                &text[cls..close_span.end],
                container_quotes,
                open_col,
            )
        } else {
            0
        }
    };
    let first_body_ls = if block.content.is_empty() {
        block.content.start
    } else {
        line_bounds(text, block.content.start).0
    };
    let first_body_le = if block.content.is_empty() {
        block.content.start
    } else {
        line_bounds(text, block.content.start).1
    };
    let prefix = literal_block_container_prefix(
        text,
        md,
        block.open_line.start,
        first_body_ls,
        first_body_le,
        opts,
    );

    let body_end = block.editable_content_end(text);
    let mut r = sel.range();

    // 若位于空围栏代码块闭围栏行首（如 `> ```\n> ``` `），替换闭围栏行现有容器前缀避免双前缀粘连。
    let (edit_range, mut inserted, caret_rel_end, close_guard_needed) = if is_empty_closed {
        let close_span = block.close_line.as_ref().unwrap();
        let insert_start = close_ls.unwrap_or(block.content.start);
        let cp_len = close_prefix_len_for(close_span);
        let insert_end = (insert_start + cp_len).min(close_span.end);
        let close_prefix = &text[insert_start..insert_end];
        let mut s = String::new();
        s.push_str(&prefix.line_prefix);
        let prefixed = prefix.apply_after_first_line(clean, nl);
        s.push_str(&prefixed);
        let caret_len = s.len();
        if !prefixed.ends_with('\n') && !prefixed.ends_with('\r') {
            s.push_str(nl);
        }
        s.push_str(close_prefix);
        (insert_start..insert_end, s, caret_len, true)
    } else {
        let first_content_start = md.code_line_content_start(block, first_body_ls, first_body_le);
        let clamped_start = r.start.clamp(first_content_start, body_end);
        let clamped_end = r.end.clamp(clamped_start, body_end);
        let (ls, le, _) = line_bounds(text, clamped_start);
        let line_body_start = md.code_line_content_start(block, ls, le);
        let clamped_sel = clamp_selection_out_of_prefix(
            text,
            md,
            Selection {
                anchor: clamped_start,
                head: clamped_end,
            },
            line_body_start,
        );
        r = clamped_sel.range();
        let prefixed = prefix.apply_after_first_line(clean, nl);
        let caret_len = prefixed.len();
        (r, prefixed, caret_len, false)
    };

    // 检查是否需要同步加长外层开/闭围栏（单次原子编辑，支持一步撤销）。
    if let Some(close_span) = &block.close_line
        && let Some((fence_char, open_len)) = fenced_code_marker_info(text, block)
    {
        // 组合粘贴位置所在可见行的前导/尾随内容，确保即使分次拼出 ```` ``` ```` 也能识别。
        let mut check_text = clean.to_owned();
        if !close_guard_needed {
            let (ls, le, _) = line_bounds(text, edit_range.start);
            let line_body_start = md.code_line_content_start(block, ls, le);
            let (_, end_le, _) = line_bounds(text, edit_range.end);
            let before = &text[line_body_start.min(edit_range.start)..edit_range.start];
            let after = &text[edit_range.end..end_le.max(edit_range.end)];
            check_text = format!("{before}{clean}{after}");
        }
        if let Some(new_len) = required_upgraded_fence_len(&check_text, fence_char, open_len) {
            let new_fence: String = std::iter::repeat_n(fence_char as char, new_len).collect();
            let open_lead_slice = &text[open_ls..block.open_line.start];
            let open_body = &text[block.open_line.clone()];
            let open_ws = open_body.bytes().take_while(|&b| b == b' ').count();
            let open_after_fence = &open_body[open_ws + open_len..];
            let upgraded_open = format!(
                "{open_lead_slice}{}{new_fence}{open_after_fence}",
                &open_body[..open_ws]
            );

            let close_line_start = close_ls.unwrap_or(close_span.start);
            let close_raw = &text[close_line_start..close_span.end];
            let close_prefix_len = close_prefix_len_for(close_span).min(close_raw.len());
            let close_body = &close_raw[close_prefix_len..];
            let close_ws = close_body.bytes().take_while(|&b| b == b' ').count();
            let close_run = close_body.as_bytes()[close_ws..]
                .iter()
                .take_while(|&&b| b == fence_char)
                .count();
            let close_tail = &close_body[close_ws + close_run..];
            let upgraded_close = format!(
                "{}{}{new_fence}{close_tail}",
                &close_raw[..close_prefix_len],
                &close_body[..close_ws]
            );

            let mid_before = &text[block.open_line.end..edit_range.start];
            let mid_after = &text[edit_range.end..close_line_start];
            let full_replacement = if is_empty_closed {
                let inserted_body = inserted
                    .strip_suffix(&close_raw[..close_prefix_len])
                    .unwrap_or(&inserted);
                format!("{upgraded_open}{mid_before}{inserted_body}{upgraded_close}")
            } else {
                format!("{upgraded_open}{mid_before}{inserted}{mid_after}{upgraded_close}")
            };
            let caret = open_ls + upgraded_open.len() + mid_before.len() + caret_rel_end;
            return edit(open_ls..close_span.end, full_replacement, caret);
        }
    }

    if !inserted.is_empty() || !edit_range.is_empty() {
        let caret = edit_range.start + caret_rel_end;
        if close_guard_needed {
            return edit(edit_range, inserted, caret);
        }
        inserted.truncate(caret_rel_end);
        return edit(edit_range, inserted, caret);
    }
    noop(sel)
}

/// 规划带续行/子项的多行同族列表粘贴（对齐 Typora 1.14.18）。
fn try_plan_compatible_list_paste(
    text: &str,
    sel: Selection,
    clean: &str,
    nl: &str,
    opts: &EditOptions,
) -> Option<EditPlan> {
    if !clean.contains('\n') {
        return None;
    }
    let r = sel.range();
    let doc = ListDoc::parse_around(text, r.clone());
    let first_idx = doc.line_at_offset(r.start);
    let first = doc.lines.get(first_idx)?;
    if first.in_literal {
        return None;
    }
    let o_idx = doc.owning_item(first_idx)?;
    let owner = &doc.lines[o_idx];
    let owner_kind = owner.kind?;
    let quote_sep = owner.quote_sep();
    let pasted_lines: Vec<&str> = clean.split('\n').collect();
    if pasted_lines.len() < 2 {
        return None;
    }

    // 检查待粘贴内容是否构成合法的同族列表树（允许续行、嵌套子项、空行与缩进代码）。
    let first_non_empty = pasted_lines.iter().copied().find(|l| !l.trim().is_empty())?;
    let first_pre = parse_prefix(first_non_empty)?;
    if !first_pre.quote.is_empty() || first_pre.marker.is_empty() {
        return None;
    }
    let root_indent_cols = indent_columns_cm(&first_pre.indent);
    let same_root_family = |pre: &crate::LinePrefix| match owner_kind {
        ListItemKind::Ordered => pre.ordered,
        ListItemKind::Unordered | ListItemKind::Task => !pre.ordered,
    };
    if !same_root_family(&first_pre) {
        return None;
    }

    let mut cur_item_indent = root_indent_cols;
    for raw_line in &pasted_lines {
        if raw_line.trim().is_empty() {
            continue;
        }
        if let Some(pre) = parse_prefix(raw_line) {
            if !pre.quote.is_empty() {
                return None;
            }
            if !pre.marker.is_empty() {
                let cols = indent_columns_cm(&pre.indent);
                if cols < root_indent_cols {
                    return None;
                }
                if cols == root_indent_cols && !same_root_family(&pre) {
                    return None;
                }
                cur_item_indent = cols;
                continue;
            }
        }
        // 非列表行：必须是当前项的合法缩进续行或嵌套子内容。
        let ws_len = raw_line
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        let lead_cols = indent_columns_cm(&raw_line[..ws_len]);
        if lead_cols <= cur_item_indent {
            return None;
        }
    }

    let last_idx = if r.is_empty() {
        first_idx
    } else {
        doc.line_at_offset(r.end.saturating_sub(1))
    };
    let tail_strip_end = if last_idx > first_idx
        && let Some(last) = doc.lines.get(last_idx)
        && r.end <= last.start + last.body_byte
    {
        (last.start + last.body_byte).min(last.end)
    } else {
        r.end
    };

    let at_item_body_start = first_idx == o_idx && r.start <= owner.start + owner.body_byte;
    let owner_marker_cols = owner.content_col.saturating_sub(owner.indent_cols);
    let mut cur_ord_num = owner.ordered_num.unwrap_or(1);
    let mut cur_root_pasted_content_col = indent_columns_cm_from(root_indent_cols, &first_pre.marker);
    let mut out = String::with_capacity(clean.len() + pasted_lines.len() * 8);

    for (i, raw_line) in pasted_lines.iter().enumerate() {
        if raw_line.trim().is_empty() {
            if i > 0 {
                out.push_str(nl);
                out.push_str(&quote_sep);
            }
            continue;
        }
        if let Some(pre) = parse_prefix(raw_line)
            && !pre.marker.is_empty()
        {
            let rel_indent = indent_columns_cm(&pre.indent).saturating_sub(root_indent_cols);
            let body = &raw_line[pre.content..];
            if rel_indent == 0 {
                cur_root_pasted_content_col =
                    indent_columns_cm_from(root_indent_cols, &pre.marker);
            }
            if i == 0 && at_item_body_start {
                let stripped = if owner.task.is_some() && pre.task.is_some() {
                    &raw_line[pre.body_start()..]
                } else {
                    body
                };
                out.push_str(stripped);
            } else {
                out.push_str(nl);
                let extra_indent = " ".repeat(rel_indent);
                if owner_kind == ListItemKind::Ordered && rel_indent == 0 {
                    cur_ord_num = cur_ord_num.saturating_add(1);
                    let m = crate::format_ol_prefix(cur_ord_num, owner.delimiter, opts.indent);
                    out.push_str(&owner.quote);
                    out.push_str(&owner.indent_str);
                    out.push_str(&m);
                    out.push_str(body);
                } else {
                    out.push_str(&owner.quote);
                    out.push_str(&owner.indent_str);
                    out.push_str(&extra_indent);
                    out.push_str(&pre.marker);
                    out.push_str(body);
                }
            }
            continue;
        }

        // 续行：按目标根项的标记宽度差校准缩进，保证对齐目标列表项正文列。
        let ws_len = raw_line
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        let lead_cols = indent_columns_cm(&raw_line[..ws_len]);
        let rel_from_root_content = lead_cols.saturating_sub(cur_root_pasted_content_col);
        let target_cols = if lead_cols >= cur_root_pasted_content_col {
            owner_marker_cols + rel_from_root_content
        } else {
            lead_cols.saturating_sub(root_indent_cols).max(owner_marker_cols)
        };
        out.push_str(nl);
        out.push_str(&owner.quote);
        out.push_str(&owner.indent_str);
        out.push_str(&" ".repeat(target_cols));
        out.push_str(&raw_line[ws_len..]);
    }

    let caret = r.start + out.len();
    let mut plan = edit(r.start..tail_strip_end, out, caret);
    if owner_kind == ListItemKind::Ordered
        && opts.ol_style == crate::OrderedListStyle::Increment
        && let Some(owner_pre) = parse_prefix(&text[owner.start..owner.end])
    {
        let next_after = cur_ord_num.saturating_add(1);
        let tail_line_end = doc.lines[last_idx].raw_end;
        super::apply_renumber_tail(text, tail_line_end, &owner_pre, next_after, &mut plan);
    }
    Some(plan)
}

/// 规划在任意容器内粘贴 TSV 表格（保留每一行的容器前缀与分隔空行）。
fn try_plan_tsv_paste(
    text: &str,
    sel: Selection,
    md: &Markdown,
    clean: &str,
    nl: &str,
    opts: &EditOptions,
) -> Option<EditPlan> {
    if !sel.range().is_empty() {
        return None;
    }
    let table_md = crate::Table::from_tsv(clean, nl)?;
    let (line_start, line_end, _) = line_bounds(text, sel.head);
    // 光标可能在 CRLF 中间，插入点须停在正文末尾，保留完整换行。
    let at = text.floor_char_boundary(sel.head.min(line_end));
    let prefix = container_prefix_at(text, md, at, opts);
    let line = &text[line_start..line_end];
    let marker_body_start = parse_prefix(line)
        .filter(|p| !p.marker.is_empty())
        .map_or(line_start, |p| line_start + p.body_start());
    let body_start = marker_body_start
        .max(line_start + line_leading_container_len(line, &prefix))
        .min(line_end);
    let before_visible = &text[body_start.min(at)..at];
    let after_visible = &text[at..line_end];

    let blank_above = if line_start == 0 {
        true
    } else {
        let prev_end = text[..line_start - 1]
            .strip_suffix('\r')
            .map_or(line_start - 1, |s| s.len());
        let (prev_ls, _, _) = line_bounds(text, prev_end);
        let prev_line = &text[prev_ls..prev_end];
        prev_line.trim().is_empty()
            || (prefix.quote_depth > 0
                && crate::list::is_pure_quote_blank_line(prev_line)
                && crate::list::quote_depth_of(prev_line) == prefix.quote_depth)
    };

    let sep_blank = &prefix.blank_prefix;
    let lead = if !before_visible.trim().is_empty() {
        format!("{nl}{sep_blank}{nl}{}", prefix.line_prefix)
    } else if !blank_above {
        format!("{sep_blank}{nl}{}", prefix.line_prefix)
    } else {
        String::new()
    };
    let tail = if after_visible.trim().is_empty() {
        String::new()
    } else {
        format!("{nl}{sep_blank}{nl}{}", prefix.line_prefix)
    };
    let prefixed_table = if prefix.is_empty() {
        table_md
    } else {
        prefix.apply_after_first_line(&table_md, nl)
    };
    let replacement = format!("{lead}{prefixed_table}{tail}");
    let caret = at + lead.len() + prefixed_table.len();
    Some(edit(at..at, replacement, caret))
}

fn line_leading_container_len(line: &str, prefix: &ContainerPrefix) -> usize {
    if prefix.is_empty() {
        return 0;
    }
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut col = 0;
    let target_col = indent_columns_cm(&prefix.line_prefix);
    while i < bytes.len() && col < target_col {
        match bytes[i] {
            b' ' => {
                i += 1;
                col += 1;
            }
            b'\t' => {
                i += 1;
                col += 4 - (col % 4);
            }
            b'>' => {
                i += 1;
                col += 1;
                if bytes.get(i) == Some(&b' ') {
                    i += 1;
                    col += 1;
                }
            }
            _ => break,
        }
    }
    i
}

/// 解析缩进代码块续行前缀（容器前缀 + 4 列代码缩进），优先沿用块内非空行实际隐藏标记，
/// 避免光标位于空引用行（`>`）时误缩前缀，并避免 `-     code` 被 `parse_prefix` 误算为 5 列标记。
pub(crate) fn indented_code_continuation_prefix(
    text: &str,
    md: &Markdown,
    cb: &CodeBlock,
    cur_ls: usize,
    cur_le: usize,
    cur_body_start: usize,
    opts: &EditOptions,
) -> String {
    if cur_body_start > cur_ls && cur_body_start < cur_le {
        return text[cur_ls..cur_body_start].to_owned();
    }
    let mut pos = cb.range.start;
    while pos < cb.range.end {
        let (ls, le, raw_end) = line_bounds(text, pos);
        let body = md.code_line_content_start(cb, ls, le);
        if body > ls && body < le {
            return text[ls..body].to_owned();
        }
        if raw_end >= text.len() {
            break;
        }
        pos = raw_end + 1;
    }
    let (open_ls, _, _) = line_bounds(text, cb.range.start);
    let open_prefix = &text[open_ls..cb.range.start];
    if !open_prefix.is_empty() && open_prefix.bytes().all(|b| matches!(b, b' ' | b'\t')) {
        return open_prefix.to_owned();
    }
    // 单行嵌套缩进代码块（如 `-     code`、`>     code`）：直接按 CommonMark 续行宽度生成。
    let cont = prefix_slice_to_continuation(open_prefix);
    if !cont.is_empty() && (cont.quote_depth > 0 || cont.in_list) {
        return cont.line_prefix;
    }
    let base_prefix = container_prefix_at(text, md, cb.range.start, opts);
    format!("{}    ", base_prefix.line_prefix)
}

/// 从缩进代码前缀切片末尾剥离 4 列（或 1 个 Tab）语法缩进，得到外层容器开行前缀。
fn strip_trailing_code_indent(prefix: &str) -> &str {
    let bytes = prefix.as_bytes();
    let mut end = bytes.len();
    let mut removed_cols = 0usize;
    while end > 0 && removed_cols < 4 {
        match bytes[end - 1] {
            b' ' => {
                end -= 1;
                removed_cols += 1;
            }
            b'\t' => {
                if removed_cols == 0 {
                    end -= 1;
                }
                break;
            }
            _ => break,
        }
    }
    &prefix[..end]
}

/// 将前导 4 空格/Tab 的缩进代码块（含引用/列表/混合嵌套）原子转换为指定语言的围栏代码块，
/// 自动避让正文内已有的同长反引号围栏并保留外层容器前缀与代码字面缩进。
pub fn plan_convert_indented_code_to_fenced(
    text: &str,
    md: &Markdown,
    block_start: usize,
    language: &str,
    opts: EditOptions,
) -> Option<EditPlan> {
    let lang = language.split_whitespace().next().unwrap_or("");
    if lang.is_empty() || lang == "plain" {
        return None;
    }
    let cb = md
        .code_blocks
        .iter()
        .find(|b| !b.fenced && b.range.start == block_start)
        .or_else(|| md.code_block_at(block_start).filter(|b| !b.fenced))?;

    let nl = effective_newline(text, opts.default_line_ending);
    let (open_ls, open_le, _) = line_bounds(text, cb.range.start);
    let first_body_start = md.code_line_content_start(cb, open_ls, open_le);
    let open_code_prefix = if cb.range.start > open_ls {
        &text[open_ls..cb.range.start]
    } else if first_body_start > open_ls && first_body_start <= open_le {
        &text[open_ls..first_body_start]
    } else {
        indented_code_continuation_prefix_slice(text, md, cb, &opts)
    };
    let open_outer = strip_trailing_code_indent(open_code_prefix);
    let outer_cont = prefix_slice_to_continuation(open_outer);

    let replace_end = {
        let mut end = cb.range.end.min(text.len());
        while end > cb.range.start && matches!(text.as_bytes()[end - 1], b'\n' | b'\r') {
            end -= 1;
        }
        end
    };
    if replace_end < open_ls {
        return None;
    }

    let mut body_lines: Vec<String> = Vec::new();
    let mut pos = open_ls;
    while pos <= replace_end {
        let (ls, le, raw_end) = line_bounds(text, pos);
        let clamped_le = le.min(replace_end);
        let content_start = if ls == open_ls && cb.range.start > open_ls {
            cb.range.start.min(clamped_le)
        } else {
            md.code_line_content_start(cb, ls, le).min(clamped_le)
        };
        body_lines.push(text[content_start..clamped_le].to_owned());
        if raw_end >= replace_end || raw_end >= text.len() {
            break;
        }
        pos = raw_end + 1;
    }

    let joined_visible = body_lines.join("\n");
    let fence_len = required_upgraded_fence_len(&joined_visible, b'`', 3).unwrap_or(3);
    let fence: String = std::iter::repeat_n('`', fence_len).collect();

    let mut out = String::with_capacity(replace_end - open_ls + fence_len * 2 + lang.len() + 32);
    out.push_str(open_outer);
    out.push_str(&fence);
    out.push_str(lang);
    out.push_str(nl);
    let caret = open_ls + out.len() + outer_cont.line_prefix.len();
    for (i, line) in body_lines.iter().enumerate() {
        if i > 0 {
            out.push_str(nl);
        }
        if line.trim().is_empty() {
            out.push_str(&outer_cont.blank_prefix);
        } else {
            out.push_str(&outer_cont.line_prefix);
            out.push_str(line);
        }
    }
    out.push_str(nl);
    out.push_str(&outer_cont.line_prefix);
    out.push_str(&fence);

    Some(edit(open_ls..replace_end, out, caret))
}

fn indented_code_continuation_prefix_slice<'a>(
    text: &'a str,
    md: &Markdown,
    cb: &CodeBlock,
    _opts: &EditOptions,
) -> &'a str {
    let mut pos = cb.range.start;
    while pos < cb.range.end {
        let (ls, le, raw_end) = line_bounds(text, pos);
        let body = md.code_line_content_start(cb, ls, le);
        if body > ls && body < le {
            return &text[ls..body];
        }
        if raw_end >= text.len() {
            break;
        }
        pos = raw_end + 1;
    }
    "    "
}

/// 统一上下文感知粘贴入口（供 `clipboard_paste`、`paste_from_toolbar(plain)`、多行 IME 上屏与片段插入共用）。
pub fn plan_paste_with_context(
    text: &str,
    sel: Selection,
    md: &Markdown,
    pasted: &str,
    mode: PasteMode,
    opts: EditOptions,
) -> EditPlan {
    let nl = effective_newline(text, opts.default_line_ending);
    let trim_edges = mode != PasteMode::PrefixedSnippet;
    let clean = sanitize_clipboard_text(pasted, trim_edges);
    if clean.is_empty() {
        if !pasted.is_empty() && sel.range().is_empty() && pasted.chars().all(|c| matches!(c, '\r' | '\n')) {
            return noop(sel);
        }
        return replace(sel.range(), "");
    }

    let r = sel.range();
    let is_full_doc = r.start == 0 && r.end == text.len() && !r.is_empty();
    let probe = text.floor_char_boundary(r.start.min(text.len()));
    let single_block_probe_end = prev_char_boundary(text, r.end);

    // 1. 围栏/缩进代码块（含 Mermaid、```math）。
    let indented_on_same_line = (!is_full_doc).then(|| {
        let (ls, le, _) = line_bounds(text, probe);
        md.code_blocks.iter().find(|cb| {
            !cb.fenced
                && ls <= probe
                && probe < cb.range.start
                && cb.range.start <= le
                && text[probe..cb.range.start]
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t'))
                && (r.is_empty() || r.end <= cb.range.end)
        })
    }).flatten();
    if !is_full_doc
        && let Some(cb) = md
            .code_block_at(probe)
            .or_else(|| probe.checked_sub(1).and_then(|p| md.code_block_at(p)))
            .or(indented_on_same_line)
        && (r.is_empty() || (cb.range.start <= r.start.max(cb.range.start) && r.end <= cb.range.end && (r.start >= cb.range.start || indented_on_same_line.is_some())))
    {
        if cb.fenced {
            return plan_fenced_code_paste(text, sel, md, cb, &clean, nl, &opts);
        }
        // 缩进代码块：继承容器前缀 + 4 列语法缩进（优先沿用当前/块内非空行实际隐藏前缀，兼容 Tab 与 `-     `）。
        let (ls, le, _) = line_bounds(text, probe);
        let body_start = if indented_on_same_line.is_some() {
            cb.range.start
        } else {
            md.code_line_content_start(cb, ls, le)
        };
        let clamped_sel = clamp_selection_out_of_prefix(text, md, sel, body_start);
        let line_prefix = indented_code_continuation_prefix(text, md, cb, ls, le, body_start, &opts);
        let indent_prefix = ContainerPrefix {
            blank_prefix: blank_prefix_from_line_prefix(&line_prefix),
            quote_depth: line_prefix.bytes().filter(|&b| b == b'>').count(),
            in_list: md.item_depth(cb.range.start) > 0,
            line_prefix,
        };
        let prefixed = indent_prefix.apply_after_first_line(&clean, nl);
        // 若光标位于缩进代码块内部的纯空行/空引用行（如 `>` 或 ``），补齐缺失的容器 + 4 列代码前缀，避免首行脱落。
        if clamped_sel.range().is_empty()
            && body_start == le
            && indent_columns_cm(&text[ls..le]) < indent_columns_cm(&indent_prefix.line_prefix)
        {
            let full = format!("{}{prefixed}", indent_prefix.line_prefix);
            let caret = ls + full.len();
            return edit(ls..le, full, caret);
        }
        return replace(clamped_sel.range(), &prefixed);
    }

    // 2. 块级公式（`$$...$$` / `\[...\]`）。
    if !is_full_doc
        && let Some(math) = md
            .math
            .iter()
            .find(|m| m.kind == MathKind::Display && m.range.start <= probe && probe <= m.range.end)
        && (r.is_empty() || (math.range.start <= r.start && r.end <= math.range.end))
    {
        let body = display_math_body_range(text, math);
        let (open_ls, _, _) = line_bounds(text, math.open.start);
        let open_prefix = &text[open_ls..math.open.start];
        let is_empty_closed =
            line_count_at(text, math.close.start) == line_count_at(text, math.open.start) + 1;
        let prefix = if math.has_display_container(open_prefix) {
            let (first_ls, first_le, _) = line_bounds(text, math.content.start);
            literal_block_container_prefix(text, md, math.open.start, first_ls, first_le, &opts)
        } else {
            ContainerPrefix::default()
        };
        if is_empty_closed {
            let close_ls = line_bounds(text, math.close.start).0;
            let insert_end = math.close.start.max(close_ls);
            let close_prefix = &text[close_ls..insert_end];
            let mut full = prefix.line_prefix.clone();
            full.push_str(&prefix.apply_after_first_line(&clean, nl));
            let caret_len = full.len();
            if !full.ends_with('\n') {
                full.push_str(nl);
            }
            full.push_str(close_prefix);
            return edit(close_ls..insert_end, full, close_ls + caret_len);
        }
        let clamped_start = r.start.clamp(body.start, body.end);
        let clamped_end = r.end.clamp(clamped_start, body.end);
        let (ls, le, _) = line_bounds(text, clamped_start);
        let line_body_start = ls + math.display_body_prefix_len(open_prefix, &text[ls..le]);
        let clamped_sel = clamp_selection_out_of_prefix(
            text,
            md,
            Selection {
                anchor: clamped_start,
                head: clamped_end,
            },
            line_body_start,
        );
        let prefixed = prefix.apply_after_first_line(&clean, nl);
        return replace(clamped_sel.range(), &prefixed);
    }

    // 3. YAML Front Matter。
    if !is_full_doc
        && let Some(fm) = md.front_matter.as_ref()
        && fm.start <= probe
        && probe <= fm.end
        && (r.is_empty() || r.end <= fm.end)
    {
        if let Some(body) = md.front_matter_body()
            && body.is_empty()
            && r.is_empty()
        {
            let (ls, _, _) = line_bounds(text, r.start);
            if line_count_at(text, r.start) > 0 && md.front_matter_fence(ls) {
                let normalized = clean.replace('\n', nl);
                let caret = r.start + normalized.len();
                let mut repl = normalized;
                if !repl.ends_with('\n') {
                    repl.push_str(nl);
                }
                return edit(r, repl, caret);
            }
        }
        return replace(r, &clean.replace('\n', nl));
    }

    // 4. HTML 块（跳过折叠 `<details>` 可写正文外层，仅对原始 HTML 块补容器前缀）。
    if !is_full_doc
        && let Some(html) = md.html_block_at(probe)
        && (r.is_empty() || (html.range.start <= r.start && r.end <= html.range.end))
    {
        let (open_ls, _, _) = line_bounds(text, html.range.start);
        let (ls, le, _) = line_bounds(text, probe);
        let qd = md.quote_depth(html.range.start);
        let open_prefix = &text[open_ls..html.range.start];
        let open_col = indent_columns_cm(open_prefix);
        let line_body_start = ls
            + crate::markdown::parse::nested_code_line_prefix_len(&text[ls..le], qd, open_col);
        let clamped_sel = clamp_selection_out_of_prefix(text, md, sel, line_body_start);
        let prefix = literal_block_container_prefix(text, md, html.range.start, ls, le, &opts);
        let prefixed = prefix.apply_after_first_line(&clean, nl);
        return replace(clamped_sel.range(), &prefixed);
    }

    // 5. 行内代码 / 行内公式 / 链接引用定义：换行折叠为空格，禁用 URL 自动建链与 TSV。
    let same_line_single_end = r.is_empty() || single_block_probe_end == r.start || line_bounds(text, r.start).0 == line_bounds(text, single_block_probe_end).0;
    if same_line_single_end
        && (is_in_inline_code_or_math(text, md, probe) || is_in_link_def(text, md, probe))
    {
        let flattened = clean.split('\n').collect::<Vec<_>>().join(" ");
        return replace(r, &flattened);
    }

    // 6. 非空选区覆写：URL 自动建链（仅散文）优先；其余交由结构感知 `plan_selection_erase`（内部已补齐多行前缀）。
    if !r.is_empty() {
        if mode == PasteMode::Rich
            && is_url_paste_allowed(text, md, sel)
            && is_autolink_url(&clean)
        {
            return plan_paste(text, sel, &clean);
        }
        if let Some(plan) =
            super::plan_selection_erase(text, sel, md, opts.clone(), &clean)
        {
            return plan;
        }
        let prefix = container_prefix_at(text, md, r.start, &opts);
        let prefixed = prefix.apply_after_first_line(&clean, nl);
        return replace(r, &prefixed);
    }

    // 7. 光标位于隐藏前缀内时先钳制到可见正文起点（排除纯引用/空列表项本身合法光标位置）。
    let (ls, le, raw_end) = line_bounds(text, r.start);
    let line = &text[ls..le];
    let live_body = md.live_content_start(ls, line);
    let sel = if r.start < live_body {
        Selection::caret(live_body)
    } else {
        sel
    };

    // 8. GFM Alert 标题行（如 `> [!NOTE]`）：保住标签不破坏，换行后补 `> `。
    if let Some(_alert) = md.alert_on_line(ls, raw_end) {
        let q_prefix = container_prefix_at(text, md, r.start, &opts);
        if let Some(tag_pos) = line.find(']') {
            let tag_end = ls + tag_pos + 1;
            if sel.head >= tag_end && clean.contains('\n') {
                let body = q_prefix.apply_all_lines(&clean, nl);
                let repl = format!("{nl}{body}");
                return replace(sel.range(), &repl);
            }
            if sel.head < tag_end {
                let flattened = clean.split('\n').collect::<Vec<_>>().join(" ");
                return replace(sel.range(), &flattened);
            }
        }
    }

    // 9. 脚注定义（`[^1]: ...`）：后续行补外层容器前缀 + 4 空格续行缩进。
    if md
        .blocks_at_line(line_count_at(text, ls))
        .any(|b| b.kind == BlockKind::FootnoteDef)
        && clean.contains('\n')
    {
        let prefix = container_prefix_at(text, md, r.start, &opts);
        let prefixed = prefix.apply_after_first_line(&clean, nl);
        return replace(sel.range(), &prefixed);
    }

    // 10. ATX 标题行（含引用/列表内标题）：保留首行在标题内，后续行补外层容器前缀（不复制 `# `）。
    if md.heading_prefix_range(ls, line).is_some() && clean.contains('\n') {
        let prefix = container_prefix_at(text, md, r.start, &opts);
        let prefixed = prefix.apply_after_first_line(&clean, nl);
        return replace(sel.range(), &prefixed);
    }

    // 11. 富粘贴：TSV 自动转表（带容器前缀）。
    if mode == PasteMode::Rich
        && !super::is_in_literal_or_hr(text, md, sel.head)
        && let Some(plan) = try_plan_tsv_paste(text, sel, md, &clean, nl, &opts)
    {
        return plan;
    }

    // 12. 富粘贴：列表项内粘贴同族多行列表（含续行与嵌套子项）。
    if mode == PasteMode::Rich
        && let Some(plan) = try_plan_compatible_list_paste(text, sel, &clean, nl, &opts)
    {
        return plan;
    }

    // 13. 常规正文 / 容器内多行粘贴：按权威容器链补齐后续行前缀，并视空段规则补分隔空行。
    let prefix = container_prefix_at(text, md, sel.head, &opts);
    let prefixed = prefix.apply_after_first_line(&clean, nl);
    let mut plan = replace(sel.range(), &prefixed);
    if mode != PasteMode::PrefixedSnippet
        && !clean.trim().is_empty()
        && !plan.replacement.ends_with(['\r', '\n'])
        && let Some(sep) = empty_paragraph_trailing_separator(text, sel.head, Some(md), opts)
    {
        plan.replacement.push_str(&sep);
    }
    plan
}

/// 供 `inline.rs::plan_paste_in_prose_with` 复用（无外部 `Markdown` 引用时自动轻量解析）。
pub(super) fn plan_paste_in_prose_compat(
    text: &str,
    sel: Selection,
    pasted: &str,
    in_prose: bool,
    opts: EditOptions,
) -> EditPlan {
    if !in_prose {
        return plan_paste(text, sel, pasted);
    }
    let md = Markdown::parse_live(text, crate::MarkdownOptions::all(), None);
    plan_paste_with_context(text, sel, &md, pasted, PasteMode::Rich, opts)
}
