//! 识别 Typora 1.14.9 的数学定界符（`$...$`、`$$...$$`、`\(...\)`、`\[...\]`），
//! 为常规 Markdown 解析隔离 TeX，并构建文档级公式编号、`\label` 注册表与顶层宏索引。

use std::{borrow::Cow, collections::HashMap};

use pulldown_cmark::{Event, Options, Parser, Tag};

use super::{
    CodeBlock, MacroDefSpan, MathAutoNumbering, MathBlockEntry, MathDelimiter, MathDocIndex,
    MathKind, MathLabelEntry, MathSpan, Span, scanners::merge_spans,
};

/// 数学定界符解析开关（独立控制 `$...$`、`\(...\)`/`\[...\]` 及旧版行内兼容规则）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MathParseOptions {
    pub inline_math: bool,
    pub latex_delimiters: bool,
    pub legacy_inline_math: bool,
}

impl From<super::MarkdownOptions> for MathParseOptions {
    fn from(o: super::MarkdownOptions) -> Self {
        Self {
            inline_math: o.inline_math,
            latex_delimiters: o.latex_delimiters,
            legacy_inline_math: o.legacy_inline_math,
        }
    }
}

/// 掩码保持 UTF-8 字节偏移和行号。块公式充当空行，行内公式充当普通文本。
/// `guard_line` 为相对 `source` 的行号，若指定则跳过该行的 `$$` / `\[` 围栏配对，防止编辑期劫持下文公式。
pub(super) fn prepare<'a>(
    source: &'a str,
    offset: usize,
    options: Options,
    math_opts: MathParseOptions,
    guard_line: Option<usize>,
) -> (Cow<'a, str>, Vec<MathSpan>) {
    let has_display_candidate =
        source.contains("$$") || (math_opts.latex_delimiters && source.contains("\\["));
    let has_inline_candidate = (math_opts.inline_math && source.contains('$'))
        || (math_opts.latex_delimiters && source.contains("\\("));
    if !has_display_candidate && !has_inline_candidate {
        return (Cow::Borrowed(source), Vec::new());
    }

    let parser = Parser::new_ext(source, options);
    let mut excluded: Vec<Span> = parser
        .reference_definitions()
        .iter()
        .map(|(_, def)| def.span.clone())
        .collect();
    let mut table_ranges = Vec::new();
    let mut inner_excluded = Vec::new();
    let mut containers = Vec::new();
    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(Tag::Table(_)) => {
                // 保留整表排除以防止 `$a | b$` 跨单元格吞掉管道符；单元格内公式随后按 cell_spans 独立扫描。
                table_ranges.push(range.clone());
                excluded.push(range);
            }
            Event::Code(_) | Event::Html(_) | Event::InlineHtml(_) => {
                inner_excluded.push(range.clone());
                excluded.push(range);
            }
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Image { .. }) => {
                excluded.push(range);
            }
            Event::Start(Tag::Item | Tag::BlockQuote(_)) => containers.push(range),
            _ => {}
        }
    }
    let excluded = merge_spans(excluded);
    let inner_excluded = merge_spans(inner_excluded);
    let excluded_at = |pos| {
        let i = excluded.partition_point(|span| span.end <= pos);
        excluded.get(i).is_some_and(|span| span.start <= pos)
    };
    let mut lines = Vec::new();
    let mut start = 0;
    for line in source.split_inclusive('\n') {
        lines.push((start, line));
        start += line.len();
    }

    // 将定界符按列表项或引用归组，防止借用其他容器的闭合围栏。
    let mut dollar_lines = Vec::new();
    let mut bracket_lines = Vec::new();
    let mut containers = containers.into_iter().peekable();
    let mut active_containers: Vec<Span> = Vec::new();
    for (index, &(start, line)) in lines.iter().enumerate() {
        let body = line.trim_end_matches([' ', '\t', '\r', '\n']);
        if guard_line == Some(index)
            || !(body.ends_with("$$")
                || (math_opts.latex_delimiters
                    && (body.ends_with("\\[") || body.ends_with("\\]"))))
        {
            continue;
        }
        let mut prefix = 0usize;
        while let Some(pre) = crate::list::parse_prefix(&body[prefix..]) {
            if pre.content == 0 {
                break;
            }
            prefix += pre.content;
            if pre.marker.is_empty() {
                break;
            }
        }
        if prefix == 0 {
            prefix = body.bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
        }
        let fence = &body[prefix..];
        if !matches!(fence, "$$" | "\\[" | "\\]") || excluded_at(start + prefix) {
            continue;
        }
        let delimiter = start + prefix..start + prefix + 2;
        while active_containers.last().is_some_and(|range| range.end <= delimiter.start) {
            active_containers.pop();
        }
        while containers.peek().is_some_and(|range| range.start <= delimiter.start) {
            let range = containers.next().unwrap();
            if range.end > delimiter.start {
                active_containers.push(range);
            }
        }
        // 没有容器前缀的正文行可能被 CommonMark 当作懒续行，独占该行的围栏仍属于顶层。
        let owner = active_containers
            .last()
            .filter(|_| prefix > 0)
            .map(|range| range.start);
        if owner.is_none() && (prefix > 3 || !body[..prefix].bytes().all(|b| b == b' ')) {
            continue;
        }
        match fence {
            "$$" => dollar_lines.push((index, delimiter, owner)),
            "\\[" | "\\]" if math_opts.latex_delimiters => {
                bracket_lines.push((index, delimiter, owner, fence == "\\["));
            }
            _ => {}
        }
    }
    let mut display_pairs = HashMap::new();
    let mut next_dollar = HashMap::new();
    for (index, open, owner) in dollar_lines.into_iter().rev() {
        if let Some((close_line, close)) = next_dollar.insert(owner, (index, open.clone())) {
            display_pairs.insert(index, (close_line, open, close, owner, MathDelimiter::DoubleDollar));
        }
    }
    let mut next_bracket_close: HashMap<Option<usize>, (usize, Span)> = HashMap::new();
    for (index, fence, owner, opening) in bracket_lines.into_iter().rev() {
        if opening {
            if let Some((close_line, close)) = next_bracket_close.get(&owner) {
                display_pairs.insert(index, (*close_line, fence, close.clone(), owner, MathDelimiter::Bracket));
            }
        } else {
            next_bracket_close.insert(owner, (index, fence));
        }
    }

    let mut math = Vec::new();
    let mut line_index = 0;
    while let Some(&(start, line)) = lines.get(line_index) {
        if guard_line == Some(line_index) {
            line_index += 1;
            continue;
        }
        if let Some((close_line, open, close, owner, delimiter)) = display_pairs.remove(&line_index) {
            line_index = close_line;
            let end =
                lines[line_index].0 + lines[line_index].1.trim_end_matches(['\r', '\n']).len();
            math.push(MathSpan {
                range: if owner.is_some() { open.start } else { start }..end,
                content: start + line.len()..lines[line_index].0,
                open,
                close,
                kind: MathKind::Display,
                delimiter,
            });
        } else if math_opts.latex_delimiters
            && let Some(formula) = scan_single_line_bracket(line, start, &excluded)
        {
            math.push(formula);
        } else if (math_opts.inline_math && line.contains('$'))
            || (math_opts.latex_delimiters && line.contains("\\("))
        {
            scan_inline(line, start, &excluded, math_opts, &mut math);
        }
        line_index += 1;
    }

    if (math_opts.inline_math || math_opts.latex_delimiters) && !table_ranges.is_empty() {
        for table_range in table_ranges {
            let Some(table_src) = source.get(table_range.clone()) else {
                continue;
            };
            if !(math_opts.inline_math && table_src.contains('$'))
                && !(math_opts.latex_delimiters && table_src.contains("\\("))
            {
                continue;
            }
            for row in crate::Table::cell_spans_with(table_src, math_opts.inline_math) {
                for rel in row {
                    let abs_start = table_range.start + rel.start;
                    let abs_end = table_range.start + rel.end;
                    let Some(cell_src) = source.get(abs_start..abs_end) else {
                        continue;
                    };
                    if !cell_src.contains('\n')
                        && ((math_opts.inline_math && cell_src.contains('$'))
                            || (math_opts.latex_delimiters && cell_src.contains("\\(")))
                    {
                        scan_inline(cell_src, abs_start, &inner_excluded, math_opts, &mut math);
                    }
                }
            }
        }
        math.sort_by_key(|formula| formula.range.start);
    }

    if math.is_empty() {
        return (Cow::Borrowed(source), math);
    }
    let mut masked = source.as_bytes().to_vec();
    for formula in &mut math {
        let prefix = if formula.kind == MathKind::Display && formula.range.start == formula.open.start {
            let start = source[..formula.open.start].rfind('\n').map_or(0, |pos| pos + 1);
            &source[start..formula.open.start]
        } else {
            ""
        };
        if formula.has_display_container(prefix) {
            // 留下容器前缀与一个正文占位字节，使 Markdown 保留原列表项和引用的边界。
            let mut pos = formula.open.start;
            for line in source[formula.range.clone()].split_inclusive('\n') {
                let body = line.trim_end_matches(['\r', '\n']);
                let lead = if pos == formula.open.start {
                    0
                } else {
                    formula.display_body_prefix_len(prefix, body)
                };
                if lead < body.len() {
                    // 全填占位字母，避免末尾空格被误判为行尾硬换行空白标记而隐藏公式源码。
                    masked[pos + lead..pos + body.len()].fill(b'x');
                }
                pos += line.len();
            }
        } else {
            for byte in &mut masked[formula.range.clone()] {
                if !matches!(*byte, b'\r' | b'\n') {
                    *byte = match formula.kind {
                        MathKind::Inline => b'x',
                        MathKind::Display => b' ',
                    };
                }
            }
        }
        for span in [
            &mut formula.range,
            &mut formula.content,
            &mut formula.open,
            &mut formula.close,
        ] {
            span.start += offset;
            span.end += offset;
        }
    }
    (
        Cow::Owned(String::from_utf8(masked).expect("公式掩码必须保留 UTF-8")),
        math,
    )
}

fn preceding_backslashes(s: &str, pos: usize) -> usize {
    s[..pos]
        .bytes()
        .rev()
        .take_while(|&byte| byte == b'\\')
        .count()
}

fn is_excluded(excluded: &[Span], token: &Span) -> bool {
    let idx = excluded.partition_point(|span| span.end <= token.start);
    excluded
        .get(idx)
        .is_some_and(|span| span.start < token.end)
}

fn has_excluded_between(excluded: &[Span], start: usize, end: usize) -> bool {
    let idx = excluded.partition_point(|span| span.end <= start);
    excluded.get(idx).is_some_and(|span| span.start < end)
}

fn find_closing_dollar(
    line: &str,
    start: usize,
    from: usize,
    width: usize,
    excluded: &[Span],
    legacy: bool,
) -> Option<Span> {
    let mut cursor = from;
    while let Some(rel) = line[cursor..].find('$') {
        let left = cursor + rel;
        let close_width = line[left..]
            .bytes()
            .take_while(|byte| *byte == b'$')
            .count();
        cursor = left + close_width;
        if close_width > 2 || !preceding_backslashes(line, left).is_multiple_of(2) {
            continue;
        }
        let token = start + left..start + cursor;
        if is_excluded(excluded, &token) || has_excluded_between(excluded, start + from, token.start)
        {
            return None;
        }
        if close_width != width {
            continue;
        }
        let valid_close = if legacy {
            from < left
        } else {
            from < left
                && line[..left]
                    .chars()
                    .next_back()
                    .is_some_and(|ch| !ch.is_whitespace())
                && (width == 2 || !line.as_bytes().get(cursor).is_some_and(u8::is_ascii_digit))
        };
        if valid_close {
            return Some(token);
        }
        // 未转义的同宽度 `$` 不能合法出现在公式内部，终止前瞻以便外层将其作为新起点重试。
        return None;
    }
    None
}

/// 仅当方括号公式占据整条物理行时，才复用圆括号公式的行内扫描。
fn scan_single_line_bracket(line: &str, start: usize, excluded: &[Span]) -> Option<MathSpan> {
    let line = line.trim_end_matches([' ', '\t', '\r', '\n']);
    let left = line.bytes().take_while(|byte| *byte == b' ').count();
    if left > 3 || !line[left..].starts_with("\\[") || !line.ends_with("\\]") {
        return None;
    }
    let formula = scan_latex_inline(line, start, left, excluded)?;
    (formula.range.end == start + line.len()).then_some(formula)
}

/// 两种 LaTeX 行内定界符共用转义、排除区间和正文边界规则。
fn scan_latex_inline(line: &str, start: usize, left: usize, excluded: &[Span]) -> Option<MathSpan> {
    let from = left + 2;
    let (ending, delimiter) = match line.get(left..from)? {
        "\\(" => ("\\)", MathDelimiter::Paren),
        "\\[" => ("\\]", MathDelimiter::Bracket),
        _ => return None,
    };
    let open = start + left..start + from;
    if !preceding_backslashes(line, left).is_multiple_of(2) || is_excluded(excluded, &open) {
        return None;
    }
    let mut cursor = from;
    while let Some(rel) = line[cursor..].find(ending) {
        let left = cursor + rel;
        cursor = left + 2;
        if !preceding_backslashes(line, left).is_multiple_of(2) {
            continue;
        }
        let token = start + left..start + cursor;
        if is_excluded(excluded, &token) || has_excluded_between(excluded, start + from, token.start)
        {
            return None;
        }
        if from < left {
            return Some(MathSpan {
                range: open.start..token.end,
                content: open.end..token.start,
                open,
                close: token,
                kind: MathKind::Inline,
                delimiter,
            });
        }
        return None;
    }
    None
}

fn scan_inline(
    line: &str,
    start: usize,
    excluded: &[Span],
    math_opts: MathParseOptions,
    math: &mut Vec<MathSpan>,
) {
    let mut cursor = 0;
    while cursor < line.len() {
        let next_dollar = if math_opts.inline_math {
            line[cursor..].find('$').map(|i| cursor + i)
        } else {
            None
        };
        let next_paren = if math_opts.latex_delimiters {
            line[cursor..].find("\\(").map(|i| cursor + i)
        } else {
            None
        };
        let (left, is_paren) = match (next_dollar, next_paren) {
            (Some(d), Some(p)) => {
                if d <= p {
                    (d, false)
                } else {
                    (p, true)
                }
            }
            (Some(d), None) => (d, false),
            (None, Some(p)) => (p, true),
            (None, None) => break,
        };

        if is_paren {
            if let Some(formula) = scan_latex_inline(line, start, left, excluded) {
                cursor = formula.range.end - start;
                math.push(formula);
            } else {
                cursor = left + 2;
            }
            continue;
        }

        let width = line[left..]
            .bytes()
            .take_while(|byte| *byte == b'$')
            .count();
        let after = left + width;
        if width > 2 || !preceding_backslashes(line, left).is_multiple_of(2) {
            cursor = after;
            continue;
        }
        let open = start + left..start + after;
        let open_ws_invalid = !math_opts.legacy_inline_math
            && !line[after..]
                .chars()
                .next()
                .is_some_and(|ch| !ch.is_whitespace());
        if is_excluded(excluded, &open) || open_ws_invalid {
            cursor = after;
            continue;
        }
        if let Some(close) =
            find_closing_dollar(line, start, after, width, excluded, math_opts.legacy_inline_math)
        {
            math.push(MathSpan {
                range: open.start..close.end,
                content: open.end..close.start,
                open,
                close: close.clone(),
                kind: MathKind::Inline,
                delimiter: if width == 1 {
                    MathDelimiter::Dollar
                } else {
                    MathDelimiter::DoubleDollar
                },
            });
            cursor = close.end - start;
        } else {
            cursor = after;
        }
    }
}

// ── 文档级公式编号、`\label` 注册表与顶层宏索引构建 ────────────────────────────

const SINGLE_AMS_ENVS: &[&str] = &["equation", "multline"];
const MULTI_ROW_AMS_ENVS: &[&str] = &["align", "gather", "flalign", "alignat", "eqnarray"];
const UNNUMBERED_AMS_ENVS: &[&str] = &[
    "equation*",
    "multline*",
    "align*",
    "gather*",
    "flalign*",
    "alignat*",
    "eqnarray*",
];

/// 为解析完成的文档构建 `MathDocIndex`（统一按文档顺序遍历块公式与行内公式）。
pub(super) fn build_doc_index(
    text: &str,
    math: &[MathSpan],
    code_blocks: &[CodeBlock],
    auto_numbering: MathAutoNumbering,
    code_block_math: bool,
) -> MathDocIndex {
    // 1. 收集全部块级公式（`$$`、`\[...\]`、` ```math `）并按文档起点排序。
    let mut blocks: Vec<MathBlockEntry> = math
        .iter()
        .filter(|m| m.kind == MathKind::Display)
        .map(|m| MathBlockEntry {
            start: m.range.start,
            end: m.range.end,
            content: m.content.clone(),
            delimiter: m.delimiter,
            eq_seed: 0,
            eq_count: 0,
        })
        .collect();
    for block in code_blocks
        .iter()
        .filter(|b| b.is_math_fence_with(code_block_math))
    {
        blocks.push(MathBlockEntry {
            start: block.range.start,
            end: block.range.end,
            content: block.content.clone(),
            delimiter: MathDelimiter::Fence,
            eq_seed: 0,
            eq_count: 0,
        });
    }
    blocks.sort_by_key(|b| b.start);

    let mut labels = Vec::new();
    let mut counter: u32 = 0;

    for entry in &mut blocks {
        entry.eq_seed = counter;
        let tex = text.get(entry.content.clone()).unwrap_or("");
        let index = math.partition_point(|formula| formula.range.start < entry.start);
        let tex = math.get(index)
            .filter(|formula| formula.range.start == entry.start)
            .map_or(Cow::Borrowed(tex), |formula| formula.tex_in(text));
        let stripped = strip_tex_comments(&tex);
        index_block_equations(&stripped, entry.start, auto_numbering, &mut counter, &mut labels);
        entry.eq_count = counter.saturating_sub(entry.eq_seed);
    }

    // 2. 收集全部公式（含块级、行内与 ` ```math `）中的顶层宏定义并按出现位置排序。
    let mut all_sources: Vec<(usize, Span)> = math
        .iter()
        .map(|m| (m.range.start, m.content.clone()))
        .collect();
    for block in code_blocks
        .iter()
        .filter(|b| b.is_math_fence_with(code_block_math))
    {
        all_sources.push((block.range.start, block.content.clone()));
    }
    all_sources.sort_by_key(|(start, _)| *start);

    let mut macro_defs = Vec::new();
    for (block_start, content) in all_sources {
        let Some(tex) = text.get(content.clone()) else {
            continue;
        };
        collect_top_level_macros(tex, content.start, block_start, &mut macro_defs);
    }

    MathDocIndex {
        blocks,
        labels,
        macro_defs,
    }
}

/// 剥离 TeX 中的 `%` 行注释（保留 `\%`），便于编号与 `\label` 扫描。
fn strip_tex_comments(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    let mut in_comment = false;
    let bytes = tex.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_comment {
            if b == b'\n' {
                in_comment = false;
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if b == b'%' && preceding_backslashes(tex, i).is_multiple_of(2) {
            in_comment = true;
            i += 1;
            continue;
        }
        let ch = tex[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 跳过空白并返回从 `pos` 开始的平衡 `{...}` 内容区间（返回 `(inner_span, next_pos)`）。
fn read_braced_arg(s: &str, mut pos: usize) -> Option<(Span, usize)> {
    let bytes = s.as_bytes();
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if bytes.get(pos) != Some(&b'{') {
        return None;
    }
    let inner_start = pos + 1;
    let mut depth = 1usize;
    pos += 1;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\\' {
            pos += 1;
            if pos < bytes.len() {
                let ch = s[pos..].chars().next().unwrap();
                pos += ch.len_utf8();
            }
            continue;
        }
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some((inner_start..pos, pos + 1));
            }
        }
        pos += 1;
    }
    None
}

fn read_bracket_arg(s: &str, mut pos: usize) -> Option<(Span, usize)> {
    let bytes = s.as_bytes();
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if bytes.get(pos) != Some(&b'[') {
        return None;
    }
    let inner_start = pos + 1;
    let mut depth = 1usize;
    let mut brace_depth = 0usize;
    pos += 1;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\\' {
            pos += 1;
            if pos < bytes.len() {
                let ch = s[pos..].chars().next().unwrap();
                pos += ch.len_utf8();
            }
            continue;
        }
        match b {
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b'[' if brace_depth == 0 => depth += 1,
            b']' if brace_depth == 0 => {
                depth -= 1;
                if depth == 0 {
                    return Some((inner_start..pos, pos + 1));
                }
            }
            _ => {}
        }
        pos += 1;
    }
    None
}

fn read_cs_name(s: &str, slash_pos: usize) -> (&str, usize) {
    let bytes = s.as_bytes();
    let start = slash_pos + 1;
    if start >= bytes.len() {
        return ("", start);
    }
    if bytes[start].is_ascii_alphabetic() {
        let mut end = start + 1;
        while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        (&s[start..end], end)
    } else {
        let ch = s[start..].chars().next().unwrap();
        let end = start + ch.len_utf8();
        (&s[start..end], end)
    }
}

struct RowMeta {
    tag: Option<String>,
    nonumber: bool,
    labels: Vec<String>,
}

fn parse_row_meta(segment: &str) -> RowMeta {
    let mut tag = None;
    let mut nonumber = false;
    let mut labels = Vec::new();
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let (name, mut next) = read_cs_name(segment, i);
            match name {
                "tag" => {
                    if bytes.get(next) == Some(&b'*') {
                        next += 1;
                    }
                    if let Some((inner, after)) = read_braced_arg(segment, next) {
                        let value = segment[inner].trim();
                        if !value.is_empty() {
                            tag = Some(value.to_owned());
                        }
                        i = after;
                        continue;
                    }
                }
                "label" => {
                    if let Some((inner, after)) = read_braced_arg(segment, next) {
                        let value = segment[inner].trim();
                        if !value.is_empty() {
                            labels.push(value.to_owned());
                        }
                        i = after;
                        continue;
                    }
                }
                "nonumber" | "notag" => {
                    nonumber = true;
                }
                _ => {}
            }
            i = next;
            continue;
        }
        i += 1;
    }
    RowMeta {
        tag,
        nonumber,
        labels,
    }
}

/// 在多行 AMS 环境体内按顶层 `\\` 拆分行（忽略嵌套 `{...}` 与内层 `\begin...\end` 中的 `\\`）。
fn split_top_level_rows(body: &str) -> Vec<&str> {
    let mut rows = Vec::new();
    let mut row_start = 0usize;
    let mut env_depth = 0usize;
    let mut brace_depth = 0usize;
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            let (name, next) = read_cs_name(body, i);
            match name {
                "begin" => {
                    if let Some((_, after)) = read_braced_arg(body, next) {
                        env_depth += 1;
                        i = after;
                        continue;
                    }
                }
                "end" => {
                    if let Some((_, after)) = read_braced_arg(body, next) {
                        env_depth = env_depth.saturating_sub(1);
                        i = after;
                        continue;
                    }
                }
                "\\" if env_depth == 0 && brace_depth == 0 => {
                    rows.push(&body[row_start..i]);
                    let mut after = next;
                    if bytes.get(after) == Some(&b'*') {
                        after += 1;
                    }
                    if let Some((_, opt_end)) = read_bracket_arg(body, after) {
                        after = opt_end;
                    }
                    row_start = after;
                    i = after;
                    continue;
                }
                _ => {}
            }
            i = next;
            continue;
        }
        match b {
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    let tail = &body[row_start..];
    if !tail.trim().is_empty() || rows.is_empty() {
        rows.push(tail);
    }
    rows
}

/// 在 `tex` 中查找外层 AMS 环境（支持按顺序出现多个），返回 `(env_name, inner_body)`。
fn find_top_ams_envs(tex: &str) -> Vec<(&str, &str)> {
    let mut envs = Vec::new();
    let bytes = tex.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let (name, next) = read_cs_name(tex, i);
            if name == "begin"
                && let Some((env_span, body_start)) = read_braced_arg(tex, next)
            {
                let env_name = tex[env_span].trim();
                let is_ams = SINGLE_AMS_ENVS.contains(&env_name)
                    || MULTI_ROW_AMS_ENVS.contains(&env_name)
                    || UNNUMBERED_AMS_ENVS.contains(&env_name);
                if is_ams {
                    // 寻找配对的 `\end{env_name}`
                    let mut depth = 1usize;
                    let mut scan = body_start;
                    let mut body_end = tex.len();
                    let mut env_after = tex.len();
                    while scan < bytes.len() {
                        if bytes[scan] == b'\\' {
                            let (cs, after_cs) = read_cs_name(tex, scan);
                            if (cs == "begin" || cs == "end")
                                && let Some((inner, end_pos)) = read_braced_arg(tex, after_cs)
                                && tex[inner].trim() == env_name
                            {
                                if cs == "begin" {
                                    depth += 1;
                                } else {
                                    depth -= 1;
                                    if depth == 0 {
                                        body_end = scan;
                                        env_after = end_pos;
                                        break;
                                    }
                                }
                                scan = end_pos;
                                continue;
                            }
                            scan = after_cs;
                            continue;
                        }
                        scan += 1;
                    }
                    envs.push((env_name, &tex[body_start..body_end]));
                    i = env_after;
                    continue;
                }
            }
            i = next;
            continue;
        }
        i += 1;
    }
    envs
}

fn index_block_equations(
    stripped: &str,
    block_start: usize,
    auto_numbering: MathAutoNumbering,
    counter: &mut u32,
    labels: &mut Vec<MathLabelEntry>,
) {
    let ams_envs = find_top_ams_envs(stripped);
    if !ams_envs.is_empty() {
        for (env_name, body) in ams_envs {
            let is_single = SINGLE_AMS_ENVS.contains(&env_name);
            let is_multi = MULTI_ROW_AMS_ENVS.contains(&env_name);
            let auto_env = auto_numbering != MathAutoNumbering::None && (is_single || is_multi);
            if is_multi {
                for row in split_top_level_rows(body) {
                    let meta = parse_row_meta(row);
                    let resolved = if let Some(explicit) = meta.tag {
                        Some(explicit)
                    } else if auto_env && !meta.nonumber {
                        *counter += 1;
                        Some(counter.to_string())
                    } else {
                        None
                    };
                    if let Some(tag) = resolved {
                        for label in meta.labels {
                            labels.push(MathLabelEntry {
                                label,
                                block_start,
                                tag: tag.clone(),
                            });
                        }
                    }
                }
            } else {
                let meta = parse_row_meta(body);
                let resolved = if let Some(explicit) = meta.tag {
                    Some(explicit)
                } else if auto_env && !meta.nonumber {
                    *counter += 1;
                    Some(counter.to_string())
                } else {
                    None
                };
                if let Some(tag) = resolved {
                    for label in meta.labels {
                        labels.push(MathLabelEntry {
                            label,
                            block_start,
                            tag: tag.clone(),
                        });
                    }
                }
            }
        }
        return;
    }

    // 非 AMS 环境：手动 `\tag` 在任意模式均有效；`All` 模式下对非空非 `\nonumber` 块自动编号。
    let meta = parse_row_meta(stripped);
    let resolved = if let Some(explicit) = meta.tag {
        Some(explicit)
    } else if auto_numbering == MathAutoNumbering::All
        && !meta.nonumber
        && !stripped.trim().is_empty()
    {
        *counter += 1;
        Some(counter.to_string())
    } else {
        None
    };
    if let Some(tag) = resolved {
        for label in meta.labels {
            labels.push(MathLabelEntry {
                label,
                block_start,
                tag: tag.clone(),
            });
        }
    }
}

/// 解析从 `slash_pos` 开始的单个顶层宏定义，返回其结束位置（相对 `tex`）。
fn parse_macro_def_end(tex: &str, slash_pos: usize, name: &str, after_name: usize) -> Option<usize> {
    let bytes = tex.as_bytes();
    let skip_ws = |mut p: usize| -> usize {
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        p
    };
    let mut pos = after_name;

    match name {
        "newcommand" | "renewcommand" | "providecommand" => {
            pos = skip_ws(pos);
            if bytes.get(pos) == Some(&b'*') {
                pos += 1;
            }
            pos = skip_ws(pos);
            if bytes.get(pos) == Some(&b'{') {
                let (_, after) = read_braced_arg(tex, pos)?;
                pos = after;
            } else if bytes.get(pos) == Some(&b'\\') {
                let (_, after) = read_cs_name(tex, pos);
                pos = after;
            } else {
                return None;
            }
            if let Some((_, after)) = read_bracket_arg(tex, pos) {
                pos = after;
                if let Some((_, after_def)) = read_bracket_arg(tex, pos) {
                    pos = after_def;
                }
            }
            let (_, end) = read_braced_arg(tex, pos)?;
            Some(end)
        }
        "newenvironment" | "renewenvironment" => {
            pos = skip_ws(pos);
            if bytes.get(pos) == Some(&b'*') {
                pos += 1;
            }
            let (_, after_env) = read_braced_arg(tex, pos)?;
            pos = after_env;
            if let Some((_, after)) = read_bracket_arg(tex, pos) {
                pos = after;
                if let Some((_, after_def)) = read_bracket_arg(tex, pos) {
                    pos = after_def;
                }
            }
            let (_, after_begin) = read_braced_arg(tex, pos)?;
            let (_, end) = read_braced_arg(tex, after_begin)?;
            Some(end)
        }
        "DeclareMathOperator" => {
            pos = skip_ws(pos);
            if bytes.get(pos) == Some(&b'*') {
                pos += 1;
            }
            pos = skip_ws(pos);
            if bytes.get(pos) == Some(&b'{') {
                let (_, after) = read_braced_arg(tex, pos)?;
                pos = after;
            } else if bytes.get(pos) == Some(&b'\\') {
                let (_, after) = read_cs_name(tex, pos);
                pos = after;
            } else {
                return None;
            }
            let (_, end) = read_braced_arg(tex, pos)?;
            Some(end)
        }
        "def" | "gdef" | "edef" | "xdef" => {
            pos = skip_ws(pos);
            if bytes.get(pos) != Some(&b'\\') {
                return None;
            }
            let (_, after_cmd) = read_cs_name(tex, pos);
            pos = after_cmd;
            // 扫描参数模板直到 `{`（忽略注释行）。
            while pos < bytes.len() && bytes[pos] != b'{' {
                if bytes[pos] == b'%' && preceding_backslashes(tex, pos).is_multiple_of(2) {
                    while pos < bytes.len() && bytes[pos] != b'\n' {
                        pos += 1;
                    }
                    continue;
                }
                if bytes[pos] == b'\\' {
                    let (_, after) = read_cs_name(tex, pos);
                    pos = after;
                    continue;
                }
                pos += 1;
            }
            let (_, end) = read_braced_arg(tex, pos)?;
            Some(end)
        }
        "let" => {
            pos = skip_ws(pos);
            if bytes.get(pos) != Some(&b'\\') {
                return None;
            }
            let (_, after_cmd) = read_cs_name(tex, pos);
            pos = skip_ws(after_cmd);
            if bytes.get(pos) == Some(&b'=') {
                pos = skip_ws(pos + 1);
            }
            if pos >= bytes.len() {
                return None;
            }
            if bytes[pos] == b'\\' {
                let (_, end) = read_cs_name(tex, pos);
                Some(end)
            } else {
                let ch = tex[pos..].chars().next()?;
                Some(pos + ch.len_utf8())
            }
        }
        _ => {
            let _ = slash_pos;
            None
        }
    }
}

/// 扫描单个公式源码中的顶层宏定义（严格跳过 `\begingroup...\endgroup` 内部与 `%` 注释）。
fn collect_top_level_macros(
    tex: &str,
    content_offset: usize,
    block_start: usize,
    out: &mut Vec<MacroDefSpan>,
) {
    let bytes = tex.as_bytes();
    let mut i = 0;
    let mut in_comment = false;
    let mut group_depth = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if in_comment {
            if b == b'\n' {
                in_comment = false;
            }
            i += 1;
            continue;
        }
        if b == b'%' && preceding_backslashes(tex, i).is_multiple_of(2) {
            in_comment = true;
            i += 1;
            continue;
        }
        if b == b'\\' {
            let (name, next) = read_cs_name(tex, i);
            match name {
                "begingroup" => {
                    group_depth += 1;
                    i = next;
                    continue;
                }
                "endgroup" => {
                    group_depth = group_depth.saturating_sub(1);
                    i = next;
                    continue;
                }
                "newcommand"
                | "renewcommand"
                | "providecommand"
                | "newenvironment"
                | "renewenvironment"
                | "DeclareMathOperator"
                | "def"
                | "gdef"
                | "edef"
                | "xdef"
                | "let"
                    if group_depth == 0 =>
                {
                    if let Some(end) = parse_macro_def_end(tex, i, name, next) {
                        out.push(MacroDefSpan {
                            block_start,
                            range: (content_offset + i)..(content_offset + end),
                        });
                        i = end;
                        continue;
                    }
                }
                _ => {}
            }
            i = next;
            continue;
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use crate::{Markdown, MarkdownOptions, MathKind, Style};

    #[test]
    fn parses_inline_math_inside_table_cells_without_breaking_pipes() {
        let text = concat!(
            "| 标题 | 表达式 |\n",
            "| --- | --- |\n",
            "| $x_1 + x_2$ | \\(a_b\\) |\n",
            "| $a | b$ |\n",
            "| `$literal$` | 正常 |\n",
        );
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        assert_eq!(md.tables.len(), 1);
        let contents: Vec<&str> = md
            .math
            .iter()
            .filter(|m| m.kind == MathKind::Inline)
            .map(|m| &text[m.content.clone()])
            .collect();
        assert_eq!(contents, vec!["x_1 + x_2", "a_b"]);
        // 公式内部的下划线被掩码为 `x`，不应被解析为斜体。
        assert!(
            !md.styles
                .iter()
                .any(|s| s.style == Style::Emphasis && text[s.range.clone()].contains("1 + x"))
        );
    }

    #[test]
    fn nested_display_math_preserves_container_and_following_formula() {
        for (source, expected_depth) in [
            ("- $$\n  中文 + x\n  $$", 1),
            ("- a\n  - b\n    $$\n    中文 + x\n    $$", 2),
            ("> $$\n> 中文 + x\n> $$", 0),
            ("> - $$\r\n>   中文 + x\r\n>   $$", 1),
        ] {
            let text = format!("{source}\n\n$$\ny\n$$");
            let md = Markdown::parse(&text);
            assert_eq!(md.math.len(), 2, "{text:?}");
            let formula = &md.math[0];
            assert_eq!(formula.kind, MathKind::Display);
            assert_eq!(md.item_depth(formula.open.start), expected_depth);
            let open_line = text[..formula.open.start].rfind('\n').map_or(0, |i| i + 1);
            assert_eq!(
                formula.display_tex(&text[open_line..formula.open.start], &text[formula.content.clone()]).trim_end(),
                "中文 + x"
            );
            assert_eq!(&text[md.math[1].content.clone()], "y\n");
            let tree = crate::blocks::BlockTree::build(&text, &md);
            let root = &tree.items[0];
            assert!(matches!(root.kind, crate::blocks::TopBlockKind::List { .. } | crate::blocks::TopBlockKind::Quote), "{root:?}");
            let mut pending = vec![root];
            assert!(std::iter::from_fn(|| {
                let node = pending.pop()?;
                pending.extend(node.children.iter());
                Some(node)
            }).any(|node| node.kind == crate::blocks::TopBlockKind::Math), "{root:?}");
        }

        // 缺少闭合符的引用或列表项不能借用其他容器的独立围栏。
        let text = "- $$\n  x\n- $$\n  y\n\n$$\nz\n$$";
        let md = Markdown::parse(text);
        assert_eq!(md.math.len(), 1);
        assert_eq!(&text[md.math[0].content.clone()], "z\n");
    }

    #[test]
    fn nested_bracket_displays_keep_container_scope() {
        for (source, expected_depth, quote_depth) in [
            (r"- \[", 1, 0),
            (r"  \[", 1, 0),
            (r"> \[", 0, 1),
            (r"> - \[", 1, 1),
        ] {
            let text = match source {
                r"  \[" => "- 项目\n\n  \\[\n  中文\n  \\]".to_owned(),
                r"> \[" => format!("{source}\r\n> 中文\r\n> \\]"),
                r"> - \[" => format!("{source}\n>   中文\n>   \\]"),
                _ => format!("{source}\n  中文\n  \\]"),
            };
            let text = format!("{text}\n\n\\[\n另一个公式\n\\]");
            let md = Markdown::parse_live(&text, MarkdownOptions::all(), None);
            assert_eq!(md.math.len(), 2, "{text:?}");
            let formula = &md.math[0];
            assert_eq!(formula.kind, MathKind::Display);
            assert_eq!(md.item_depth(formula.open.start), expected_depth);
            assert_eq!(md.quote_depth(formula.open.start), quote_depth);
            assert_eq!(formula.tex_in(&text).trim_end(), "中文");
            assert_eq!(&text[md.math[1].content.clone()], "另一个公式\n");
        }

        // 不完整的引用与列表公式不能借用其他容器的闭合标记。
        let mixed = "- \\[\n  x\n- \\]\n\n> \\[\n> y\n\n\\[\nz\n\\]";
        let md = Markdown::parse_live(mixed, MarkdownOptions::all(), None);
        assert_eq!(md.math.len(), 1, "{:?}", md.math);
        assert_eq!(&mixed[md.math[0].content.clone()], "z\n");
    }

    #[test]
    fn nested_formula_export_and_stats_skip_the_container_placeholders() {
        let text = "> - $$\n>   a + b\n>   $$";
        let options = MarkdownOptions::all();
        let html = super::super::html::markdown_to_html(text, options);
        assert!(html.contains("<li><p>$$a + b$$</p>\n</li>"), "{html:?}");
        assert_eq!(super::super::stats::extract_visible_text(text, true, options), "a + b\n");
    }

    #[test]
    fn nested_display_math_never_hides_body_chars_as_hard_break_marks() {
        for src in [
            "> $$\r\n> x+y\r\n> z+w\r\n> $$",
            "- $$\r\n  abcdef\r\n  $$",
            "> - $$\n>   a + b\n>   $$",
        ] {
            let md = Markdown::parse_with(src, MarkdownOptions::all());
            let formula = md.math.first().expect("should parse display math");
            let bad: Vec<_> = md
                .markers
                .iter()
                .filter(|m| {
                    m.token.start >= formula.content.start
                        && m.token.end <= formula.content.end
                        && m.hard_break.is_some()
                })
                .map(|m| (&m.token, &src[m.token.clone()]))
                .collect();
            assert!(bad.is_empty(), "src={src:?} unexpected marks={bad:?}");
        }
    }
}
