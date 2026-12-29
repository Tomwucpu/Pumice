//! 行内与块级格式化命令状态机。

use super::{
    EditOptions, EditPlan, edit, effective_newline, inline::plain_text_slice,
    next_line_is_non_empty, noop, plan_visible_blank_paragraph_before, replace, wrap,
};
use crate::list::ops::{plan_item_split_paragraph_after, plan_list_format_toggle};
use crate::{
    AlertKind, BlockKind, CodeBlock, HeadingStyle, HtmlBlock, IndentOptions, ListItemKind,
    Markdown, MathKind, MathSpan, Selection, Span, Style, format_quote_prefix, parse_prefix,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatCmd {
    Bold,
    Italic,
    Underline,
    Code,
    Strike,
    Highlight,
    Superscript,
    Subscript,
    Link,
    ClearFormat,
    Heading(u8),
    Paragraph,
    PromoteHeading,
    DemoteHeading,
    Quote,
    OrderedList,
    UnorderedList,
    TaskList,
    CodeFence,
    MathBlock,
    Table,
    TableWithSize { rows: usize, cols: usize },
    HorizontalRule,
    Alert(AlertKind),
    InsertFootnote,
    InsertLinkReference,
    InsertToc,
    Indent,
    Outdent,
    InsertParagraphBefore,
    InsertParagraphAfter,
    DeleteBlock,
}

fn alert_tag(kind: AlertKind) -> &'static str {
    match kind {
        AlertKind::Note => "[!NOTE]",
        AlertKind::Tip => "[!TIP]",
        AlertKind::Important => "[!IMPORTANT]",
        AlertKind::Warning => "[!WARNING]",
        AlertKind::Caution => "[!CAUTION]",
    }
}

fn parse_alert_tag(trimmed: &str) -> Option<AlertKind> {
    if trimmed.eq_ignore_ascii_case("[!NOTE]") {
        Some(AlertKind::Note)
    } else if trimmed.eq_ignore_ascii_case("[!TIP]") {
        Some(AlertKind::Tip)
    } else if trimmed.eq_ignore_ascii_case("[!IMPORTANT]") {
        Some(AlertKind::Important)
    } else if trimmed.eq_ignore_ascii_case("[!WARNING]") {
        Some(AlertKind::Warning)
    } else if trimmed.eq_ignore_ascii_case("[!CAUTION]") {
        Some(AlertKind::Caution)
    } else {
        None
    }
}

/// 判断光标偏移 `at` 是否落在块级语法范围 `span` 内：
/// 若 `span` 以 `\n` 结尾则采用半开区间 `[start, end)`，避免紧跟下一行行首误判；
/// 否则（例如文档末尾无换行符）采用闭区间 `[start, end]`。
pub fn span_contains_caret(text: &str, span: &Span, at: usize) -> bool {
    if span.is_empty() {
        return at == span.start;
    }
    let ends_nl = text.as_bytes().get(span.end - 1) == Some(&b'\n');
    if ends_nl {
        span.start <= at && at < span.end
    } else {
        span.start <= at && at <= span.end
    }
}

/// 定位光标所在的顶层块完整行区间（不含末尾行尾换行符）。
fn enclosing_top_block_range(text: &str, md: &Markdown, at: usize) -> Span {
    let mut best: Option<Span> = None;
    for b in &md.blocks {
        if span_contains_caret(text, &b.range, at) {
            match &best {
                Some(cur) if cur.len() >= b.range.len() => {}
                _ => best = Some(b.range.clone()),
            }
        }
    }
    if let Some(span) = best {
        let block_start = text[..span.start].rfind('\n').map_or(0, |p| p + 1);
        let mut block_end = span.end.min(text.len());
        if block_end < text.len()
            && block_end > block_start
            && !matches!(text.as_bytes()[block_end - 1], b'\n' | b'\r')
            && !matches!(text.as_bytes()[block_end], b'\n' | b'\r')
        {
            block_end = text[block_end..]
                .find('\n')
                .map_or(text.len(), |i| block_end + i);
        }
        // 剥离块尾被解析器包含的全部尾随空行与行尾换行符，使 `block_end` 精准落在末行非空正文末尾。
        while block_end > block_start {
            let before_nl = if block_end >= block_start + 2
                && &text.as_bytes()[block_end - 2..block_end] == b"\r\n"
            {
                block_end - 2
            } else if text.as_bytes()[block_end - 1] == b'\n' {
                block_end - 1
            } else if text.as_bytes()[block_end - 1] == b'\r' {
                block_end - 1
            } else {
                break;
            };
            let line_start = text[block_start..before_nl]
                .rfind('\n')
                .map_or(block_start, |rel| block_start + rel + 1);
            if text[line_start..before_nl].trim().is_empty() && line_start > block_start {
                block_end = line_start;
            } else {
                block_end = before_nl;
                break;
            }
        }
        block_start..block_end
    } else {
        let line_start = text[..at].rfind('\n').map_or(0, |p| p + 1);
        let mut line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        if line_end > line_start && text.as_bytes()[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        line_start..line_end
    }
}

fn plan_horizontal_rule(text: &str, start: usize, end: usize, nl: &str) -> EditPlan {
    let value = &text[start..end];
    let sep_after = if next_line_is_non_empty(text, end) {
        nl
    } else {
        ""
    };
    if value.trim().is_empty() {
        let prev_non_empty = start > 0 && {
            let before = text[..start].strip_suffix('\n').unwrap_or(&text[..start]);
            let before = before.strip_suffix('\r').unwrap_or(before);
            let prev_start = before.rfind('\n').map_or(0, |p| p + 1);
            !before[prev_start..].trim().is_empty()
        };
        let prefix = if prev_non_empty { nl } else { "" };
        let replacement = format!("{prefix}---{nl}{nl}{sep_after}");
        let caret = start + prefix.len() + 3 + 2 * nl.len();
        return edit(start..end, replacement, caret);
    }
    let replacement = format!("{nl}{nl}---{nl}{nl}{sep_after}");
    let caret = end + 2 * nl.len() + 3 + 2 * nl.len();
    edit(end..end, replacement, caret)
}

fn enclosing_code_block<'a>(text: &str, md: &'a Markdown, at: usize) -> Option<&'a CodeBlock> {
    md.code_blocks
        .iter()
        .find(|cb| span_contains_caret(text, &cb.range, at))
}

fn enclosing_html_block<'a>(text: &str, md: &'a Markdown, at: usize) -> Option<&'a HtmlBlock> {
    md.html_blocks
        .iter()
        .find(|hb| span_contains_caret(text, &hb.range, at))
}

fn enclosing_display_math<'a>(text: &str, md: &'a Markdown, at: usize) -> Option<&'a MathSpan> {
    md.math
        .iter()
        .find(|m| m.kind == MathKind::Display && span_contains_caret(text, &m.range, at))
}

fn enclosing_table(text: &str, md: &Markdown, at: usize) -> Option<Span> {
    md.tables
        .iter()
        .find(|t| span_contains_caret(text, t, at))
        .cloned()
}

fn enclosing_quote_block(text: &str, md: &Markdown, at: usize) -> Option<Span> {
    let mut quote_block: Option<Span> = None;
    for b in &md.blocks {
        if b.kind != BlockKind::Quote {
            continue;
        }
        if span_contains_caret(text, &b.range, at) {
            match &quote_block {
                Some(cur) if cur.len() <= b.range.len() => {}
                _ => quote_block = Some(b.range.clone()),
            }
        }
    }
    quote_block
}

/// 判断光标是否处于字面块（代码块、公式块、HTML 块、Front Matter）或水平分割线内。
pub fn is_in_literal_or_hr(text: &str, md: &Markdown, at: usize) -> bool {
    enclosing_code_block(text, md, at).is_some()
        || enclosing_display_math(text, md, at).is_some()
        || enclosing_html_block(text, md, at).is_some()
        || md
            .front_matter
            .as_ref()
            .is_some_and(|r| span_contains_caret(text, r, at))
        || md
            .blocks
            .iter()
            .any(|b| b.kind == BlockKind::Rule && span_contains_caret(text, &b.range, at))
}

fn trim_block_range(text: &str, span: Span) -> Span {
    let start = text[..span.start].rfind('\n').map_or(0, |p| p + 1);
    let mut end = span.end.min(text.len());
    if end > start && text.as_bytes()[end - 1] == b'\n' {
        end -= 1;
        if end > start && text.as_bytes()[end - 1] == b'\r' {
            end -= 1;
        }
    }
    start..end
}

fn build_markdown_table(rows: usize, cols: usize, nl: &str) -> String {
    let rows = rows.max(2);
    let cols = cols.max(1);
    let empty_row = format!("|{}", "  |".repeat(cols));
    let sep_row = format!("|{}", " --- |".repeat(cols));
    let mut lines = Vec::with_capacity(rows + 1);
    lines.push(empty_row.clone());
    lines.push(sep_row);
    for _ in 1..rows {
        lines.push(empty_row.clone());
    }
    lines.join(nl)
}

fn plan_table_insert(
    text: &str,
    md: &Markdown,
    selected: Span,
    start: usize,
    end: usize,
    nl: &str,
    rows: usize,
    cols: usize,
) -> EditPlan {
    let at = selected.start;
    let table = build_markdown_table(rows, cols, nl);
    if enclosing_table(text, md, at).is_some() || is_in_literal_or_hr(text, md, at) {
        let block = enclosing_top_block_range(text, md, at);
        let replacement = format!("{nl}{nl}{table}");
        let caret = block.end + nl.len() * 2 + 2;
        return edit(block.end..block.end, replacement, caret);
    }
    if !selected.is_empty() {
        let needs_leading_nl = at > start;
        let needs_trailing_nl = selected.end < end;
        let prefix = if needs_leading_nl { nl } else { "" };
        let suffix = if needs_trailing_nl { nl } else { "" };
        let replacement = format!("{prefix}{table}{suffix}");
        let caret = at + prefix.len() + 2;
        return edit(selected, replacement, caret);
    }
    let value = &text[start..end];
    if value.trim().is_empty() {
        let replacement = table;
        return edit(start..end, replacement, start + 2);
    }
    let replacement = format!("{nl}{nl}{table}");
    let caret = end + nl.len() * 2 + 2;
    edit(end..end, replacement, caret)
}

/// 估算标题文本的显示列宽（CJK / 全角字符按 2 列，ASCII 按 1 列），用于变宽 Setext 下划线。
fn display_width_columns(text: &str) -> usize {
    text.chars()
        .map(|ch| {
            let cp = ch as u32;
            let wide = matches!(
                cp,
                0x1100..=0x115F
                    | 0x2E80..=0xA4CF
                    | 0xAC00..=0xD7A3
                    | 0xF900..=0xFAFF
                    | 0xFE10..=0xFE19
                    | 0xFE30..=0xFE6F
                    | 0xFF00..=0xFF60
                    | 0xFFE0..=0xFFE6
                    | 0x20000..=0x2FFFD
                    | 0x30000..=0x3FFFD
            );
            if wide { 2 } else { 1 }
        })
        .sum()
}

/// 剥离 ATX 标题尾部的可选 `#` 后缀（需由空白分隔，符合 CommonMark 规范）。
fn strip_atx_closing_hashes(body: &str) -> &str {
    let trimmed_end = body.trim_end_matches([' ', '\t']);
    let hashes = trimmed_end.bytes().rev().take_while(|&b| b == b'#').count();
    if hashes == 0 {
        return body;
    }
    let before_hashes = &trimmed_end[..trimmed_end.len() - hashes];
    if before_hashes.is_empty() {
        return "";
    }
    if before_hashes
        .as_bytes()
        .last()
        .is_some_and(|b| matches!(b, b' ' | b'\t'))
    {
        before_hashes.trim_end_matches([' ', '\t'])
    } else {
        body
    }
}

/// 按给定标题样式格式化指定层级标题文本。
fn format_heading_line(
    outer_prefix: &str,
    level: usize,
    body: &str,
    style: HeadingStyle,
    nl: &str,
) -> String {
    if level == 0 {
        return format!("{outer_prefix}{body}");
    }
    match style {
        HeadingStyle::Atx => format!("{outer_prefix}{} {body}", "#".repeat(level)),
        HeadingStyle::AtxWithSuffix => {
            let hashes = "#".repeat(level);
            if body.is_empty() {
                format!("{outer_prefix}{hashes}  {hashes}")
            } else {
                format!("{outer_prefix}{hashes} {body} {hashes}")
            }
        }
        HeadingStyle::Setext if level <= 2 && outer_prefix.is_empty() => {
            let ch = if level == 1 { '=' } else { '-' };
            format!("{body}{nl}{}", ch.to_string().repeat(3))
        }
        HeadingStyle::VariableWidthSetext if level <= 2 && outer_prefix.is_empty() => {
            let ch = if level == 1 { '=' } else { '-' };
            let width = display_width_columns(body).max(3);
            format!("{body}{nl}{}", ch.to_string().repeat(width))
        }
        HeadingStyle::Setext | HeadingStyle::VariableWidthSetext => {
            format!("{outer_prefix}{} {body}", "#".repeat(level))
        }
    }
}

/// 严格模式下为插入或转换的块级元素在紧邻非空上下行时自动补齐空行分隔。
fn ensure_strict_block_spacing(text: &str, mut plan: EditPlan, nl: &str, active: bool) -> EditPlan {
    if !active {
        return plan;
    }
    if plan.range.start > 0
        && !plan.replacement.starts_with('\n')
        && !plan.replacement.starts_with("\r\n")
        && let Some(before_nl) = text[..plan.range.start]
            .strip_suffix("\r\n")
            .or_else(|| text[..plan.range.start].strip_suffix('\n'))
    {
        let prev_start = before_nl.rfind('\n').map_or(0, |p| p + 1);
        if !before_nl[prev_start..].trim().is_empty() {
            plan.replacement.insert_str(0, nl);
            plan.selection.anchor += nl.len();
            plan.selection.head += nl.len();
        }
    }
    if plan.range.end < text.len()
        && !plan.replacement.ends_with('\n')
        && !plan.replacement.ends_with("\r\n")
        && let Some(after_nl) = text[plan.range.end..]
            .strip_prefix("\r\n")
            .or_else(|| text[plan.range.end..].strip_prefix('\n'))
    {
        let next_end = after_nl.find('\n').unwrap_or(after_nl.len());
        if !after_nl[..next_end].trim().is_empty() {
            plan.replacement.push_str(nl);
        }
    }
    plan
}

#[allow(clippy::too_many_arguments)]
fn plan_fence_or_math_block(
    text: &str,
    md: &Markdown,
    sel: Selection,
    start: usize,
    end: usize,
    nl: &str,
    is_math: bool,
    default_lang: Option<&str>,
    indent_opts: IndentOptions,
) -> EditPlan {
    let selected = sel.range();
    let at = selected.start;
    let close_delim = if is_math { "$$" } else { "```" };
    let open_delim = if is_math {
        "$$".to_owned()
    } else {
        match default_lang.map(str::trim).filter(|s| !s.is_empty()) {
            Some(lang) => format!("```{lang}"),
            None => "```".to_owned(),
        }
    };

    // 1. 若当前已在公式块内：再点公式块则切回段落，点代码块则互转。
    if let Some(math) = enclosing_display_math(text, md, at) {
        let mut block_span = trim_block_range(text, math.range.clone());
        let mut raw_body = text
            .get(math.content.clone())
            .unwrap_or("")
            .trim_matches(['\r', '\n']);
        let open_line = text[..math.open.start].rfind('\n').map_or(0, |i| i + 1);
        let open_prefix = &text[open_line..math.open.start];
        if math.has_display_container(open_prefix) {
            block_span.start = math.open.start;
            let body_prefix = math.display_body_prefix_len(open_prefix, raw_body);
            if is_math {
                // 起始围栏前的容器前缀仍在文档中，首行只保留一份前缀。
                raw_body = &raw_body[body_prefix..];
                let caret = block_span.start + raw_body.len();
                return edit(block_span, raw_body, caret);
            }
            let close_line = text[..math.close.start].rfind('\n').map_or(0, |i| i + 1);
            let close_prefix = &text[close_line..math.close.start];
            let (body, prefix_len) = if raw_body.is_empty() {
                (close_prefix, close_prefix.len())
            } else {
                (raw_body, body_prefix)
            };
            let replacement = format!("{open_delim}{nl}{body}{nl}{close_prefix}{close_delim}");
            let caret = block_span.start + open_delim.len() + nl.len() + prefix_len;
            return edit(block_span, replacement, caret);
        }
        if is_math {
            let caret = block_span.start + raw_body.len();
            return edit(block_span, raw_body, caret);
        }
        let replacement = format!("{open_delim}{nl}{raw_body}{nl}{close_delim}");
        let caret = block_span.start + open_delim.len() + nl.len();
        return edit(block_span, replacement, caret);
    }

    // 2. 若当前已在围栏代码块内：再点代码块则切回段落，点公式块则互转。
    if let Some(cb) = enclosing_code_block(text, md, at)
        && cb.fenced
    {
        let mut block_span = trim_block_range(text, cb.range.clone());
        let raw_body = text
            .get(cb.content.clone())
            .unwrap_or("")
            .trim_matches(['\r', '\n']);
        if !is_math {
            let caret = block_span.start + raw_body.len();
            return edit(block_span, raw_body, caret);
        }
        // 复用闭合行上的列表和引用前缀，让转换后的两个公式定界符仍在同一容器内。
        block_span.start = cb.open_line.start;
        let close_prefix = cb
            .close_line
            .as_ref()
            .and_then(|range| {
                let line = &text[range.clone()];
                line.find(['`', '~']).map(|marker| &line[..marker])
            })
            .unwrap_or("");
        let (body, prefix_len) = if raw_body.is_empty() {
            (close_prefix, close_prefix.len())
        } else {
            let line_end = cb.content.start + raw_body.lines().next().map_or(0, str::len);
            let visible = md.code_line_content_start(cb, cb.content.start, line_end);
            (raw_body, visible - cb.content.start)
        };
        let replacement = format!("$${nl}{body}{nl}{close_prefix}$$");
        let caret = block_span.start + 2 + nl.len() + prefix_len;
        return edit(block_span, replacement, caret);
    }

    // 3. 表格 / Front Matter / HTML 块内阻止破坏性嵌套。
    if enclosing_table(text, md, at).is_some()
        || enclosing_html_block(text, md, at).is_some()
        || md
            .front_matter
            .as_ref()
            .is_some_and(|r| span_contains_caret(text, r, at))
    {
        return noop(sel);
    }

    // 4. 有选区：将选中内容包裹为独立块，行中部分选区前后自动补换行。
    if !selected.is_empty() {
        let body = text[selected.clone()].trim_matches(['\r', '\n']);
        let prefix = if at > start { format!("{nl}{nl}") } else { String::new() };
        let suffix = if selected.end < end {
            format!("{nl}{nl}")
        } else {
            String::new()
        };
        let replacement = format!("{prefix}{open_delim}{nl}{body}{nl}{close_delim}{suffix}");
        let caret = at + prefix.len() + open_delim.len() + nl.len();
        return edit(selected, replacement, caret);
    }

    // 5. 空行或列表/引用上下文原地/下拆建块，严格继承当前容器缩进（不打断列表与引用）。
    let value = &text[start..end];
    if let Some(pre) = parse_prefix(value) {
        if !pre.marker.is_empty() {
            let cont_indent = pre.item_continuation_indent(indent_opts);
            if pre.task.is_none() && pre.is_empty_item(value) {
                // 空列表项 `- |` / `1. |`：原地生成标准 CommonMark 同行嵌套块。
                let open_prefix = &value[..pre.content];
                let replacement =
                    format!("{open_prefix}{open_delim}{nl}{cont_indent}{nl}{cont_indent}{close_delim}");
                let caret = start + open_prefix.len() + open_delim.len() + nl.len() + cont_indent.len();
                return edit(start..end, replacement, caret);
            }
            // 非空列表项 `- item|`：在下方按当前项续行缩进插入嵌套块，不脱离列表项。
            let separator = pre.quote.trim_end();
            let replacement = format!(
                "{nl}{separator}{nl}{cont_indent}{open_delim}{nl}{cont_indent}{nl}{cont_indent}{close_delim}"
            );
            let caret =
                end + separator.len() + nl.len() * 3 + cont_indent.len() * 2 + open_delim.len();
            return edit(end..end, replacement, caret);
        }
        if !pre.quote.is_empty() {
            let prefix = format!("{}{}", pre.quote, pre.indent);
            if !pre.has_content {
                let replacement =
                    format!("{prefix}{open_delim}{nl}{prefix}{nl}{prefix}{close_delim}");
                let caret = start + prefix.len() + open_delim.len() + nl.len() + prefix.len();
                return edit(start..end, replacement, caret);
            }
            let sep_quote = pre.quote.trim_end();
            let replacement = format!(
                "{nl}{sep_quote}{nl}{prefix}{open_delim}{nl}{prefix}{nl}{prefix}{close_delim}"
            );
            let caret = end
                + nl.len()
                + sep_quote.len()
                + nl.len()
                + prefix.len()
                + open_delim.len()
                + nl.len()
                + prefix.len();
            return edit(end..end, replacement, caret);
        }
    }

    let ws_len = value
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let cur_indent = &value[..ws_len];
    let owns_list = !cur_indent.is_empty()
        && super::enter::find_owning_list_item(text, md, start, value, "", cur_indent).is_some();

    if value.trim().is_empty() {
        let prefix = if owns_list { cur_indent } else { "" };
        let replacement = format!("{prefix}{open_delim}{nl}{prefix}{nl}{prefix}{close_delim}");
        let caret = start + prefix.len() + open_delim.len() + nl.len() + prefix.len();
        return edit(start..end, replacement, caret);
    }
    if owns_list {
        let replacement = format!(
            "{nl}{nl}{cur_indent}{open_delim}{nl}{cur_indent}{nl}{cur_indent}{close_delim}"
        );
        let caret =
            end + nl.len() * 2 + cur_indent.len() + open_delim.len() + nl.len() + cur_indent.len();
        return edit(end..end, replacement, caret);
    }
    let replacement = format!("{nl}{nl}{open_delim}{nl}{nl}{close_delim}");
    let caret = end + nl.len() * 2 + open_delim.len() + nl.len();
    edit(end..end, replacement, caret)
}

fn strip_single_quote_prefix(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('>')?;
    let spaces = rest.bytes().take(4).take_while(|&b| b == b' ').count();
    Some(&rest[spaces..])
}

fn plan_quote_toggle(
    text: &str,
    md: &Markdown,
    selected: Span,
    start: usize,
    end: usize,
    indent: IndentOptions,
) -> EditPlan {
    let quote_prefix = format_quote_prefix(indent);
    if selected.is_empty()
        && let Some(qb) = enclosing_quote_block(text, md, selected.start)
    {
        let span = trim_block_range(text, qb);
        let block_text = &text[span.clone()];
        let mut lines: Vec<&str> = block_text.split('\n').collect();
        // 若为警告块，连同首行 `[!KIND]` 一并剥离后解除整块引用。
        if let Some(first) = lines.first() {
            let first_clean = first.strip_suffix('\r').unwrap_or(first);
            if let Some(after_gt) = strip_single_quote_prefix(first_clean)
                && parse_alert_tag(after_gt.trim()).is_some()
            {
                lines.remove(0);
            }
        }
        let mut out = String::new();
        for (idx, row) in lines.into_iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            let cr = if row.ends_with('\r') { "\r" } else { "" };
            let line = row.strip_suffix('\r').unwrap_or(row);
            let body = strip_single_quote_prefix(line).unwrap_or(line);
            out.push_str(body);
            out.push_str(cr);
        }
        return replace(span, &out);
    }

    let value = &text[start..end];
    let rows: Vec<&str> = value.split('\n').collect();
    let all_quoted = rows.iter().all(|row| {
        let line = row.strip_suffix('\r').unwrap_or(row);
        strip_single_quote_prefix(line).is_some()
    });
    let mut out = String::new();
    for (idx, row) in rows.into_iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let cr = if row.ends_with('\r') { "\r" } else { "" };
        let line = row.strip_suffix('\r').unwrap_or(row);
        if all_quoted {
            out.push_str(strip_single_quote_prefix(line).unwrap_or(line));
        } else {
            out.push_str(&quote_prefix);
            out.push_str(line);
        }
        out.push_str(cr);
    }
    replace(start..end, &out)
}

fn plan_alert(
    text: &str,
    md: &Markdown,
    at: usize,
    start: usize,
    end: usize,
    nl: &str,
    kind: AlertKind,
) -> EditPlan {
    let tag = alert_tag(kind);
    let quote_block = enclosing_quote_block(text, md, at);
    if let Some(qb) = quote_block {
        let first_line_end = text[qb.start..qb.end]
            .find('\n')
            .map_or(qb.end, |i| qb.start + i);
        let first_raw = &text[qb.start..first_line_end];
        let first_no_cr = first_raw.strip_suffix('\r').unwrap_or(first_raw);
        let first_cr = if first_raw.ends_with('\r') { "\r" } else { "" };
        let header_trimmed = first_no_cr.trim_start_matches('>').trim();
        if let Some(existing_kind) = parse_alert_tag(header_trimmed) {
            if existing_kind == kind {
                // 再次点击当前已激活的警告块类型：移除首行 `[!KIND]` 标记，保留正文引用。
                let remove_end = if first_line_end < qb.end
                    && text.as_bytes().get(first_line_end) == Some(&b'\n')
                {
                    first_line_end + 1
                } else {
                    first_line_end
                };
                return edit(qb.start..remove_end, "", qb.start);
            }
            let replacement = format!("> {tag}{first_cr}");
            let caret = qb.start + replacement.len();
            return edit(qb.start..first_line_end, replacement, caret);
        }
        let prefix = format!("> {tag}{nl}");
        let caret = at.saturating_add(prefix.len());
        return edit(qb.start..qb.start, prefix, caret);
    }

    let value = &text[start..end];
    if value.trim().is_empty() {
        let replacement = format!("> {tag}{nl}> ");
        let caret = start + replacement.len();
        return edit(start..end, replacement, caret);
    }
    let mut out = format!("> {tag}{nl}");
    for (idx, row) in value.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str("> ");
        out.push_str(row);
    }
    let caret = start + out.len();
    edit(start..end, out, caret)
}

fn next_footnote_number(md: &Markdown) -> usize {
    let mut used = std::collections::HashSet::new();
    for def in &md.footnote_defs {
        if let Ok(n) = def.key.parse::<usize>() {
            used.insert(n);
        }
    }
    for fref in &md.footnote_refs {
        if let Ok(n) = fref.key.parse::<usize>() {
            used.insert(n);
        }
    }
    let mut n = 1usize;
    while used.contains(&n) {
        n += 1;
    }
    n
}

fn plan_insert_footnote(
    text: &str,
    md: &Markdown,
    at: usize,
    start: usize,
    end: usize,
    nl: &str,
) -> EditPlan {
    let n = next_footnote_number(md);
    let snippet = format!("[^{n}]: ");
    if !is_in_literal_or_hr(text, md, at)
        && enclosing_table(text, md, at).is_none()
        && text[start..end].trim().is_empty()
    {
        let caret = start + snippet.len();
        return edit(start..end, snippet, caret);
    }
    let block = enclosing_top_block_range(text, md, at);
    let replacement = format!("{nl}{nl}{snippet}");
    let caret = block.end + replacement.len();
    edit(block.end..block.end, replacement, caret)
}

fn plan_insert_link_reference(
    text: &str,
    md: &Markdown,
    at: usize,
    start: usize,
    end: usize,
    nl: &str,
) -> EditPlan {
    let snippet = "[label]: url";
    if !is_in_literal_or_hr(text, md, at)
        && enclosing_table(text, md, at).is_none()
        && text[start..end].trim().is_empty()
    {
        return EditPlan {
            range: start..end,
            replacement: snippet.to_owned(),
            selection: Selection {
                anchor: start + 1,
                head: start + 6,
            },
            expand_owner: None,
        };
    }
    let block = enclosing_top_block_range(text, md, at);
    let prefix = format!("{nl}{nl}");
    let base = block.end + prefix.len();
    EditPlan {
        range: block.end..block.end,
        replacement: format!("{prefix}{snippet}"),
        selection: Selection {
            anchor: base + 1,
            head: base + 6,
        },
        expand_owner: None,
    }
}

fn plan_insert_toc(
    text: &str,
    md: &Markdown,
    at: usize,
    start: usize,
    end: usize,
    nl: &str,
) -> EditPlan {
    let snippet = "[TOC]";
    if !is_in_literal_or_hr(text, md, at)
        && enclosing_table(text, md, at).is_none()
        && text[start..end].trim().is_empty()
    {
        let caret = start + snippet.len();
        return edit(start..end, snippet, caret);
    }
    let block = enclosing_top_block_range(text, md, at);
    let replacement = format!("{nl}{nl}{snippet}");
    let caret = block.end + replacement.len();
    edit(block.end..block.end, replacement, caret)
}

fn plan_indent_or_outdent(
    text: &str,
    sel: Selection,
    start: usize,
    end: usize,
    opts: EditOptions,
    outdent: bool,
) -> EditPlan {
    let indent = opts.indent;
    if outdent {
        if let Some(list_edit) = crate::plan_list_outdent(text, sel, indent, opts.ol_style) {
            return EditPlan {
                range: list_edit.range,
                replacement: list_edit.replacement,
                selection: list_edit.selection,
                expand_owner: None,
            };
        }
        // 对齐 Typora 1.14.9 `lessIndent`：普通段落/标题行减少缩进时剥离行首 `\t` 或 1–2 个空格。
        let value = &text[start..end];
        let mut out = String::with_capacity(value.len());
        let mut delta_anchor: isize = 0;
        let mut delta_head: isize = 0;
        let mut line_start = start;
        let mut touched = false;
        for (idx, row) in value.split('\n').enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            let cr = if row.ends_with('\r') { "\r" } else { "" };
            let line = row.strip_suffix('\r').unwrap_or(row);
            let removed = if line.starts_with('\t') {
                1
            } else {
                line.bytes().take(2).take_while(|&b| b == b' ').count()
            };
            if removed > 0 {
                touched = true;
                out.push_str(&line[removed..]);
                if sel.anchor > line_start {
                    delta_anchor -= (sel.anchor - line_start).min(removed) as isize;
                }
                if sel.head > line_start {
                    delta_head -= (sel.head - line_start).min(removed) as isize;
                }
            } else {
                out.push_str(line);
            }
            out.push_str(cr);
            line_start += row.len() + 1;
        }
        if !touched {
            return EditPlan {
                range: sel.head..sel.head,
                replacement: String::new(),
                selection: sel,
                expand_owner: None,
            };
        }
        let anchor = (sel.anchor as isize + delta_anchor).max(start as isize) as usize;
        let head = (sel.head as isize + delta_head).max(start as isize) as usize;
        return EditPlan {
            range: start..end,
            replacement: out,
            selection: Selection { anchor, head },
            expand_owner: None,
        };
    }

    // 优先委托文档级列表树缩进引擎；若非列表行但在引用块内则叠加一层引用前缀。
    let value = &text[start..end];
    let has_list_item = value.split('\n').any(|row| {
        let line = row.strip_suffix('\r').unwrap_or(row);
        parse_prefix(line).is_some_and(|p| !p.marker.is_empty())
    });
    if has_list_item
        && let Some(list_edit) =
            crate::plan_list_indent(text, sel, indent, opts.ol_style, opts.ul_style)
    {
        return EditPlan {
            range: list_edit.range,
            replacement: list_edit.replacement,
            selection: list_edit.selection,
            expand_owner: None,
        };
    }

    let quote_prefix = format_quote_prefix(indent);
    let mut out = String::with_capacity(value.len() + 8);
    let mut delta_anchor: isize = 0;
    let mut delta_head: isize = 0;
    let mut line_start = start;
    let mut touched = false;

    for (idx, row) in value.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let cr = if row.ends_with('\r') { "\r" } else { "" };
        let line = row.strip_suffix('\r').unwrap_or(row);
        if let Some(pre) = parse_prefix(line)
            && !pre.quote.is_empty()
        {
            out.push_str(&quote_prefix);
            out.push_str(line);
            touched = true;
            if sel.anchor >= line_start {
                delta_anchor += quote_prefix.len() as isize;
            }
            if sel.head >= line_start {
                delta_head += quote_prefix.len() as isize;
            }
        } else {
            out.push_str(line);
        }
        out.push_str(cr);
        line_start += row.len() + 1;
    }

    if !touched {
        if let Some(list_edit) =
            crate::plan_list_indent(text, sel, indent, opts.ol_style, opts.ul_style)
        {
            return EditPlan {
                range: list_edit.range,
                replacement: list_edit.replacement,
                selection: list_edit.selection,
                expand_owner: None,
            };
        }
        return EditPlan {
            range: sel.head..sel.head,
            replacement: String::new(),
            selection: sel,
            expand_owner: None,
        };
    }

    let anchor = (sel.anchor as isize + delta_anchor).max(start as isize) as usize;
    let head = (sel.head as isize + delta_head).max(start as isize) as usize;
    EditPlan {
        range: start..end,
        replacement: out,
        selection: Selection { anchor, head },
        expand_owner: None,
    }
}

fn plan_insert_paragraph_before(text: &str, md: &Markdown, at: usize, nl: &str) -> EditPlan {
    let block = enclosing_top_block_range(text, md, at);
    plan_visible_blank_paragraph_before(text, block.start, nl)
}

fn strip_leading_newline(s: &str) -> Option<&str> {
    s.strip_prefix("\r\n").or_else(|| s.strip_prefix('\n'))
}

fn plan_insert_paragraph_after(
    text: &str,
    sel: Selection,
    md: &Markdown,
    opts: EditOptions,
    nl: &str,
) -> EditPlan {
    let at = sel.range().start.min(text.len());
    // 列表内（及空引用行）执行 Ctrl+Enter 时原地拆段跳出并提升子项/重排有序下半段。
    if !is_in_literal_or_hr(text, md, at)
        && enclosing_table(text, md, at).is_none()
        && let Some(plan) = plan_item_split_paragraph_after(text, sel, opts, nl)
    {
        return plan;
    }
    let block = enclosing_top_block_range(text, md, at);
    let tail = &text[block.end..];
    if tail.is_empty() {
        let replacement = format!("{nl}{nl}");
        let caret = block.end + replacement.len();
        return edit(block.end..block.end, replacement, caret);
    }
    if let Some(after_first) = strip_leading_newline(tail) {
        if after_first.is_empty() {
            // 文末孤立单换行（如 `"- a\n"`）：补齐 1 个换行，使新空段在线性 `k - 1` 规则下可见。
            let end = text.len();
            return edit(end..end, nl, end + nl.len());
        }
        let first_nl_len = tail.len() - after_first.len();
        if strip_leading_newline(after_first).is_some() {
            // 块后已有 `\n\n` 分隔：在线性 `k - 1` 模型下只需补 1 个换行即新增 1 个可见空段。
            let caret = block.end + nl.len() + first_nl_len;
            return edit(block.end..block.end, nl, caret);
        }
        // 块后紧接单换行与下一非空行：插入 2 个换行（共 3 个换行 = 1 个隐藏分隔 + 1 个可见空段）。
        let replacement = format!("{nl}{nl}");
        let caret = block.end + replacement.len();
        return edit(block.end..block.end, replacement, caret);
    }
    let replacement = format!("{nl}{nl}{nl}");
    let caret = block.end + nl.len() * 2;
    edit(block.end..block.end, replacement, caret)
}

fn plan_delete_block(text: &str, md: &Markdown, at: usize, nl: &str) -> EditPlan {
    let block = enclosing_top_block_range(text, md, at);
    let has_before = block.start > 0;
    let tail_after = &text[block.end..];
    let has_after = !tail_after.trim().is_empty();

    if !has_before && !has_after {
        return edit(0..text.len(), "", 0);
    }
    if has_after {
        // 优先向后吞掉当前块自带换行及最多一行空行分隔符。
        let mut del_end = block.end;
        if text[del_end..].starts_with(nl) {
            del_end += nl.len();
            if text[del_end..].starts_with(nl) {
                del_end += nl.len();
            }
        } else if text[del_end..].starts_with('\n') {
            del_end += 1;
            if text[del_end..].starts_with('\n') {
                del_end += 1;
            }
        }
        return edit(block.start..del_end, "", block.start);
    }
    // 最后一个块：向前收拢分隔空行与前块换行，保留文末已有的单个换行符。
    let mut del_start = block.start;
    for _ in 0..2 {
        if text[..del_start].ends_with(nl) {
            del_start -= nl.len();
        } else if text[..del_start].ends_with('\n') {
            del_start -= 1;
        } else {
            break;
        }
    }
    edit(del_start..block.end, "", del_start)
}

/// 计算光标所在行在块级前缀（`> `、`- ` / `1. `、`- [ ] `、`# `）之后的正文起始偏移。
fn block_prefix_content_start(text: &str, md: &Markdown, at: usize) -> usize {
    let line_start = text[..at].rfind('\n').map_or(0, |p| p + 1);
    let mut line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    if line_end > line_start && text.as_bytes()[line_end - 1] == b'\r' {
        line_end -= 1;
    }
    let line_text = &text[line_start..line_end];
    let mut pos = md.live_content_start(line_start, line_text);
    if let Some(pre) = parse_prefix(line_text) {
        pos = pos.max(line_start + pre.body_start());
    }
    let rel = pos.saturating_sub(line_start);
    let rest = &line_text[rel..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && rest.as_bytes().get(hashes) == Some(&b' ') {
        pos = pos.max(line_start + rel + hashes + 1);
    }
    pos.min(line_end)
}

/// 若光标正处于同一行内格式的空定界符中间（如 `**|**`、`*|*`、`` `|` ``），返回该空定界符对区间。
fn empty_delim_pair_range(
    text: &str,
    at: usize,
    cmd: FormatCmd,
    a: &str,
    b: &str,
) -> Option<Span> {
    match cmd {
        FormatCmd::Link => {
            if text[..at].ends_with('[') && text[at..].starts_with("]()") {
                Some(at - 1..at + 3)
            } else if text[..at].ends_with("[](") && text[at..].starts_with(')') {
                Some(at - 3..at + 1)
            } else {
                None
            }
        }
        FormatCmd::Italic => {
            let left = text[..at].bytes().rev().take_while(|&c| c == b'*').count();
            let right = text[at..].bytes().take_while(|&c| c == b'*').count();
            (left % 2 == 1 && right % 2 == 1).then(|| at - 1..at + 1)
        }
        FormatCmd::Subscript => {
            let left = text[..at].bytes().rev().take_while(|&c| c == b'~').count();
            let right = text[at..].bytes().take_while(|&c| c == b'~').count();
            (left % 2 == 1 && right % 2 == 1).then(|| at - 1..at + 1)
        }
        _ => (text[..at].ends_with(a) && text[at..].starts_with(b))
            .then(|| at - a.len()..at + b.len()),
    }
}

/// 优先编辑光标所在的语法元素，命令产生的文本与选区一起进入撤销历史。
pub fn plan_format(text: &str, sel: Selection, md: &Markdown, cmd: FormatCmd) -> EditPlan {
    plan_format_with(text, sel, md, cmd, EditOptions::default())
}

/// 按给定编辑选项（缩进、对齐、默认换行符）规划格式化命令。
pub fn plan_format_with(
    text: &str,
    sel: Selection,
    md: &Markdown,
    cmd: FormatCmd,
    opts: EditOptions,
) -> EditPlan {
    use FormatCmd::*;
    let selected = sel.range();
    let at = selected.start.min(text.len());
    let sel_end = selected.end.min(text.len());
    let end_probe = if sel_end > at { sel_end - 1 } else { at };
    let literal_or_hr = is_in_literal_or_hr(text, md, at)
        || (sel_end > at && is_in_literal_or_hr(text, md, end_probe));

    let mut r = selected.clone();
    let markup = match cmd {
        Bold => Some(("**", "**", Style::Strong)),
        Italic => Some(("*", "*", Style::Emphasis)),
        Underline => Some(("<u>", "</u>", Style::Underline)),
        Code => Some(("`", "`", Style::Code)),
        Strike => Some(("~~", "~~", Style::Strike)),
        Highlight => Some(("==", "==", Style::Highlight)),
        Superscript => Some(("^", "^", Style::Superscript)),
        Subscript => Some(("~", "~", Style::Subscript)),
        Link => Some(("[", "]()", Style::Link)),
        _ => None,
    };
    if let Some((a, b, kind)) = markup {
        if literal_or_hr {
            return noop(sel);
        }
        // 空选区自动避让隐藏块级前缀（`# ` / `> ` / `- ` / `1. ` / `- [ ] `），绝不插到前缀之前。
        let mut inline_at = at;
        let mut inline_sel = sel;
        if selected.is_empty() {
            let content_start = block_prefix_content_start(text, md, inline_at);
            if inline_at < content_start {
                inline_at = content_start;
                r = inline_at..inline_at;
                inline_sel = Selection::caret(inline_at);
            }
        }
        let inline_end = if selected.is_empty() {
            inline_at
        } else {
            sel_end
        };
        if let Some(span) = md
            .inline_spans
            .iter()
            .filter(|s| s.kind == kind && s.owner.start <= inline_at && inline_end <= s.owner.end)
            .min_by_key(|s| s.owner.len())
        {
            if cmd == Link && text[span.close.clone()].starts_with("](") {
                let url_start = span.close.start + 2;
                let url_end = span.close.end - 1;
                if selected.is_empty() && span.content.is_empty() && url_start == url_end {
                    return edit(span.owner.clone(), "", span.owner.start);
                }
                let mut p = edit(url_start..url_start, "", url_start);
                p.selection.head = url_end;
                return p;
            }
            let body = &text[span.content.clone()];
            let mut p = replace(span.owner.clone(), body);
            let map = |off: usize| {
                span.owner.start + off.clamp(span.content.start, span.content.end)
                    - span.content.start
            };
            p.selection = Selection {
                anchor: map(inline_sel.anchor),
                head: map(inline_sel.head),
            };
            return p;
        }
        // 空选区且光标位于同类空定界符中间（如 `**|**`、`*|*`、`` `|` ``）时直接取消该空定界符。
        if selected.is_empty()
            && let Some(pair) = empty_delim_pair_range(text, inline_at, cmd, a, b)
        {
            return edit(pair.clone(), "", pair.start);
        }
        if r.is_empty() {
            for c in text[..inline_at]
                .chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
            {
                r.start -= c.len_utf8();
            }
            for c in text[inline_at..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
            {
                r.end += c.len_utf8();
            }
        }
        if cmd == Code {
            let value = &text[r.clone()];
            let width = value
                .split(|ch| ch != char::from(96))
                .map(str::len)
                .max()
                .unwrap_or(0)
                + 1;
            let fence = char::from(96).to_string().repeat(width);
            let pad = if value.starts_with(char::from(96)) || value.ends_with(char::from(96)) {
                " "
            } else {
                ""
            };
            return wrap(
                text,
                inline_sel,
                r,
                &format!("{fence}{pad}"),
                &format!("{pad}{fence}"),
            );
        }
        let mut p = wrap(text, inline_sel, r.clone(), a, b);
        if cmd == Link {
            p.selection = Selection::caret(r.end + 3);
        }
        return p;
    }
    if cmd == ClearFormat {
        if literal_or_hr {
            return noop(sel);
        }
        for s in &md.inline_spans {
            if s.owner.start <= at && selected.end <= s.owner.end {
                r.start = r.start.min(s.owner.start);
                r.end = r.end.max(s.owner.end);
            }
        }
        if r.is_empty() {
            return noop(sel);
        }
        let plain = plain_text_slice(text, md, r.clone());
        if plain == text[r.clone()] {
            return noop(sel);
        }
        return replace(r, &plain);
    }
    let start = text[..at].rfind('\n').map_or(0, |p| p + 1);
    let last = if !selected.is_empty() && text[..selected.end].ends_with('\n') {
        selected.end - 1
    } else {
        selected.end
    };
    let mut end = text[last..].find('\n').map_or(text.len(), |i| last + i);
    if end > start && text.as_bytes()[end - 1] == b'\r' {
        end -= 1;
    }
    let nl = effective_newline(text, opts.default_line_ending);
    if cmd == CodeFence {
        let converting_back = enclosing_code_block(text, md, at).is_some_and(|cb| cb.fenced);
        let plan = plan_fence_or_math_block(
            text,
            md,
            sel,
            start,
            end,
            nl,
            false,
            opts.default_code_lang_menubar.as_deref(),
            opts.indent,
        );
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode && !converting_back);
    }
    if cmd == MathBlock {
        let converting_back = enclosing_display_math(text, md, at).is_some();
        let plan = plan_fence_or_math_block(
            text,
            md,
            sel,
            start,
            end,
            nl,
            true,
            None,
            opts.indent,
        );
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode && !converting_back);
    }
    if cmd == Table {
        let plan = plan_table_insert(text, md, selected, start, end, nl, 4, 3);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode);
    }
    if let TableWithSize { rows, cols } = cmd {
        let plan = plan_table_insert(text, md, selected, start, end, nl, rows, cols);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode);
    }
    if cmd == HorizontalRule {
        if literal_or_hr || enclosing_table(text, md, at).is_some() {
            return noop(sel);
        }
        return plan_horizontal_rule(text, start, end, nl);
    }
    if let Alert(kind) = cmd {
        if literal_or_hr || enclosing_table(text, md, at).is_some() {
            return noop(sel);
        }
        let plan = plan_alert(text, md, at, start, end, nl, kind);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode);
    }
    if cmd == InsertFootnote {
        let plan = plan_insert_footnote(text, md, at, start, end, nl);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode);
    }
    if cmd == InsertLinkReference {
        let plan = plan_insert_link_reference(text, md, at, start, end, nl);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode);
    }
    if cmd == InsertToc {
        let plan = plan_insert_toc(text, md, at, start, end, nl);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode);
    }
    if matches!(cmd, Indent | Outdent) {
        if literal_or_hr || enclosing_table(text, md, at).is_some() {
            return EditPlan {
                range: sel.head..sel.head,
                replacement: String::new(),
                selection: sel,
                expand_owner: None,
            };
        }
        return plan_indent_or_outdent(text, sel, start, end, opts, cmd == Outdent);
    }
    if cmd == InsertParagraphBefore {
        return plan_insert_paragraph_before(text, md, at, nl);
    }
    if cmd == InsertParagraphAfter {
        return plan_insert_paragraph_after(text, sel, md, opts, nl);
    }
    if cmd == DeleteBlock {
        return plan_delete_block(text, md, at, nl);
    }
    if cmd == Paragraph {
        if let Some(cb) = enclosing_code_block(text, md, at)
            && cb.fenced
        {
            return plan_fence_or_math_block(
                text,
                md,
                sel,
                start,
                end,
                nl,
                false,
                None,
                opts.indent,
            );
        }
        if enclosing_display_math(text, md, at).is_some() {
            return plan_fence_or_math_block(
                text,
                md,
                sel,
                start,
                end,
                nl,
                true,
                None,
                opts.indent,
            );
        }
    }
    if literal_or_hr || enclosing_table(text, md, at).is_some() {
        return noop(sel);
    }
    if cmd == Quote {
        let was_quoted = selected.is_empty() && enclosing_quote_block(text, md, selected.start).is_some();
        let plan = plan_quote_toggle(text, md, selected, start, end, opts.indent);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode && !was_quoted);
    }
    if matches!(cmd, OrderedList | UnorderedList | TaskList) {
        let kind = match cmd {
            OrderedList => ListItemKind::Ordered,
            UnorderedList => ListItemKind::Unordered,
            TaskList => ListItemKind::Task,
            _ => unreachable!(),
        };
        let (plan, cancelled) = plan_list_format_toggle(text, sel, kind, opts.clone(), nl);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode && !cancelled);
    }

    // Setext 标题（带 `===` / `---` 下划线行）干净转换为目标样式标题或段落，同时清除旧下划线行。
    if let Some(h) = md.headings.iter().find(|h| {
        h.underline.is_some()
            && span_contains_caret(text, &h.range, at)
            && (selected.is_empty() || span_contains_caret(text, &h.range, end_probe))
    }) && let Some(ul) = h.underline.as_ref()
    {
        let setext_start = text[..h.range.start].rfind('\n').map_or(0, |p| p + 1);
        let ul_line_start = text[..ul.start].rfind('\n').map_or(ul.start, |p| p + 1);
        let mut setext_end = ul.end.min(text.len());
        if setext_end > setext_start && text.as_bytes()[setext_end - 1] == b'\r' {
            setext_end -= 1;
        }
        let title_block = text[setext_start..ul_line_start].trim_end_matches(['\r', '\n']);
        let level = h.level as usize;
        let n = match cmd {
            Heading(n) => n.min(6) as usize,
            PromoteHeading => level.saturating_sub(1).max(1),
            DemoteHeading => (level + 1).min(6),
            Paragraph => 0,
            _ => unreachable!(),
        };
        let out = if n == 0 {
            title_block.to_owned()
        } else {
            let first_line = title_block.split('\n').next().unwrap_or(title_block);
            let first_clean = first_line.strip_suffix('\r').unwrap_or(first_line);
            let pre = parse_prefix(first_clean);
            let outer_len = pre.as_ref().map_or(0, |p| p.content);
            let outer_prefix = &first_clean[..outer_len];
            let body = if title_block.contains('\n') {
                title_block
                    .split('\n')
                    .map(|row| {
                        let clean = row.strip_suffix('\r').unwrap_or(row);
                        let p_len = parse_prefix(clean).map_or(0, |p| p.content);
                        clean[p_len..].trim()
                    })
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                first_clean[outer_len..].to_owned()
            };
            format_heading_line(outer_prefix, n, &body, opts.heading_style, nl)
        };
        let plan = replace(setext_start..setext_end, &out);
        return ensure_strict_block_spacing(text, plan, nl, opts.strict_mode && n > 0);
    }

    let value = &text[start..end];
    let mut result = String::new();
    let mut any_heading = false;
    for (idx, row) in value.split('\n').enumerate() {
        if idx > 0 {
            result.push('\n');
        }
        let cr = if row.ends_with('\r') { "\r" } else { "" };
        let line = row.strip_suffix('\r').unwrap_or(row);
        // 保留引用/列表外层前缀（如 `> `、`- `），仅转换内容区的标题级别。
        let pre = parse_prefix(line);
        let outer_len = pre.as_ref().map_or(0, |p| p.content);
        let outer_prefix = &line[..outer_len];
        let inner = &line[outer_len..];
        let level = inner.bytes().take_while(|b| *b == b'#').count();
        let level = if level <= 6 && inner.as_bytes().get(level) == Some(&b' ') {
            level
        } else {
            0
        };
        let body = if level > 0 {
            strip_atx_closing_hashes(&inner[level + 1..])
        } else {
            inner
        };
        let n = match cmd {
            Heading(n) => n.min(6) as usize,
            PromoteHeading => {
                if level == 0 {
                    1
                } else {
                    level.saturating_sub(1).max(1)
                }
            }
            DemoteHeading => (level + 1).min(6),
            Paragraph => 0,
            _ => unreachable!(),
        };
        if n > 0 {
            any_heading = true;
        }
        result.push_str(&format_heading_line(
            outer_prefix,
            n,
            body,
            opts.heading_style,
            nl,
        ));
        result.push_str(cr);
    }
    let plan = replace(start..end, &result);
    ensure_strict_block_spacing(text, plan, nl, opts.strict_mode && any_heading)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_insert_keeps_the_quoted_list_item() {
        let text = "> - item";
        let (output, selection) = apply(text, Selection::caret(text.len()), FormatCmd::CodeFence);
        let markdown = Markdown::parse(&output);
        assert_eq!(markdown.quotes.len(), 1, "{output:?}");
        assert_eq!(markdown.code_blocks.len(), 1, "{output:?}");
        assert!(markdown.code_blocks[0].close_line.is_some());
        assert_eq!(markdown.item_depth(selection.head), 1, "{output:?}");
    }

    #[test]
    fn converting_nested_math_keeps_quote_and_list_prefixes() {
        let text = "> - ```\n>   x\n>   ```";
        let caret = Selection::caret("> - ```\n>   ".len());
        let (math, selection) = apply(text, caret, FormatCmd::MathBlock);
        assert_eq!(math, "> - $$\n>   x\n>   $$");
        assert_eq!(Markdown::parse(&math).math.len(), 1);
        assert_eq!(apply(&math, selection, FormatCmd::MathBlock).0, "> - x");
        assert_eq!(apply(&math, selection, FormatCmd::CodeFence).0, text);
    }

    fn apply(text: &str, sel: Selection, cmd: FormatCmd) -> (String, Selection) {
        let md = Markdown::parse(text);
        let plan = plan_format(text, sel, &md, cmd);
        let mut out = text.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection)
    }

    fn apply_live(text: &str, sel: Selection, cmd: FormatCmd) -> (String, Selection) {
        let caret_line = text[..sel.head].bytes().filter(|&b| b == b'\n').count();
        let md = Markdown::parse_live(text, crate::MarkdownOptions::default(), Some(caret_line));
        let plan = plan_format(text, sel, &md, cmd);
        let mut out = text.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection)
    }

    #[test]
    fn task_list_converts_and_toggles_with_other_lists() {
        let (out, _) = apply("待办", Selection::caret(0), FormatCmd::TaskList);
        assert_eq!(out, "- [ ] 待办");

        // 任务列表再次触发则取消列表。
        let (out, _) = apply("- [ ] 待办", Selection::caret(6), FormatCmd::TaskList);
        assert_eq!(out, "待办");
        let (out, _) = apply("- [x] 完成", Selection::caret(6), FormatCmd::TaskList);
        assert_eq!(out, "完成");

        // 无序/有序列表与任务列表互转。
        let (out, _) = apply("- 项", Selection::caret(2), FormatCmd::TaskList);
        assert_eq!(out, "- [ ] 项");
        let (out, _) = apply("1. 项", Selection::caret(3), FormatCmd::TaskList);
        assert_eq!(out, "- [ ] 项");
        let (out, _) = apply("- [ ] 项", Selection::caret(6), FormatCmd::UnorderedList);
        assert_eq!(out, "- 项");
        let (out, _) = apply("- [ ] 项", Selection::caret(6), FormatCmd::OrderedList);
        assert_eq!(out, "1. 项");
    }

    #[test]
    fn horizontal_rule_avoids_setext_heading() {
        let (out, sel) = apply("", Selection::caret(0), FormatCmd::HorizontalRule);
        assert_eq!(out, "---\n\n");
        assert_eq!(sel, Selection::caret(out.len()));

        let (out, _) = apply("正文\n", Selection::caret("正文\n".len()), FormatCmd::HorizontalRule);
        assert_eq!(out, "正文\n\n---\n\n");

        let (out, _) = apply("正文", Selection::caret(0), FormatCmd::HorizontalRule);
        assert_eq!(out, "正文\n\n---\n\n");
    }

    #[test]
    fn alert_inserts_switches_and_toggles() {
        // 空行插入警告块并将光标放入正文行。
        let (out, sel) = apply("", Selection::caret(0), FormatCmd::Alert(AlertKind::Note));
        assert_eq!(out, "> [!NOTE]\n> ");
        assert_eq!(sel, Selection::caret(out.len()));

        // 普通段落包裹为警告块。
        let (out, _) = apply("提醒内容", Selection::caret(0), FormatCmd::Alert(AlertKind::Tip));
        assert_eq!(out, "> [!TIP]\n> 提醒内容");

        // 已有警告块切换类型。
        let tip = "> [!TIP]\n> 提醒内容";
        let (out, _) = apply(
            tip,
            Selection::caret(tip.find("提醒").unwrap()),
            FormatCmd::Alert(AlertKind::Warning),
        );
        assert_eq!(out, "> [!WARNING]\n> 提醒内容");

        // 再次点击同类型移除 `[!WARNING]` 头行。
        let warn = "> [!WARNING]\n> 提醒内容";
        let (out, _) = apply(
            warn,
            Selection::caret(warn.find("提醒").unwrap()),
            FormatCmd::Alert(AlertKind::Warning),
        );
        assert_eq!(out, "> 提醒内容");

        // 普通引用升级为警告块。
        let (out, _) = apply("> 引用文本", Selection::caret(2), FormatCmd::Alert(AlertKind::Caution));
        assert_eq!(out, "> [!CAUTION]\n> 引用文本");
    }

    #[test]
    fn insert_paragraph_before_and_after_top_blocks() {
        let (out, sel) = apply("# 标题", Selection::caret(2), FormatCmd::InsertParagraphBefore);
        assert_eq!(out, "\n\n# 标题");
        assert_eq!(sel, Selection::caret(0));

        let (out, sel) = apply("# 标题", Selection::caret(2), FormatCmd::InsertParagraphAfter);
        assert_eq!(out, "# 标题\n\n");
        assert_eq!(sel, Selection::caret(out.len()));

        // 多行代码块下方插入段落时跳过整块而不是插进代码中间。
        let code = "```rust\nlet a = 1;\n```\n\n下一段";
        let (out, sel) = apply(code, Selection::caret(10), FormatCmd::InsertParagraphAfter);
        assert_eq!(out, "```rust\nlet a = 1;\n```\n\n\n下一段");
        assert_eq!(sel, Selection::caret("```rust\nlet a = 1;\n```\n\n".len()));

        // 有序/无序/嵌套列表内按 Ctrl+Enter（InsertParagraphAfter）在列表下方新建独立段落块，
        // 且无论列表处于文末、后接单换行、后接空段还是后接下一块，光标均落在可见的顶层 Empty 段落（item_depth == 0）。
        for (src, caret_probe) in [
            ("- 第一项", "第一项"),
            ("- 第一项\n", "第一项"),
            ("- 第一项\n\n", "第一项"),
            ("- 第一项\n- 第二项\n\n下一段", "第一项"),
            ("1. 第一项\n2. 第二项\n下一段", "第一项"),
            ("- 一级\n  - 二级\n    - 三级\n      - 四级\n\n后文", "四级"),
        ] {
            let at = src.find(caret_probe).unwrap();
            let (out, sel) = apply(src, Selection::caret(at), FormatCmd::InsertParagraphAfter);
            let doc = crate::Document::new(&out);
            let md = Markdown::parse(&out);
            let tree = crate::BlockTree::build(&out, &md);
            let line = doc.line_at(sel.head);
            assert!(
                !crate::blocks::is_live_separator_blank_line(
                    |l| doc.is_blank_line(l),
                    line,
                    doc.line_count(),
                ),
                "InsertParagraphAfter 光标不应落在隐藏分隔空行: src={src:?} out={out:?} sel={sel:?} line={line}"
            );
            assert!(
                tree.items
                    .iter()
                    .any(|b| b.kind == crate::TopBlockKind::Empty && b.first_line == line),
                "InsertParagraphAfter 必须在 BlockTree 中生成光标所在可见 Empty 块: src={src:?} out={out:?} line={line}"
            );
            let ls = doc.line_start(line);
            let le = doc.line_end(line);
            assert_eq!(
                md.item_depth_on_line(ls, &doc.slice(ls..le)),
                0,
                "Ctrl+Enter 新建段落块应脱离列表缩进: src={src:?} out={out:?} line={line}"
            );
        }
    }

    #[test]
    fn delete_block_removes_multiline_blocks_and_collapses_gaps() {
        // 中间代码块整体删除并收拢空行。
        let doc = "前段\n\n```rust\nfn main() {}\n```\n\n后段";
        let caret_in_code = doc.find("main").unwrap();
        let (out, sel) = apply(doc, Selection::caret(caret_in_code), FormatCmd::DeleteBlock);
        assert_eq!(out, "前段\n\n后段");
        assert_eq!(sel, Selection::caret("前段\n\n".len()));

        // 首块删除后光标落到文首。
        let (out, sel) = apply("# 首块\n\n正文", Selection::caret(2), FormatCmd::DeleteBlock);
        assert_eq!(out, "正文");
        assert_eq!(sel, Selection::caret(0));

        // 末块删除后向前收拢空行。
        let (out, sel) = apply("前段\n\n> 引用\n> 第二行", Selection::caret(10), FormatCmd::DeleteBlock);
        assert_eq!(out, "前段");
        assert_eq!(sel, Selection::caret("前段".len()));

        // 唯一块删除后清空文档。
        let (out, sel) = apply("| A | B |\n| --- | --- |\n| 1 | 2 |", Selection::caret(4), FormatCmd::DeleteBlock);
        assert_eq!(out, "");
        assert_eq!(sel, Selection::caret(0));
    }

    #[test]
    fn literal_blocks_block_inline_and_list_injections() {
        let code = "```rust\nlet x = 1;\n```";
        let at = code.find("let").unwrap();
        for cmd in [
            FormatCmd::Bold,
            FormatCmd::Italic,
            FormatCmd::Code,
            FormatCmd::Link,
            FormatCmd::Quote,
            FormatCmd::OrderedList,
            FormatCmd::HorizontalRule,
            FormatCmd::ClearFormat,
        ] {
            let (out, _) = apply(code, Selection::caret(at), cmd);
            assert_eq!(out, code, "代码块内不应被 {:?} 注入语法", cmd);
        }

        let math = "$$\nx + y\n$$";
        let math_at = math.find("x").unwrap();
        let (out, _) = apply(math, Selection::caret(math_at), FormatCmd::Bold);
        assert_eq!(out, math);
    }

    #[test]
    fn code_and_math_blocks_toggle_convert_and_split_cleanly() {
        // 非空段落拆块插入代码块，不吞掉原段落。
        let (out, sel) = apply("正文段落", Selection::caret(3), FormatCmd::CodeFence);
        assert_eq!(out, "正文段落\n\n```\n\n```");
        assert_eq!(sel, Selection::caret("正文段落\n\n```\n".len()));

        // 代码块转公式块。
        let (out, _) = apply(&out, sel, FormatCmd::MathBlock);
        assert_eq!(out, "正文段落\n\n$$\n\n$$");

        // 已在公式块中再次触发则切回段落。
        let math = "$$\na + b\n$$";
        let (out, _) = apply(math, Selection::caret(3), FormatCmd::MathBlock);
        assert_eq!(out, "a + b");

        // 已在代码块中再次触发切回段落。
        let code = "```\nfn f() {}\n```";
        let (out, _) = apply(code, Selection::caret(5), FormatCmd::CodeFence);
        assert_eq!(out, "fn f() {}");
    }

    #[test]
    fn table_with_size_splits_nonempty_line_and_avoids_nesting() {
        let (out, sel) = apply(
            "前文",
            Selection::caret("前文".len()),
            FormatCmd::TableWithSize { rows: 3, cols: 3 },
        );
        assert_eq!(
            out,
            "前文\n\n|  |  |  |\n| --- | --- | --- |\n|  |  |  |\n|  |  |  |"
        );
        assert_eq!(sel, Selection::caret("前文\n\n| ".len()));

        // 表格内不再嵌套，改为在表格后新建。
        let tbl = "| A | B |\n| --- | --- |\n| 1 | 2 |";
        let (out, _) = apply(
            tbl,
            Selection::caret(tbl.find('1').unwrap()),
            FormatCmd::TableWithSize { rows: 2, cols: 2 },
        );
        assert_eq!(out, "| A | B |\n| --- | --- |\n| 1 | 2 |\n\n|  |  |\n| --- | --- |\n|  |  |");
    }

    #[test]
    fn quote_and_contiguous_list_toggle_whole_blocks() {
        // 多行引用（含 Alert 首行）折叠选区点击 Quote 整块取消。
        let alert = "> [!NOTE]\n> 第一行\n>\n> 第二行";
        let (out, _) = apply(alert, Selection::caret(alert.find("第一").unwrap()), FormatCmd::Quote);
        assert_eq!(out, "第一行\n\n第二行");

        // 连续列表整组转为有序列表，再点击取消整组列表。
        let ul = "- 甲\n- 乙\n- 丙";
        let (out, _) = apply(ul, Selection::caret(ul.find('乙').unwrap()), FormatCmd::OrderedList);
        assert_eq!(out, "1. 甲\n2. 乙\n3. 丙");
        let (out, _) = apply(&out, Selection::caret(out.find('乙').unwrap()), FormatCmd::OrderedList);
        assert_eq!(out, "甲\n\n乙\n\n丙");

        // 引用内标题转换保留 `> ` 前缀。
        let (out, _) = apply("> 引用标题", Selection::caret(5), FormatCmd::Heading(2));
        assert_eq!(out, "> ## 引用标题");
    }

    #[test]
    fn span_contains_caret_avoids_off_by_one_after_blocks() {
        // 标题后的下一行行首不再误判在标题内。
        let heading_doc = "# 标题\n下一行";
        let md = Markdown::parse(heading_doc);
        let next_start = heading_doc.find("下一行").unwrap();
        assert!(span_contains_caret(heading_doc, &md.headings[0].range, 2));
        assert!(!span_contains_caret(heading_doc, &md.headings[0].range, next_start));

        // 水平分割线后的下一行行首不禁用行内/块级格式。
        let rule_doc = "---\n下一行";
        let md = Markdown::parse(rule_doc);
        let next_start = rule_doc.find("下一行").unwrap();
        assert!(is_in_literal_or_hr(rule_doc, &md, 1));
        assert!(!is_in_literal_or_hr(rule_doc, &md, next_start));
        let (out, _) = apply(rule_doc, Selection::caret(next_start), FormatCmd::Bold);
        assert_eq!(out, "---\n**下一行**");

        // 公式块后的下一行行首不禁用格式。
        let math_doc = "$$\nx + y\n$$\n下一行";
        let md = Markdown::parse(math_doc);
        let next_start = math_doc.find("下一行").unwrap();
        assert!(is_in_literal_or_hr(math_doc, &md, 3));
        assert!(!is_in_literal_or_hr(math_doc, &md, next_start));

        // 表格后的下一行行首不再误判在表格内。
        let tbl_doc = "| A | B |\n| --- | --- |\n| 1 | 2 |\n\n下一行";
        let md = Markdown::parse(tbl_doc);
        let next_start = tbl_doc.find("下一行").unwrap();
        assert!(enclosing_table(tbl_doc, &md, 4).is_some());
        assert!(enclosing_table(tbl_doc, &md, next_start).is_none());

        // 引用块后的下一行行首不再误判在引用块内。
        let quote_doc = "> 引用\n\n下一行";
        let md = Markdown::parse(quote_doc);
        let next_start = quote_doc.find("下一行").unwrap();
        assert!(enclosing_quote_block(quote_doc, &md, 2).is_some());
        assert!(enclosing_quote_block(quote_doc, &md, next_start).is_none());

        // Front Matter 后的正文行首不被误判在 Front Matter 内。
        let fm_doc = "---\ntitle: demo\n---\n正文";
        let md = Markdown::parse(fm_doc);
        let body_start = fm_doc.find("正文").unwrap();
        assert!(is_in_literal_or_hr(fm_doc, &md, 4));
        assert!(!is_in_literal_or_hr(fm_doc, &md, body_start));

        // 文档末尾无换行符时，末尾偏移仍属于当前块。
        let eof_rule = "---";
        let md = Markdown::parse(eof_rule);
        assert!(is_in_literal_or_hr(eof_rule, &md, eof_rule.len()));
    }

    #[test]
    fn crlf_block_formats_and_insertions_preserve_line_endings() {
        let assert_valid_crlf = |s: &str, sel: Selection| {
            // 不允许出现孤立 `\r` 或光标落在 `\r|\n` 之间。
            for (i, b) in s.bytes().enumerate() {
                if b == b'\r' {
                    assert_eq!(s.as_bytes().get(i + 1), Some(&b'\n'), "存在被劈开的 CRLF: {s:?}");
                }
            }
            let pos = sel.head;
            assert!(
                !(pos > 0
                    && s.as_bytes().get(pos - 1) == Some(&b'\r')
                    && s.as_bytes().get(pos) == Some(&b'\n')),
                "光标落入了 \\r|\\n 之间: pos={pos}, text={s:?}"
            );
        };

        let doc = "正文\r\n下段";
        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::Heading(2));
        assert_eq!(out, "## 正文\r\n下段");
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(&out, Selection::caret(3), FormatCmd::Paragraph);
        assert_eq!(out, "正文\r\n下段");
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::Quote);
        assert_eq!(out, "> 正文\r\n下段");
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::HorizontalRule);
        assert_eq!(out, "正文\r\n\r\n---\r\n\r\n\r\n\r\n下段");
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::CodeFence);
        assert_eq!(out, "正文\r\n\r\n```\r\n\r\n```\r\n下段");
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::MathBlock);
        assert_eq!(out, "正文\r\n\r\n$$\r\n\r\n$$\r\n下段");
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(
            doc,
            Selection::caret(0),
            FormatCmd::TableWithSize { rows: 2, cols: 2 },
        );
        assert_eq!(out, "正文\r\n\r\n|  |  |\r\n| --- | --- |\r\n|  |  |\r\n下段");
        assert_valid_crlf(&out, sel);

        // CRLF 连续列表整组转换不断裂且保留原行光标。
        let list_doc = "- 甲\r\n- 乙\r\n- 丙";
        let at_yi = list_doc.find('乙').unwrap();
        let (out, sel) = apply(list_doc, Selection::caret(at_yi), FormatCmd::OrderedList);
        assert_eq!(out, "1. 甲\r\n2. 乙\r\n3. 丙");
        assert_eq!(sel, Selection::caret(out.find('乙').unwrap()));
        assert_valid_crlf(&out, sel);
    }

    #[test]
    fn inline_format_avoids_hidden_block_prefixes_and_toggles_empty_delimiters() {
        // 光标落在隐藏块级前缀内时，行内格式自动推进到正文起点。
        let (out, _) = apply("# 标题", Selection::caret(0), FormatCmd::Bold);
        assert_eq!(out, "# **标题**");
        let (out, _) = apply("> 文本", Selection::caret(0), FormatCmd::Italic);
        assert_eq!(out, "> *文本*");
        let (out, _) = apply("- 列表", Selection::caret(0), FormatCmd::Code);
        assert_eq!(out, "- `列表`");
        let (out, _) = apply("1. 有序", Selection::caret(1), FormatCmd::Bold);
        assert_eq!(out, "1. **有序**");
        let (out, _) = apply("- [ ] 任务", Selection::caret(2), FormatCmd::Bold);
        assert_eq!(out, "- [ ] **任务**");
        let (out, sel) = apply("# ", Selection::caret(0), FormatCmd::Bold);
        assert_eq!(out, "# ****");
        assert_eq!(sel, Selection::caret(4));

        // 空行点击同类行内按钮两次：首次插入空定界符，二次直接取消（按当前编辑行语义解析）。
        for (cmd, expected_open, expected_caret) in [
            (FormatCmd::Bold, "****", 2usize),
            (FormatCmd::Italic, "**", 1usize),
            (FormatCmd::Code, "``", 1usize),
            (FormatCmd::Underline, "<u></u>", 3usize),
            (FormatCmd::Strike, "~~~~", 2usize),
            (FormatCmd::Highlight, "====", 2usize),
            (FormatCmd::Superscript, "^^", 1usize),
            (FormatCmd::Subscript, "~~", 1usize),
            (FormatCmd::Link, "[]()", 3usize),
        ] {
            let (inserted, sel1) = apply_live("", Selection::caret(0), cmd);
            assert_eq!(inserted, expected_open, "{cmd:?} 首次空行插入不符");
            assert_eq!(sel1, Selection::caret(expected_caret), "{cmd:?} 首次光标落点不符");
            let (canceled, sel2) = apply_live(&inserted, sel1, cmd);
            assert_eq!(canceled, "", "{cmd:?} 空定界符再次点击应取消");
            assert_eq!(sel2, Selection::caret(0), "{cmd:?} 取消后光标应回原点");
        }

        // 在空加粗 `**|**` 中点击斜体，不应误删加粗星号，而是叠加为 `***|***`。
        let (out, sel) = apply_live("****", Selection::caret(2), FormatCmd::Italic);
        assert_eq!(out, "******");
        assert_eq!(sel, Selection::caret(3));
    }

    #[test]
    fn list_conversion_preserves_quotes_unifies_mixed_selection_and_tracks_caret() {
        // 引用行转各类列表保留 `> ` 前缀。
        let (out, _) = apply("> 文本", Selection::caret(2), FormatCmd::UnorderedList);
        assert_eq!(out, "> - 文本");
        let (out, _) = apply("> 文本", Selection::caret(2), FormatCmd::OrderedList);
        assert_eq!(out, "> 1. 文本");
        let (out, _) = apply("> 文本", Selection::caret(2), FormatCmd::TaskList);
        assert_eq!(out, "> - [ ] 文本");

        // 混合选区先统一为目标列表类型，再次点击才批量取消。
        let mixed = "- 甲\n普通行";
        let sel_all = Selection {
            anchor: 0,
            head: mixed.len(),
        };
        let (unified, _) = apply(mixed, sel_all, FormatCmd::UnorderedList);
        assert_eq!(unified, "- 甲\n- 普通行");
        let sel_unified = Selection {
            anchor: 0,
            head: unified.len(),
        };
        let (cleared, _) = apply(&unified, sel_unified, FormatCmd::UnorderedList);
        assert_eq!(cleared, "甲\n\n普通行");

        // 混合任务列表统一时保留已有任务勾选态 `[x]`。
        let mixed_task = "- [x] 已完成\n- 待办";
        let (unified_task, _) = apply(
            mixed_task,
            Selection {
                anchor: 0,
                head: mixed_task.len(),
            },
            FormatCmd::TaskList,
        );
        assert_eq!(unified_task, "- [x] 已完成\n- [ ] 待办");
        let (cleared_task, _) = apply(
            &unified_task,
            Selection {
                anchor: 0,
                head: unified_task.len(),
            },
            FormatCmd::TaskList,
        );
        assert_eq!(cleared_task, "已完成\n\n待办");

        // 跨空行多行选区转有序列表时保留空行并连续编号。
        let with_blank = "- 甲\n\n普通行";
        let (ordered, _) = apply(
            with_blank,
            Selection {
                anchor: 0,
                head: with_blank.len(),
            },
            FormatCmd::OrderedList,
        );
        assert_eq!(ordered, "1. 甲\n\n2. 普通行");

        // 连续列表整组转换保留原光标所在行与行内偏移。
        let ul = "- 甲\n- 乙丙\n- 丁";
        let caret_after_yi = ul.find('丙').unwrap();
        let (ol, sel) = apply(ul, Selection::caret(caret_after_yi), FormatCmd::OrderedList);
        assert_eq!(ol, "1. 甲\n2. 乙丙\n3. 丁");
        assert_eq!(sel, Selection::caret(ol.find('丙').unwrap()));
        let (plain, sel2) = apply(&ol, sel, FormatCmd::OrderedList);
        assert_eq!(plain, "甲\n\n乙丙\n\n丁");
        assert_eq!(sel2, Selection::caret(plain.find('丙').unwrap()));
    }

    #[test]
    fn setext_heading_converts_cleanly_to_atx_and_paragraph() {
        let h1 = "一级标题\n===";
        let (out, _) = apply(h1, Selection::caret(0), FormatCmd::Paragraph);
        assert_eq!(out, "一级标题");

        let (out, _) = apply(h1, Selection::caret(3), FormatCmd::Heading(2));
        assert_eq!(out, "## 一级标题");

        let h2 = "二级标题\n---";
        let (out, _) = apply(h2, Selection::caret(0), FormatCmd::PromoteHeading);
        assert_eq!(out, "# 二级标题");

        let crlf_h1 = "标题\r\n===\r\n正文";
        let (out, _) = apply(crlf_h1, Selection::caret(0), FormatCmd::Paragraph);
        assert_eq!(out, "标题\r\n正文");
        let (out, _) = apply(crlf_h1, Selection::caret(0), FormatCmd::Heading(3));
        assert_eq!(out, "### 标题\r\n正文");
    }

    #[test]
    fn insert_footnote_link_ref_and_toc_work_on_empty_and_nonempty_lines() {
        // 空行直接原地插入脚注、链接引用与内容目录。
        let (out, sel) = apply("", Selection::caret(0), FormatCmd::InsertFootnote);
        assert_eq!(out, "[^1]: ");
        assert_eq!(sel, Selection::caret(out.len()));

        // 已有 [^1] 与 [^2] 时自动递增到 [^3]。
        let doc = "正文[^1]\n\n[^1]: 一\n\n[^2]: 二";
        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::InsertFootnote);
        assert!(out.contains("\n\n[^3]: "));
        assert_eq!(sel, Selection::caret(out.find("[^3]: ").unwrap() + "[^3]: ".len()));

        let (out, sel) = apply("", Selection::caret(0), FormatCmd::InsertLinkReference);
        assert_eq!(out, "[label]: url");
        assert_eq!(&out[sel.range()], "label");

        let (out, sel) = apply("段落内容", Selection::caret(3), FormatCmd::InsertToc);
        assert_eq!(out, "段落内容\n\n[TOC]");
        assert_eq!(sel, Selection::caret(out.len()));
    }

    #[test]
    fn indent_and_outdent_support_lists_and_quotes() {
        // 列表行透传 list::plan_list_indent / plan_list_outdent 的冒烟往返（细粒度规则归 list 单测）。
        let two = "- 父项\n- 子项";
        let at_child = two.find("子项").unwrap();
        let (out, sel) = apply(two, Selection::caret(at_child), FormatCmd::Indent);
        assert_eq!(out, "- 父项\n  - 子项");
        let (out, _) = apply(&out, sel, FormatCmd::Outdent);
        assert_eq!(out, "- 父项\n- 子项");

        let (out, _) = apply("> 引用文本", Selection::caret(2), FormatCmd::Indent);
        assert_eq!(out, "> > 引用文本");
        let (out, _) = apply(&out, Selection::caret(4), FormatCmd::Outdent);
        assert_eq!(out, "> 引用文本");
        let (out, _) = apply(&out, Selection::caret(2), FormatCmd::Outdent);
        assert_eq!(out, "引用文本");

        // 普通段落：Indent 无操作（不插入空格），Outdent 剥离行首 `\t` 或 1–2 空格（对齐 Typora lessIndent）。
        let (out, _) = apply("普通段落", Selection::caret(3), FormatCmd::Indent);
        assert_eq!(out, "普通段落");
        let (out, sel) = apply("  带缩进段落", Selection::caret(5), FormatCmd::Outdent);
        assert_eq!(out, "带缩进段落");
        assert_eq!(sel, Selection::caret(3));
        let tab_para = "首行\n\t制表符续行";
        let at_tab = tab_para.find("制表符").unwrap() + "制".len();
        let (out, sel) = apply(tab_para, Selection::caret(at_tab), FormatCmd::Outdent);
        assert_eq!(out, "首行\n制表符续行");
        assert_eq!(sel, Selection::caret(at_tab - 1));
    }

    #[test]
    fn code_and_math_format_commands_preserve_list_and_quote_indentation() {
        // 空列表项 `- ` 插入代码块/公式块：同行标准 CommonMark。
        let (out, caret) = apply("- ", Selection::caret(2), FormatCmd::CodeFence);
        assert_eq!(out, "- ```\n  \n  ```");
        assert_eq!(caret, Selection::caret("- ```\n  ".len()));

        let (out, caret) = apply("- ", Selection::caret(2), FormatCmd::MathBlock);
        assert_eq!(out, "- $$\n  \n  $$");
        assert_eq!(caret, Selection::caret("- $$\n  ".len()));

        // 非空列表项 `- item` 插入代码块：在下方按续行缩进插入，不截断列表。
        let (out, caret) = apply("- item", Selection::caret(6), FormatCmd::CodeFence);
        assert_eq!(out, "- item\n\n  ```\n  \n  ```");
        assert_eq!(caret, Selection::caret("- item\n\n  ```\n  ".len()));

        // L2 缩进空续行插入代码块与公式块：保留 4 空格缩进。
        let cont = "- a\n  - b\n    ";
        let (out, caret) = apply(cont, Selection::caret(cont.len()), FormatCmd::CodeFence);
        assert_eq!(out, "- a\n  - b\n    ```\n    \n    ```");
        assert_eq!(caret, Selection::caret("- a\n  - b\n    ```\n    ".len()));

        let (out, caret) = apply(cont, Selection::caret(cont.len()), FormatCmd::MathBlock);
        assert_eq!(out, "- a\n  - b\n    $$\n    \n    $$");
        assert_eq!(caret, Selection::caret("- a\n  - b\n    $$\n    ".len()));
    }

    #[test]
    fn noop_format_commands_never_delete_selection_or_corrupt_head() {
        // 1. 纯文本选区执行 ClearFormat：必须是真正的 no-op，不能删除选区或越界。
        let plain = "hello world";
        let sel = Selection { anchor: 0, head: plain.len() };
        let (out, next) = apply(plain, sel, FormatCmd::ClearFormat);
        assert_eq!(out, plain);
        assert_eq!(next, sel);

        // 2. 代码块内有非空选区执行行内/块级/清除格式/水平线/Alert：全部保留原文与选区。
        let code = "```rust\nlet x = 1;\n```";
        let s = code.find("let x").unwrap();
        let e = code.find(';').unwrap() + 1;
        let code_sel = Selection { anchor: s, head: e };
        for cmd in [
            FormatCmd::Bold,
            FormatCmd::ClearFormat,
            FormatCmd::HorizontalRule,
            FormatCmd::Alert(AlertKind::Note),
            FormatCmd::Heading(2),
            FormatCmd::Quote,
            FormatCmd::UnorderedList,
        ] {
            let (out, next) = apply(code, code_sel, cmd);
            assert_eq!(out, code, "cmd={cmd:?} unexpectedly modified code block");
            assert_eq!(next, code_sel, "cmd={cmd:?} unexpectedly moved selection");
        }

        // 3. 表格内有选区执行 CodeFence / MathBlock / HorizontalRule / Alert / Heading：不得删字。
        let table = "| a | b |\n| --- | --- |\n| foo | bar |";
        let ts = table.find("foo").unwrap();
        let table_sel = Selection { anchor: ts, head: ts + 3 };
        for cmd in [
            FormatCmd::CodeFence,
            FormatCmd::MathBlock,
            FormatCmd::HorizontalRule,
            FormatCmd::Alert(AlertKind::Tip),
            FormatCmd::Heading(1),
        ] {
            let (out, next) = apply(table, table_sel, cmd);
            assert_eq!(out, table, "cmd={cmd:?} unexpectedly modified table");
            assert_eq!(next, table_sel, "cmd={cmd:?} unexpectedly moved selection");
        }
    }

    #[test]
    fn horizontal_rule_and_insert_paragraph_before_always_land_on_visible_line() {
        let assert_visible = |text: &str, caret: usize, label: &str| {
            let doc = crate::Document::new(text);
            let line = doc.line_at(caret);
            assert!(
                !crate::blocks::is_live_separator_blank_line(
                    |i| doc.line(i).1.trim().is_empty(),
                    line,
                    doc.line_count(),
                ),
                "{label}: caret={caret} line={line} hidden in {text:?}"
            );
        };

        // 水平线插入在紧邻下一非空行的段落后，落点必须可见。
        let (out, sel) = apply("Hello\nWorld", Selection::caret(5), FormatCmd::HorizontalRule);
        assert_visible(&out, sel.head, "hr_before_non_empty");

        // InsertParagraphBefore 在奇数空行前插入时，落点必须可见。
        for (label, text, needle) in [
            ("odd_between", "A\n\n\nB", "B"),
            ("odd_bof", "\n\n\nB", "B"),
            ("single_between", "A\nB", "B"),
        ] {
            let at = text.find(needle).unwrap();
            let (out, sel) = apply(text, Selection::caret(at), FormatCmd::InsertParagraphBefore);
            assert_visible(&out, sel.head, label);
        }
    }
}
