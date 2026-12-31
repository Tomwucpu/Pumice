//! 行内与块级格式化命令状态机。

use super::{
    EditOptions, EditPlan, edit, effective_newline, inline::strip_inline_format_slice,
    next_line_is_non_empty, noop, plan_visible_blank_paragraph_before, replace, wrap,
    wrapped_block::{plan_delete_wrapped_block, wrapped_block_at},
};
use crate::list::ops::{
    plan_delete_list_item, plan_delete_quote_paragraph, plan_insert_list_subparagraph,
    plan_insert_quote_paragraph, plan_list_format_toggle,
};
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

/// 按给定行区间内每行的字节增量 `(line_start, old_prefix_len, new_prefix_len)` 精确映射选区。
fn map_offset_with_rewrites(off: usize, rewrites: &[(usize, usize, usize, usize)]) -> usize {
    let mut delta: isize = 0;
    for &(line_start, line_end, old_pre, new_pre) in rewrites {
        if off < line_start {
            break;
        }
        let step = new_pre as isize - old_pre as isize;
        if off <= line_end {
            let rel = off - line_start;
            let mapped = if rel >= old_pre {
                (off as isize + delta + step).max(0) as usize
            } else {
                (line_start as isize + delta + rel.min(new_pre) as isize).max(0) as usize
            };
            return mapped;
        }
        delta += step;
    }
    (off as isize + delta).max(0) as usize
}

/// 拆分插入时的容器上下文（保留引用前缀与列表续行缩进）。
struct InsertContainer {
    /// 列表项首行空内容时保留的原行首标记（如 `"- "`）；普通段落/非空续行为空。
    empty_item_open: String,
    /// 新块各行与后半段续行的前导前缀（如 `"> "` 或 `"  "`）。
    cont_indent: String,
    /// 块前后空分隔行（顶层/列表为 `""`，引用内为 `">"`）。
    sep_line: String,
    /// 当前行可供拆分的可编辑正文起始字节偏移。
    content_start: usize,
    /// 当前行是否处于容器内（引用或列表）。
    in_container: bool,
}

fn insert_container_context(
    text: &str,
    md: &Markdown,
    start: usize,
    end: usize,
    indent_opts: IndentOptions,
) -> InsertContainer {
    let value = &text[start..end];
    if let Some(pre) = parse_prefix(value) {
        if !pre.marker.is_empty() {
            let cont_indent = pre.item_continuation_indent(indent_opts);
            let sep_line = pre.quote.trim_end().to_owned();
            let empty_item = pre.task.is_none() && pre.is_empty_item(value);
            return InsertContainer {
                empty_item_open: if empty_item {
                    value[..pre.content].to_owned()
                } else {
                    String::new()
                },
                cont_indent,
                sep_line,
                content_start: start + pre.body_start(),
                in_container: true,
            };
        }
        if !pre.quote.is_empty() {
            let prefix = format!("{}{}", pre.quote, pre.indent);
            let sep_line = pre.quote.trim_end().to_owned();
            return InsertContainer {
                empty_item_open: String::new(),
                cont_indent: prefix.clone(),
                sep_line,
                content_start: start + prefix.len(),
                in_container: true,
            };
        }
    }
    let ws_len = value
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let cur_indent = &value[..ws_len];
    let owns_list = !cur_indent.is_empty()
        && super::enter::find_owning_list_item(text, md, start, value, "", cur_indent).is_some();
    if owns_list {
        return InsertContainer {
            empty_item_open: String::new(),
            cont_indent: cur_indent.to_owned(),
            sep_line: String::new(),
            content_start: start + ws_len,
            in_container: true,
        };
    }
    InsertContainer {
        empty_item_open: String::new(),
        cont_indent: String::new(),
        sep_line: String::new(),
        content_start: start,
        in_container: false,
    }
}

/// 将多行块文本每行前补齐 `prefix`（首行可按需跳过）。
fn prefix_block_lines(block: &str, prefix: &str, nl: &str, skip_first: bool) -> String {
    if prefix.is_empty() {
        return block.to_owned();
    }
    let mut out = String::with_capacity(block.len() + prefix.len() * 4);
    for (idx, line) in block.split(nl).enumerate() {
        if idx > 0 {
            out.push_str(nl);
        }
        if idx > 0 || !skip_first {
            out.push_str(prefix);
        }
        out.push_str(line);
    }
    out
}

/// 统一「光标处拆分 + 容器缩进继承」块级插入原语（对标 Typora 1.14.18 `Stylize.insertBlock`）。
///
/// 返回完整 `EditPlan`，`block_caret_rel` 是目标光标相对**新块首字节**的偏移（为 `None` 时落在块尾或后段起点）。
#[allow(clippy::too_many_arguments)]
fn plan_split_block_insert(
    text: &str,
    md: &Markdown,
    selected: Span,
    start: usize,
    end: usize,
    nl: &str,
    indent_opts: IndentOptions,
    raw_block: &str,
    block_caret_rel: Option<usize>,
    place_after_in_after_para: bool,
    keep_first_line_open_prefix: bool,
) -> EditPlan {
    let ctx = insert_container_context(text, md, start, end, indent_opts);
    let sel_s = selected.start.max(ctx.content_start).min(end);
    let sel_e = selected.end.max(sel_s).min(end);
    let before = &text[ctx.content_start..sel_s];
    let after = &text[sel_e..end];
    let has_before = !before.trim().is_empty();
    let has_after = !after.trim().is_empty();
    let gap = if ctx.in_container && !ctx.sep_line.is_empty() {
        format!("{nl}{}{nl}", ctx.sep_line)
    } else {
        format!("{nl}{nl}")
    };

    // 空列表项 `- |` 原地建块（例如代码块 / 公式块保持标准 CommonMark `- ```\n  \n  ``` `）。
    if !has_before && !has_after && !ctx.empty_item_open.is_empty() && keep_first_line_open_prefix
    {
        let body = prefix_block_lines(raw_block, &ctx.cont_indent, nl, true);
        let replacement = format!("{}{body}", ctx.empty_item_open);
        let caret = start
            + ctx.empty_item_open.len()
            + block_caret_rel.map_or(body.len(), |rel| {
                let line_idx = raw_block[..rel.min(raw_block.len())].matches(nl).count();
                rel + line_idx * ctx.cont_indent.len()
            });
        return edit(start..end, replacement, caret);
    }

    let formatted_block = prefix_block_lines(raw_block, &ctx.cont_indent, nl, false);
    let line_prefix_end = if !ctx.empty_item_open.is_empty() {
        ctx.content_start
    } else if ctx.in_container {
        ctx.content_start
    } else {
        start
    };

    // 仅替换 `[replace_start..end]`（保留行首已有 `- ` / `> ` 标记当存在 `before` 或需维持列表项）。
    let (replace_start, lead) = if has_before {
        (sel_s, gap.clone())
    } else if ctx.in_container && !ctx.empty_item_open.is_empty() {
        // 空列表项但不可同行建块（如表格 / 分割线）：保留 `- ` 并在下方缩进插入。
        (end, gap.clone())
    } else if line_prefix_end > start {
        (start, String::new())
    } else {
        (start, String::new())
    };

    let (tail, after_para_caret_offset) = if has_after {
        let t = format!("{gap}{}{after}", ctx.cont_indent);
        (t, Some(gap.len() + ctx.cont_indent.len()))
    } else if place_after_in_after_para {
        let extra = if next_line_is_non_empty(text, end) {
            gap.clone()
        } else {
            gap.clone()
        };
        let t = if ctx.in_container && !ctx.cont_indent.is_empty() {
            format!("{extra}{}", ctx.cont_indent)
        } else {
            extra
        };
        let off = t.len();
        (t, Some(off))
    } else {
        (String::new(), None)
    };

    let replacement = format!("{lead}{formatted_block}{tail}");
    let block_abs_start = replace_start + lead.len();
    let caret = if place_after_in_after_para {
        block_abs_start + formatted_block.len() + after_para_caret_offset.unwrap_or(0)
    } else if let Some(rel) = block_caret_rel {
        // `raw_block` 中相对光标偏移需按此前新增的 `cont_indent` 数量平移。
        let line_idx = raw_block[..rel.min(raw_block.len())]
            .matches(nl)
            .count();
        block_abs_start + rel + (line_idx + 1) * ctx.cont_indent.len()
    } else {
        block_abs_start + formatted_block.len()
    };

    // 保留原有非空 `before` 时不能覆盖 `ctx.content_start..sel_s`，`replace_start` 已是 `sel_s`。
    let replace_end = if has_after { end } else if !has_before && !has_after { end } else { sel_e };
    // 若 `!has_before` 且在普通段落中间或末尾有选区且 `after` 为空，确保不误删后续文本。
    let safe_end = replace_end.max(sel_e);
    edit(replace_start..safe_end, replacement, caret)
}

fn plan_horizontal_rule(
    text: &str,
    md: &Markdown,
    selected: Span,
    start: usize,
    end: usize,
    nl: &str,
    indent_opts: IndentOptions,
) -> EditPlan {
    let at = selected.start;
    let ctx = insert_container_context(text, md, start, end, indent_opts);
    let sel_s = selected.start.max(ctx.content_start).min(end);
    let sel_e = selected.end.max(sel_s).min(end);
    let has_before = !text[ctx.content_start..sel_s].trim().is_empty();
    let has_after = !text[sel_e..end].trim().is_empty();
    let sep_after_if_nonempty = next_line_is_non_empty(text, end);

    if !has_before && !has_after {
        let prev_non_empty = start > 0 && {
            let before = text[..start].strip_suffix('\n').unwrap_or(&text[..start]);
            let before = before.strip_suffix('\r').unwrap_or(before);
            let prev_start = before.rfind('\n').map_or(0, |p| p + 1);
            !before[prev_start..].trim().is_empty()
        };
        let prefix = if prev_non_empty {
            if ctx.in_container && !ctx.sep_line.is_empty() {
                format!("{}{nl}", ctx.sep_line)
            } else {
                nl.to_owned()
            }
        } else {
            String::new()
        };
        let sep_after = if sep_after_if_nonempty { nl } else { "" };
        let body = format!("{}{}", ctx.cont_indent, "---");
        let tail = if ctx.in_container && !ctx.sep_line.is_empty() {
            format!("{nl}{}{nl}{}{sep_after}", ctx.sep_line, ctx.cont_indent)
        } else if ctx.in_container && !ctx.cont_indent.is_empty() {
            format!("{nl}{nl}{}{sep_after}", ctx.cont_indent)
        } else {
            format!("{nl}{nl}{sep_after}")
        };
        let replacement = format!("{prefix}{body}{tail}");
        let caret = start + replacement.len() - sep_after.len();
        return edit(start..end, replacement, caret);
    }

    // 段首 / 段中 / 段尾：按光标拆分，并把光标落入下方可见段落（对齐 Typora）。
    let gap = if ctx.in_container && !ctx.sep_line.is_empty() {
        format!("{nl}{}{nl}", ctx.sep_line)
    } else {
        format!("{nl}{nl}")
    };
    if !has_before && has_after {
        // 段首：插在当前段落上方，光标落在后段起点。
        let after = &text[sel_e..end];
        let body = format!("{}---", ctx.cont_indent);
        let replacement = format!("{body}{gap}{}{after}", ctx.cont_indent);
        let caret = start + body.len() + gap.len() + ctx.cont_indent.len();
        return edit(start..end, replacement, caret);
    }
    if has_before && has_after {
        // 段中拆分：前段 + --- + 后段，光标落在后段起点。
        let after = &text[sel_e..end];
        let replacement = format!("{gap}{}---{gap}{}{after}", ctx.cont_indent, ctx.cont_indent);
        let caret = sel_s + gap.len() + ctx.cont_indent.len() + 3 + gap.len() + ctx.cont_indent.len();
        return edit(sel_s..end, replacement, caret);
    }
    // 段尾：前段 + --- + 可见空段（光标落在空段起点）。
    let sep_after = if sep_after_if_nonempty {
        if ctx.in_container && !ctx.sep_line.is_empty() {
            format!("{nl}{}", ctx.sep_line)
        } else {
            nl.to_owned()
        }
    } else {
        String::new()
    };
    let tail = if ctx.in_container && !ctx.cont_indent.is_empty() {
        format!("{gap}{}{sep_after}", ctx.cont_indent)
    } else {
        format!("{gap}{sep_after}")
    };
    let replacement = format!("{gap}{}---{tail}", ctx.cont_indent);
    let caret = sel_s + replacement.len() - sep_after.len();
    let _ = at;
    edit(sel_s..end, replacement, caret)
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
    indent_opts: IndentOptions,
    rows: usize,
    cols: usize,
) -> EditPlan {
    let at = selected.start;
    if md
        .front_matter
        .as_ref()
        .is_some_and(|r| span_contains_caret(text, r, at))
    {
        return noop(Selection {
            anchor: selected.start,
            head: selected.end,
        });
    }
    let table = build_markdown_table(rows, cols, nl);
    if enclosing_table(text, md, at).is_some() || is_in_literal_or_hr(text, md, at) {
        let block = enclosing_top_block_range(text, md, at);
        let replacement = format!("{nl}{nl}{table}");
        let caret = block.end + nl.len() * 2 + 2;
        return edit(block.end..block.end, replacement, caret);
    }
    plan_split_block_insert(
        text,
        md,
        selected,
        start,
        end,
        nl,
        indent_opts,
        &table,
        Some(2),
        false,
        false,
    )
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

    // 3. 缩进式代码块 / 表格 / Front Matter / HTML 块内阻止破坏性嵌套。
    if enclosing_code_block(text, md, at).is_some_and(|cb| !cb.fenced)
        || enclosing_table(text, md, at).is_some()
        || enclosing_html_block(text, md, at).is_some()
        || md
            .front_matter
            .as_ref()
            .is_some_and(|r| span_contains_caret(text, r, at))
    {
        return noop(sel);
    }

    // 4. 统一走「光标处拆分 + 容器缩进继承」（有选区时将选区填入块体，保留空列表项同行建块）。
    let body = if !selected.is_empty() {
        text[selected.clone()].trim_matches(['\r', '\n'])
    } else {
        ""
    };
    let raw_block = format!("{open_delim}{nl}{body}{nl}{close_delim}");
    let body_caret_rel = open_delim.len() + nl.len() + body.len();
    plan_split_block_insert(
        text,
        md,
        selected,
        start,
        end,
        nl,
        indent_opts,
        &raw_block,
        Some(body_caret_rel),
        false,
        true,
    )
}

fn strip_single_quote_prefix(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('>')?;
    let spaces = rest.bytes().take(4).take_while(|&b| b == b' ').count();
    Some(&rest[spaces..])
}

fn plan_quote_toggle(
    text: &str,
    md: &Markdown,
    sel: Selection,
    start: usize,
    end: usize,
    indent: IndentOptions,
) -> EditPlan {
    let selected = sel.range();
    let quote_prefix = format_quote_prefix(indent);
    if selected.is_empty()
        && let Some(qb) = enclosing_quote_block(text, md, selected.start)
    {
        let span = trim_block_range(text, qb);
        let block_text = &text[span.clone()];
        let mut lines: Vec<&str> = block_text.split('\n').collect();
        let mut removed_first_line_len = 0usize;
        // 若为警告块，连同首行 `[!KIND]` 一并剥离后解除整块引用。
        if let Some(first) = lines.first() {
            let first_clean = first.strip_suffix('\r').unwrap_or(first);
            if let Some(after_gt) = strip_single_quote_prefix(first_clean)
                && parse_alert_tag(after_gt.trim()).is_some()
            {
                removed_first_line_len = first.len() + usize::from(lines.len() > 1);
                lines.remove(0);
            }
        }
        let mut out = String::new();
        let mut rewrites = Vec::with_capacity(lines.len());
        let mut cur_start = span.start + removed_first_line_len;
        for (idx, row) in lines.into_iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            let cr = if row.ends_with('\r') { "\r" } else { "" };
            let line = row.strip_suffix('\r').unwrap_or(row);
            let body = strip_single_quote_prefix(line).unwrap_or(line);
            let old_pre = line.len() - body.len();
            rewrites.push((cur_start, cur_start + line.len(), old_pre, 0));
            out.push_str(body);
            out.push_str(cr);
            cur_start += row.len() + 1;
        }
        let caret = if selected.start < span.start + removed_first_line_len {
            span.start
        } else {
            map_offset_with_rewrites(selected.start, &rewrites)
                .saturating_sub(removed_first_line_len)
                .clamp(span.start, span.start + out.len())
        };
        return edit(span, out, caret);
    }

    let value = &text[start..end];
    let rows: Vec<&str> = value.split('\n').collect();
    let all_quoted = rows.iter().all(|row| {
        let line = row.strip_suffix('\r').unwrap_or(row);
        strip_single_quote_prefix(line).is_some()
    });
    let mut out = String::new();
    let mut rewrites = Vec::with_capacity(rows.len());
    let mut cur_start = start;
    for (idx, row) in rows.into_iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let cr = if row.ends_with('\r') { "\r" } else { "" };
        let line = row.strip_suffix('\r').unwrap_or(row);
        if all_quoted {
            let body = strip_single_quote_prefix(line).unwrap_or(line);
            rewrites.push((cur_start, cur_start + line.len(), line.len() - body.len(), 0));
            out.push_str(body);
        } else {
            rewrites.push((cur_start, cur_start + line.len(), 0, quote_prefix.len()));
            out.push_str(&quote_prefix);
            out.push_str(line);
        }
        out.push_str(cr);
        cur_start += row.len() + 1;
    }
    let anchor = map_offset_with_rewrites(sel.anchor, &rewrites).clamp(start, start + out.len());
    let head = map_offset_with_rewrites(sel.head, &rewrites).clamp(start, start + out.len());
    EditPlan {
        range: start..end,
        replacement: out,
        selection: Selection { anchor, head },
        expand_owner: None,
    }
}

/// 提取行首完整的嵌套引用前缀（例如 `"> > [!NOTE]"` → `"> > "`），保留层数不压平。
fn quote_prefix_of_line(line: &str) -> &str {
    let mut pos = 0usize;
    let bytes = line.as_bytes();
    while pos < bytes.len() {
        let lead = bytes[pos..]
            .iter()
            .take(3)
            .take_while(|&&b| b == b' ')
            .count();
        if bytes.get(pos + lead) == Some(&b'>') {
            pos += lead + 1;
            if bytes.get(pos) == Some(&b' ') {
                pos += 1;
            }
        } else {
            break;
        }
    }
    &line[..pos]
}

fn plan_alert(
    text: &str,
    md: &Markdown,
    at: usize,
    start: usize,
    end: usize,
    nl: &str,
    indent_opts: IndentOptions,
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
        let q_pre = quote_prefix_of_line(first_no_cr);
        let normalized_q_pre = if q_pre.is_empty() {
            "> "
        } else if q_pre.ends_with(' ') {
            q_pre
        } else {
            "> "
        };
        let header_trimmed = first_no_cr[q_pre.len()..].trim();
        let full_q_pre = if q_pre.ends_with(' ') || q_pre.is_empty() {
            normalized_q_pre.to_owned()
        } else {
            format!("{q_pre} ")
        };
        if let Some(existing_kind) = parse_alert_tag(header_trimmed) {
            if existing_kind == kind {
                // 再次点击当前已激活的警告块类型：移除首行 `[!KIND]` 标记，保留正文引用及嵌套层数。
                let remove_end = if first_line_end < qb.end
                    && text.as_bytes().get(first_line_end) == Some(&b'\n')
                {
                    first_line_end + 1
                } else {
                    first_line_end
                };
                return edit(qb.start..remove_end, "", qb.start);
            }
            let replacement = format!("{full_q_pre}{tag}{first_cr}");
            let caret = qb.start + replacement.len();
            return edit(qb.start..first_line_end, replacement, caret);
        }
        let prefix = format!("{full_q_pre}{tag}{nl}");
        let caret = at.saturating_add(prefix.len());
        return edit(qb.start..qb.start, prefix, caret);
    }

    // 列表项内包裹 Alert 时继承列表续行缩进，不破坏列表结构。
    let ctx = insert_container_context(text, md, start, end, indent_opts);
    let cont = if ctx.in_container && !ctx.cont_indent.is_empty() {
        ctx.cont_indent.as_str()
    } else {
        ""
    };
    let value = &text[start..end];
    let body = if !ctx.empty_item_open.is_empty() || (ctx.in_container && ctx.content_start > start) {
        &text[ctx.content_start..end]
    } else {
        value
    };
    if !ctx.empty_item_open.is_empty() {
        let replacement = format!("{}{cont}> {tag}{nl}{cont}> ", ctx.empty_item_open);
        let caret = start + replacement.len();
        return edit(start..end, replacement, caret);
    }
    if body.trim().is_empty() {
        let replacement = format!("{cont}> {tag}{nl}{cont}> ");
        let caret = start + replacement.len();
        return edit(start..end, replacement, caret);
    }
    let mut out = if ctx.in_container && !cont.is_empty() && ctx.content_start > start {
        format!("{}{nl}{nl}{cont}> {tag}{nl}", &text[start..ctx.content_start].trim_end())
    } else {
        format!("{cont}> {tag}{nl}")
    };
    for (idx, row) in body.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(cont);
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

/// 超越 Typora：在光标（或选区末尾）插入 `[^N]` 引用，同时在文档末尾追加 `[^N]: ` 定义并跳转光标至定义内容区（单次原子编辑）。
fn plan_insert_footnote(
    text: &str,
    md: &Markdown,
    sel: Selection,
    nl: &str,
) -> EditPlan {
    let selected = sel.range();
    let ref_at = selected.end.min(text.len());
    if is_in_literal_or_hr(text, md, selected.start.min(text.len()))
        || md
            .front_matter
            .as_ref()
            .is_some_and(|r| span_contains_caret(text, r, ref_at))
        || md
            .footnote_defs
            .iter()
            .any(|d| span_contains_caret(text, &d.range, ref_at))
        || md
            .link_defs
            .iter()
            .any(|d| span_contains_caret(text, &d.range, ref_at))
    {
        return noop(sel);
    }
    let n = next_footnote_number(md);
    let ref_snip = format!("[^{n}]");
    let def_snip = format!("[^{n}]: ");
    let middle = &text[ref_at..];
    let tail_sep = if middle.is_empty() {
        // 引用即位于文档末尾
        format!("{nl}{nl}")
    } else if middle.ends_with(&format!("{nl}{nl}")) || middle.ends_with("\n\n") {
        String::new()
    } else if middle.ends_with(nl) || middle.ends_with('\n') {
        nl.to_owned()
    } else {
        format!("{nl}{nl}")
    };
    let replacement = format!("{ref_snip}{middle}{tail_sep}{def_snip}");
    let caret = ref_at + replacement.len();
    edit(ref_at..text.len(), replacement, caret)
}

fn plan_insert_link_reference(
    text: &str,
    md: &Markdown,
    selected: Span,
    start: usize,
    end: usize,
    nl: &str,
    indent_opts: IndentOptions,
) -> EditPlan {
    let at = selected.start;
    if md
        .front_matter
        .as_ref()
        .is_some_and(|r| span_contains_caret(text, r, at))
        || md
            .footnote_defs
            .iter()
            .any(|d| span_contains_caret(text, &d.range, at))
        || md
            .link_defs
            .iter()
            .any(|d| span_contains_caret(text, &d.range, at))
    {
        return noop(Selection {
            anchor: selected.start,
            head: selected.end,
        });
    }
    // 选区非空时对标 Typora：含 `/` 或 `\` 填入 url，否则取首词填入 label。
    let (label, url, select_label) = if !selected.is_empty() {
        let first = text[selected.clone()]
            .trim()
            .split('\n')
            .next()
            .unwrap_or("")
            .trim();
        if first.is_empty() {
            ("label".to_owned(), "url".to_owned(), true)
        } else if first.contains('/') || first.contains('\\') {
            ("label".to_owned(), first.to_owned(), true)
        } else {
            let token = first.split_whitespace().next().unwrap_or(first);
            (token.to_owned(), "url".to_owned(), false)
        }
    } else {
        ("label".to_owned(), "url".to_owned(), true)
    };
    let snippet = format!("[{label}]: {url}");
    let (sel_rel_start, sel_rel_end) = if select_label {
        (1usize, 1 + label.len())
    } else {
        let u_start = 1 + label.len() + 3;
        (u_start, u_start + url.len())
    };

    if is_in_literal_or_hr(text, md, at) || enclosing_table(text, md, at).is_some() {
        let block = enclosing_top_block_range(text, md, at);
        let prefix = format!("{nl}{nl}");
        let base = block.end + prefix.len();
        return EditPlan {
            range: block.end..block.end,
            replacement: format!("{prefix}{snippet}"),
            selection: Selection {
                anchor: base + sel_rel_start,
                head: base + sel_rel_end,
            },
            expand_owner: None,
        };
    }

    let ctx = insert_container_context(text, md, start, end, indent_opts);
    let mut plan = plan_split_block_insert(
        text,
        md,
        selected,
        start,
        end,
        nl,
        indent_opts,
        &snippet,
        None,
        false,
        false,
    );
    if let Some(pos) = plan.replacement.find(&snippet) {
        let abs = plan.range.start + pos;
        plan.selection = Selection {
            anchor: abs + sel_rel_start,
            head: abs + sel_rel_end,
        };
    }
    let _ = ctx;
    plan
}

fn plan_insert_toc(
    text: &str,
    md: &Markdown,
    selected: Span,
    start: usize,
    end: usize,
    nl: &str,
    indent_opts: IndentOptions,
) -> EditPlan {
    let at = selected.start;
    if md
        .front_matter
        .as_ref()
        .is_some_and(|r| span_contains_caret(text, r, at))
    {
        return noop(Selection {
            anchor: selected.start,
            head: selected.end,
        });
    }
    let snippet = "[TOC]";
    if is_in_literal_or_hr(text, md, at) || enclosing_table(text, md, at).is_some() {
        let block = enclosing_top_block_range(text, md, at);
        let replacement = format!("{nl}{nl}{snippet}");
        let caret = block.end + replacement.len();
        return edit(block.end..block.end, replacement, caret);
    }
    plan_split_block_insert(
        text,
        md,
        selected,
        start,
        end,
        nl,
        indent_opts,
        snippet,
        Some(snippet.len()),
        false,
        false,
    )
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

fn plan_insert_paragraph_before(
    text: &str,
    sel: Selection,
    md: &Markdown,
    opts: EditOptions,
    nl: &str,
) -> EditPlan {
    let at = sel.range().start.min(text.len());
    if !is_in_literal_or_hr(text, md, at) && enclosing_table(text, md, at).is_none() {
        if let Some(plan) = plan_insert_list_subparagraph(text, sel, true, opts.clone(), nl) {
            return plan;
        }
        if let Some(plan) = plan_insert_quote_paragraph(text, sel, true, nl) {
            return plan;
        }
    }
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
    // 严格对标 Typora `getClosetBlock()`：列表项内插入同项缩进空子段落，引用内插入同层级引用空段。
    if !is_in_literal_or_hr(text, md, at) && enclosing_table(text, md, at).is_none() {
        if let Some(plan) = plan_insert_list_subparagraph(text, sel, false, opts.clone(), nl) {
            return plan;
        }
        if let Some(plan) = plan_insert_quote_paragraph(text, sel, false, nl) {
            return plan;
        }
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

fn plan_delete_block(
    text: &str,
    sel: Selection,
    md: &Markdown,
    opts: EditOptions,
    nl: &str,
) -> EditPlan {
    let at = sel.range().start.min(text.len());
    // 1. 优先删除光标命中的包裹块，以保留它所在的列表项或引用容器。
    if let Some(block) = wrapped_block_at(text, md, at) {
        return plan_delete_wrapped_block(text, md, &block, nl, false);
    }
    // 2. 列表项与引用段优先删除最近块（单个列表项 / 单个引用段落），避免误删整组容器。
    if !is_in_literal_or_hr(text, md, at) && enclosing_table(text, md, at).is_none() {
        if let Some(plan) = plan_delete_list_item(text, sel, opts, nl) {
            return plan;
        }
        if let Some(plan) = plan_delete_quote_paragraph(text, sel, nl) {
            return plan;
        }
    }
    plan_delete_top_block(text, md, at, nl)
}

fn plan_delete_top_block(text: &str, md: &Markdown, at: usize, nl: &str) -> EditPlan {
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

/// 源码模式的显式格式化命令沿用顶层块定位。
pub fn plan_format_in_source_with(
    text: &str,
    sel: Selection,
    md: &Markdown,
    cmd: FormatCmd,
    opts: EditOptions,
) -> EditPlan {
    if cmd == FormatCmd::DeleteBlock {
        return plan_delete_top_block(
            text,
            md,
            sel.range().start.min(text.len()),
            effective_newline(text, opts.default_line_ending),
        );
    }
    plan_format_with(text, sel, md, cmd, opts)
}

/// 判断字符是否属于 Typora `toggleStyle` 豁免自动扩词的空白或标点集合。
fn is_inline_expand_boundary(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '(' | ')'
                | '['
                | ']'
                | '^'
                | '&'
                | '_'
                | '-'
                | '+'
                | '*'
                | '#'
                | '@'
                | '!'
                | '~'
                | '`'
                | '\\'
                | '/'
                | '{'
                | '}'
                | '\''
                | '"'
                | ':'
                | ';'
                | '<'
                | '>'
                | ','
                | '.'
                | '?'
                | '%'
                | '，'
                | '。'
                | '；'
                | '：'
                | '！'
                | '？'
                | '、'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '—'
                | '…'
        )
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0xABFF | 0xD7A4..=0xFAFF | 0x20000..=0x2FFFD | 0x30000..=0x3FFFD
    )
}

/// 对标 Typora 1.14.18 `toggleStyle` + `selectWord` 计算无选区行内扩词范围。
/// 光标两侧均为标点/空白（或处于空行）时不扩词，直接插入空定界符。
fn expand_inline_word_range(text: &str, at: usize) -> Option<Span> {
    let prev_ch = text[..at].chars().next_back();
    let next_ch = text[at..].chars().next();
    if prev_ch.is_none_or(is_inline_expand_boundary)
        && next_ch.is_none_or(is_inline_expand_boundary)
    {
        return None;
    }
    let mut start = at;
    let mut end = at;
    let expand_cjk = prev_ch.is_some_and(is_cjk_char) || next_ch.is_some_and(is_cjk_char);
    if expand_cjk {
        for ch in text[..at].chars().rev() {
            if is_cjk_char(ch) {
                start -= ch.len_utf8();
            } else {
                break;
            }
        }
        for ch in text[at..].chars() {
            if is_cjk_char(ch) {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
    } else {
        // ASCII/西文单词扩词，支持词内撇号（如 `don't`）与词内点号（如 `foo.bar`）。
        let prev_chars: Vec<(usize, char)> = text[..at].char_indices().collect();
        let mut i = prev_chars.len();
        while i > 0 {
            let (idx, ch) = prev_chars[i - 1];
            if ch.is_alphanumeric() || ch == '_' {
                start = idx;
                i -= 1;
            } else if matches!(ch, '\'' | '’' | '.')
                && i >= 2
                && prev_chars[i - 2].1.is_alphanumeric()
            {
                start = idx;
                i -= 1;
            } else {
                break;
            }
        }
        let next_chars: Vec<(usize, char)> = text[at..].char_indices().collect();
        let mut j = 0;
        while j < next_chars.len() {
            let (rel, ch) = next_chars[j];
            if ch.is_alphanumeric() || ch == '_' {
                end = at + rel + ch.len_utf8();
                j += 1;
            } else if matches!(ch, '\'' | '’' | '.')
                && j + 1 < next_chars.len()
                && next_chars[j + 1].1.is_alphanumeric()
            {
                end = at + rel + ch.len_utf8();
                j += 1;
            } else {
                break;
            }
        }
    }
    (start < end).then_some(start..end)
}

/// 取消 `Style::Link` 语法标记并保留可见文字；空 `[]()` 与 `[](url)` 整体删除。
fn unwrap_link_span(text: &str, span: &crate::InlineSpan, sel: Selection) -> EditPlan {
    let body = &text[span.content.clone()];
    if body.is_empty() {
        return edit(span.owner.clone(), "", span.owner.start);
    }
    let mut p = replace(span.owner.clone(), body);
    let map = |off: usize| {
        span.owner.start + off.clamp(span.content.start, span.content.end) - span.content.start
    };
    p.selection = Selection {
        anchor: map(sel.anchor),
        head: map(sel.head),
    };
    p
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
        // 折叠光标严格要求 `owner.start < at && at < owner.end`，避免停在 `|**bold**` 前或 `**bold**|` 后误取消。
        let enclosing = md
            .inline_spans
            .iter()
            .filter(|s| {
                s.kind == kind
                    && if selected.is_empty() {
                        s.owner.start < inline_at && inline_at < s.owner.end
                    } else {
                        s.owner.start <= inline_at && inline_end <= s.owner.end
                    }
            })
            .min_by_key(|s| s.owner.len());
        if let Some(span) = enclosing {
            if cmd == Link {
                return unwrap_link_span(text, span, inline_sel);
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
        // 快捷引用链接 `[label]`（未写入 `inline_spans` 但存在于 `md.links`）：再次点击剥离外层方括号。
        if cmd == Link
            && let Some(link) = md.links.iter().find(|l| {
                let raw = &text[l.range.clone()];
                raw.starts_with('[')
                    && raw.ends_with(']')
                    && !raw.contains("](")
                    && !raw.contains("][")
                    && if selected.is_empty() {
                        l.range.start < inline_at && inline_at < l.range.end
                    } else {
                        l.range.start <= inline_at && inline_end <= l.range.end
                    }
            })
        {
            let inner = &text[link.range.start + 1..link.range.end - 1];
            let mut p = replace(link.range.clone(), inner);
            let map = |off: usize| {
                link.range.start
                    + off.clamp(link.range.start + 1, link.range.end - 1)
                    - (link.range.start + 1)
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
        // 非空选区跨越或包含一个或多个同类行内样式：先剥离内部重复标记；若已全覆盖则直接取消，否则外层统一包裹一次。
        if !selected.is_empty() && cmd != Link {
            let overlapping: Vec<&crate::InlineSpan> = md
                .inline_spans
                .iter()
                .filter(|s| s.kind == kind && s.owner.start < sel_end && s.owner.end > at)
                .collect();
            if !overlapping.is_empty() {
                let mut strip_tokens: Vec<Span> = Vec::new();
                let mut covered: Vec<Span> = Vec::new();
                for s in &overlapping {
                    if s.open.start >= at && s.open.end <= sel_end {
                        strip_tokens.push(s.open.clone());
                    }
                    if s.close.start >= at && s.close.end <= sel_end {
                        strip_tokens.push(s.close.clone());
                    }
                    let c_s = s.content.start.max(at);
                    let c_e = s.content.end.min(sel_end);
                    if c_s < c_e {
                        covered.push(c_s..c_e);
                    }
                }
                strip_tokens.sort_by_key(|t| (t.start, std::cmp::Reverse(t.end)));
                let mut stripped = String::with_capacity(selected.len());
                let mut pos = at;
                for t in &strip_tokens {
                    if t.start >= pos && t.end > t.start {
                        stripped.push_str(&text[pos..t.start]);
                        pos = t.end;
                    }
                }
                stripped.push_str(&text[pos..sel_end]);
                // 判断选区内的所有非空白、非同类定界符字节是否都已被同类样式覆盖。
                let all_covered = {
                    let mut idx = at;
                    let mut ok = true;
                    'outer: while idx < sel_end {
                        if strip_tokens.iter().any(|t| t.start <= idx && idx < t.end) {
                            idx += 1;
                            continue;
                        }
                        let ch = text[idx..].chars().next().unwrap();
                        if !ch.is_whitespace()
                            && !covered.iter().any(|c| c.start <= idx && idx < c.end)
                        {
                            ok = false;
                            break 'outer;
                        }
                        idx += ch.len_utf8();
                    }
                    ok
                };
                if all_covered {
                    let new_end = at + stripped.len();
                    return EditPlan {
                        range: at..sel_end,
                        replacement: stripped,
                        selection: Selection {
                            anchor: at,
                            head: new_end,
                        },
                        expand_owner: None,
                    };
                }
                let wrapped = if cmd == Code {
                    let width = stripped
                        .split(|ch| ch != '`')
                        .map(str::len)
                        .max()
                        .unwrap_or(0)
                        + 1;
                    let fence = "`".repeat(width);
                    let pad = if stripped.starts_with('`') || stripped.ends_with('`') {
                        " "
                    } else {
                        ""
                    };
                    format!("{fence}{pad}{stripped}{pad}{fence}")
                } else {
                    format!("{a}{stripped}{b}")
                };
                let open_len = if cmd == Code {
                    wrapped.len() - stripped.len()
                } else {
                    a.len() + b.len()
                };
                let prefix_len = if cmd == Code {
                    open_len / 2
                } else {
                    a.len()
                };
                return EditPlan {
                    range: at..sel_end,
                    replacement: wrapped,
                    selection: Selection {
                        anchor: at + prefix_len,
                        head: at + prefix_len + stripped.len(),
                    },
                    expand_owner: None,
                };
            }
        }
        if r.is_empty()
            && let Some(word) = expand_inline_word_range(text, inline_at)
        {
            r = word;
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
        if r.is_empty() {
            if let Some(pair) = md
                .empty_pairs
                .iter()
                .find(|p| p.start < at && at < p.end)
            {
                return edit(pair.clone(), "", pair.start);
            }
            for s in &md.inline_spans {
                if s.owner.start < at && at < s.owner.end {
                    r.start = r.start.min(s.owner.start);
                    r.end = r.end.max(s.owner.end);
                }
            }
        } else {
            for s in &md.inline_spans {
                if s.owner.start <= at && selected.end <= s.owner.end {
                    r.start = r.start.min(s.owner.start);
                    r.end = r.end.max(s.owner.end);
                }
            }
        }
        if r.is_empty() {
            return noop(sel);
        }
        let plain = strip_inline_format_slice(text, md, r.clone());
        if plain == text[r.clone()] {
            return noop(sel);
        }
        let out_len = plain.len();
        return EditPlan {
            range: r.clone(),
            replacement: plain,
            selection: if selected.is_empty() {
                Selection::caret((r.start + out_len).min(r.start + out_len))
            } else {
                Selection {
                    anchor: r.start,
                    head: r.start + out_len,
                }
            },
            expand_owner: None,
        };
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
        return plan_fence_or_math_block(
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
    }
    if cmd == MathBlock {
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
    if cmd == Table {
        return plan_table_insert(text, md, selected, start, end, nl, opts.indent, 4, 3);
    }
    if let TableWithSize { rows, cols } = cmd {
        return plan_table_insert(text, md, selected, start, end, nl, opts.indent, rows, cols);
    }
    if cmd == HorizontalRule {
        if literal_or_hr || enclosing_table(text, md, at).is_some() {
            return noop(sel);
        }
        return plan_horizontal_rule(text, md, selected, start, end, nl, opts.indent);
    }
    if let Alert(kind) = cmd {
        if literal_or_hr || enclosing_table(text, md, at).is_some() {
            return noop(sel);
        }
        return plan_alert(text, md, at, start, end, nl, opts.indent, kind);
    }
    if cmd == InsertFootnote {
        return plan_insert_footnote(text, md, sel, nl);
    }
    if cmd == InsertLinkReference {
        return plan_insert_link_reference(text, md, selected, start, end, nl, opts.indent);
    }
    if cmd == InsertToc {
        return plan_insert_toc(text, md, selected, start, end, nl, opts.indent);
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
        return plan_insert_paragraph_before(text, sel, md, opts, nl);
    }
    if cmd == InsertParagraphAfter {
        return plan_insert_paragraph_after(text, sel, md, opts, nl);
    }
    if cmd == DeleteBlock {
        return plan_delete_block(text, sel, md, opts, nl);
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
        return plan_quote_toggle(text, md, sel, start, end, opts.indent);
    }
    if matches!(cmd, OrderedList | UnorderedList | TaskList) {
        let kind = match cmd {
            OrderedList => ListItemKind::Ordered,
            UnorderedList => ListItemKind::Unordered,
            TaskList => ListItemKind::Task,
            _ => unreachable!(),
        };
        return plan_list_format_toggle(text, sel, kind, opts.clone(), nl);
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
        let old_title_len = title_block.len();
        let new_prefix_len = if n == 0 {
            0
        } else {
            let first_line = title_block.split('\n').next().unwrap_or(title_block);
            let outer_len = parse_prefix(first_line.strip_suffix('\r').unwrap_or(first_line))
                .map_or(0, |p| p.content);
            outer_len + n + 1
        };
        let old_prefix_len = if n == 0 {
            0
        } else {
            let first_line = title_block.split('\n').next().unwrap_or(title_block);
            parse_prefix(first_line.strip_suffix('\r').unwrap_or(first_line))
                .map_or(0, |p| p.content)
        };
        let rewrites = [(setext_start, setext_start + old_title_len, old_prefix_len, new_prefix_len)];
        let anchor =
            map_offset_with_rewrites(sel.anchor, &rewrites).clamp(setext_start, setext_start + out.len());
        let head =
            map_offset_with_rewrites(sel.head, &rewrites).clamp(setext_start, setext_start + out.len());
        return EditPlan {
            range: setext_start..setext_end,
            replacement: out,
            selection: Selection { anchor, head },
            expand_owner: None,
        };
    }

    let value = &text[start..end];
    let mut result = String::new();
    let mut rewrites = Vec::new();
    let mut cur_start = start;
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
        let formatted = format_heading_line(outer_prefix, n, body, opts.heading_style, nl);
        let old_pre = if level > 0 { outer_len + level + 1 } else { outer_len };
        let new_pre = if n > 0 && matches!(opts.heading_style, HeadingStyle::Atx | HeadingStyle::AtxWithSuffix) {
            outer_len + n + 1
        } else if n > 0 && outer_len > 0 {
            outer_len + n + 1
        } else {
            outer_len
        };
        rewrites.push((cur_start, cur_start + line.len(), old_pre, new_pre));
        result.push_str(&formatted);
        result.push_str(cr);
        cur_start += row.len() + 1;
    }
    let anchor = map_offset_with_rewrites(sel.anchor, &rewrites).clamp(start, start + result.len());
    let head = map_offset_with_rewrites(sel.head, &rewrites).clamp(start, start + result.len());
    EditPlan {
        range: start..end,
        replacement: result,
        selection: Selection { anchor, head },
        expand_owner: None,
    }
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

        // 段首插入：插在当前段落上方，光标落在后段起点。
        let (out, sel) = apply("正文", Selection::caret(0), FormatCmd::HorizontalRule);
        assert_eq!(out, "---\n\n正文");
        assert_eq!(sel, Selection::caret("---\n\n".len()));

        // 段中拆分：光标落在下方后段起点（对齐 Typora）。
        let mid_src = "前文后文";
        let (out, sel) = apply(mid_src, Selection::caret("前文".len()), FormatCmd::HorizontalRule);
        assert_eq!(out, "前文\n\n---\n\n后文");
        assert_eq!(sel, Selection::caret(out.find("后文").unwrap()));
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

        // 严格对标 Typora getClosetBlock()：有序/无序/嵌套列表内 InsertParagraphAfter（含 Ctrl+Enter）
        // 在当前列表项内插入可见缩进空子段落，不再脱离列表。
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
            let line = doc.line_at(sel.head);
            assert!(
                !crate::blocks::is_live_separator_blank_line(
                    |l| doc.is_blank_line(l),
                    line,
                    doc.line_count(),
                ),
                "InsertParagraphAfter 光标不应落在隐藏分隔空行: src={src:?} out={out:?} sel={sel:?} line={line}"
            );
            let ls = doc.line_start(line);
            let le = doc.line_end(line);
            let cur_line = doc.slice(ls..le);
            assert!(
                cur_line.trim().is_empty() && !cur_line.is_empty(),
                "InsertParagraphAfter 光标应落在缩进空子段: src={src:?} out={out:?} line={line} cur={cur_line:?}"
            );
            // 往光标处键入正文后，CommonMark 必须解析回同一列表项内（item_depth >= 1）。
            let mut typed = out.clone();
            typed.insert_str(sel.head, "续段");
            let typed_doc = crate::Document::new(&typed);
            let typed_md = Markdown::parse(&typed);
            let t_line = typed_doc.line_at(sel.head);
            let t_ls = typed_doc.line_start(t_line);
            let t_le = typed_doc.line_end(t_line);
            assert!(
                typed_md.item_depth_on_line(t_ls, &typed_doc.slice(t_ls..t_le)) >= 1,
                "InsertParagraphAfter 键入内容后应留在当前列表层级内: src={src:?} typed={typed:?} line={t_line}"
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
    fn delete_block_preserves_the_enclosing_list_or_quote() {
        for (text, expected) in [
            ("- ```rust\n  正文\n  ```\n- 次项", "- \n- 次项"),
            ("- 保留\n\n  $$\n  正文\n  $$\n\n- 次项", "- 保留\n\n- 次项"),
            ("> - \\[\n>   正文\n>   \\]", "> - "),
            (
                "> 保留\n>\n> ```mermaid\n> 正文\n> ```\n>\n> 末尾",
                "> 保留\n>\n> 末尾",
            ),
            ("> <div>\n> 正文\n> </div>", "> "),
        ] {
            let at = text.find("正文").unwrap();
            let (output, caret) = apply_live(text, Selection::caret(at), FormatCmd::DeleteBlock);
            assert_eq!(output, expected, "{text:?}");
            assert!(output.is_char_boundary(caret.head));
            let parsed = Markdown::parse_live(&output, crate::MarkdownOptions::all(), None);
            assert!(parsed.code_blocks.is_empty());
            assert!(parsed.pending_fences.is_empty());
            assert!(parsed.math.is_empty());
            assert!(parsed.html_blocks.is_empty());
            assert!(parsed.inline_spans.is_empty());
            assert!(!parsed.items.is_empty() || !parsed.quotes.is_empty());
        }
    }

    #[test]
    fn delete_block_in_source_keeps_explicit_top_level_command() {
        let text = "- 保留\n\n  ```\n  正文\n  ```\n\n下段";
        let caret = Selection::caret(text.find("正文").unwrap());
        let md = Markdown::parse(text);
        let plan = plan_format_in_source_with(
            text,
            caret,
            &md,
            FormatCmd::DeleteBlock,
            EditOptions::default(),
        );
        let mut output = text.to_owned();
        output.replace_range(plan.range, &plan.replacement);
        assert_eq!(output, "下段");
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
        // 段中光标处拆分插入代码块，段尾追加不吞掉原段落。
        let (out, sel) = apply("正文段落", Selection::caret(3), FormatCmd::CodeFence);
        assert_eq!(out, "正\n\n```\n\n```\n\n文段落");
        assert_eq!(sel, Selection::caret("正\n\n```\n".len()));

        let (end_out, end_sel) = apply(
            "正文段落",
            Selection::caret("正文段落".len()),
            FormatCmd::CodeFence,
        );
        assert_eq!(end_out, "正文段落\n\n```\n\n```");
        assert_eq!(end_sel, Selection::caret("正文段落\n\n```\n".len()));

        // 代码块转公式块。
        let (out, _) = apply(&end_out, end_sel, FormatCmd::MathBlock);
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
        assert_eq!(out, "---\r\n\r\n正文\r\n下段");
        assert_eq!(sel, Selection::caret("---\r\n\r\n".len()));
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::CodeFence);
        assert_eq!(out, "```\r\n\r\n```\r\n\r\n正文\r\n下段");
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::MathBlock);
        assert_eq!(out, "$$\r\n\r\n$$\r\n\r\n正文\r\n下段");
        assert_valid_crlf(&out, sel);

        let (out, sel) = apply(
            doc,
            Selection::caret(0),
            FormatCmd::TableWithSize { rows: 2, cols: 2 },
        );
        assert_eq!(
            out,
            "|  |  |\r\n| --- | --- |\r\n|  |  |\r\n\r\n正文\r\n下段"
        );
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
        // 空行插入脚注：引用 `[^1]` 与定义 `[^1]: ` 原子联动，光标落于定义末尾。
        let (out, sel) = apply("", Selection::caret(0), FormatCmd::InsertFootnote);
        assert_eq!(out, "[^1]\n\n[^1]: ");
        assert_eq!(sel, Selection::caret(out.len()));

        // 已有 [^1] 与 [^2] 时自动递增到 [^3]，且正文插入引用、文末追加定义。
        let doc = "正文[^1]\n\n[^1]: 一\n\n[^2]: 二";
        let (out, sel) = apply(doc, Selection::caret(0), FormatCmd::InsertFootnote);
        assert_eq!(out, "[^3]正文[^1]\n\n[^1]: 一\n\n[^2]: 二\n\n[^3]: ");
        assert_eq!(sel, Selection::caret(out.len()));

        // 非空选区不吞原文，引用插入选区末尾。
        let (out, sel) = apply(
            "保留文本",
            Selection {
                anchor: 0,
                head: "保留文本".len(),
            },
            FormatCmd::InsertFootnote,
        );
        assert_eq!(out, "保留文本[^1]\n\n[^1]: ");
        assert_eq!(sel, Selection::caret(out.len()));

        let (out, sel) = apply("", Selection::caret(0), FormatCmd::InsertLinkReference);
        assert_eq!(out, "[label]: url");
        assert_eq!(&out[sel.range()], "label");

        let (out, sel) = apply(
            "段落内容",
            Selection::caret("段落内容".len()),
            FormatCmd::InsertToc,
        );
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

    #[test]
    fn link_toggle_unwraps_all_link_forms_and_preserves_nested_styles() {
        // 1. 行内链接（非空文字与非空 URL / 空 URL）直接取消并保留可见文字。
        let inline = "点击[官网](https://example.com)查看";
        let (out, sel) = apply(inline, Selection::caret(inline.find("网").unwrap()), FormatCmd::Link);
        assert_eq!(out, "点击官网查看");
        assert_eq!(sel, Selection::caret("点击官".len()));

        let empty_url = "[示例]()";
        let (out, _) = apply(empty_url, Selection::caret(empty_url.find("示").unwrap()), FormatCmd::Link);
        assert_eq!(out, "示例");

        // 2. 空文本有 URL / 空文本空 URL 均整体删除。
        let no_text = "前[](https://example.com)后";
        let (out, sel) = apply(no_text, Selection::caret(no_text.find("https").unwrap()), FormatCmd::Link);
        assert_eq!(out, "前后");
        assert_eq!(sel, Selection::caret("前".len()));

        let empty_link = "[]()";
        let (out, sel) = apply(empty_link, Selection::caret(3), FormatCmd::Link);
        assert_eq!(out, "");
        assert_eq!(sel, Selection::caret(0));

        // 3. `<url>` 自动链接。
        let auto = "访问<https://example.com>首页";
        let (out, _) = apply(auto, Selection::caret(auto.find("example").unwrap()), FormatCmd::Link);
        assert_eq!(out, "访问https://example.com首页");

        // 4. 完整引用链接 `[text][ref]` 与快捷引用链接 `[label]`。
        let full_ref = "参考[文档][doc]\n\n[doc]: https://example.com";
        let (out, _) = apply(full_ref, Selection::caret(full_ref.find("档").unwrap()), FormatCmd::Link);
        assert_eq!(out, "参考文档\n\n[doc]: https://example.com");

        let short_ref = "参考[doc]\n\n[doc]: https://example.com";
        let (out, _) = apply(short_ref, Selection::caret(short_ref.find("oc").unwrap()), FormatCmd::Link);
        assert_eq!(out, "参考doc\n\n[doc]: https://example.com");

        // 5. 嵌套在加粗内的链接取消时保留外层 `**`。
        let nested = "**[链接](https://example.com)**";
        let (out, _) = apply(nested, Selection::caret(nested.find("接").unwrap()), FormatCmd::Link);
        assert_eq!(out, "**链接**");
    }

    #[test]
    fn block_insertions_split_at_caret_and_inherit_containers() {
        // 表格在段中拆分并保留前后段。
        let src = "前文后文";
        let (out, sel) = apply(
            src,
            Selection::caret("前文".len()),
            FormatCmd::TableWithSize { rows: 2, cols: 2 },
        );
        assert_eq!(
            out,
            "前文\n\n|  |  |\n| --- | --- |\n|  |  |\n\n后文"
        );
        assert_eq!(sel, Selection::caret("前文\n\n| ".len()));

        // 代码块有选区时将选区移入块体；链接引用选区含 `/` 填 url，否则填 label。
        let code_src = "前 fn foo() {} 后";
        let s = code_src.find("fn").unwrap();
        let e = code_src.find('}').unwrap() + 1;
        let (out, _) = apply(
            code_src,
            Selection { anchor: s, head: e },
            FormatCmd::CodeFence,
        );
        assert_eq!(out, "前 \n\n```\nfn foo() {}\n```\n\n 后");

        let url_src = "https://example.com";
        let (out, sel) = apply(
            url_src,
            Selection { anchor: 0, head: url_src.len() },
            FormatCmd::InsertLinkReference,
        );
        assert_eq!(out, "[label]: https://example.com");
        assert_eq!(&out[sel.range()], "label");

        let label_src = "docs";
        let (out, sel) = apply(
            label_src,
            Selection { anchor: 0, head: label_src.len() },
            FormatCmd::InsertLinkReference,
        );
        assert_eq!(out, "[docs]: url");
        assert_eq!(&out[sel.range()], "url");

        // 列表项中间插入 `[TOC]` 继承列表缩进不打断列表。
        let list_src = "- 甲乙\n- 丙";
        let (out, _) = apply(list_src, Selection::caret("- 甲".len()), FormatCmd::InsertToc);
        assert_eq!(out, "- 甲\n\n  [TOC]\n\n  乙\n- 丙");

        // 嵌套引用 Alert 切换保留层数不压平。
        let nested_alert = "> > [!NOTE]\n> > 正文";
        let (out, _) = apply(
            nested_alert,
            Selection::caret(nested_alert.find("正文").unwrap()),
            FormatCmd::Alert(AlertKind::Tip),
        );
        assert_eq!(out, "> > [!TIP]\n> > 正文");

        // 列表中包裹 Alert 保留续行缩进。
        let list_alert = "- 提示";
        let (out, _) = apply(
            list_alert,
            Selection::caret(list_alert.find("提示").unwrap()),
            FormatCmd::Alert(AlertKind::Note),
        );
        assert_eq!(out, "-\n\n  > [!NOTE]\n  > 提示");

        // 缩进代码块内点击 CodeFence 不注入围栏。
        let indented = "    let a = 1;";
        let (out, sel) = apply(indented, Selection::caret(6), FormatCmd::CodeFence);
        assert_eq!(out, indented);
        assert_eq!(sel, Selection::caret(6));
    }

    #[test]
    fn heading_quote_and_list_preserve_caret_and_selection() {
        // 标题转换与升降级保留光标相对偏移。
        let (out, sel) = apply("hello", Selection::caret(2), FormatCmd::Heading(2));
        assert_eq!(out, "## hello");
        assert_eq!(sel, Selection::caret(5));

        let (out, sel) = apply(&out, sel, FormatCmd::PromoteHeading);
        assert_eq!(out, "# hello");
        assert_eq!(sel, Selection::caret(4));

        let (out, sel) = apply(&out, sel, FormatCmd::Paragraph);
        assert_eq!(out, "hello");
        assert_eq!(sel, Selection::caret(2));

        // 引用整块解包保留原光标位置，不再飞到块尾。
        let q = "> 第一段\n>\n> 第二段";
        let caret = q.find("一").unwrap();
        let (out, sel) = apply(q, Selection::caret(caret), FormatCmd::Quote);
        assert_eq!(out, "第一段\n\n第二段");
        assert_eq!(sel, Selection::caret(out.find("一").unwrap()));

        // 多行引用选区切换保留选区范围。
        let multi = "甲\n乙";
        let (out, sel) = apply(
            multi,
            Selection { anchor: 0, head: multi.len() },
            FormatCmd::Quote,
        );
        assert_eq!(out, "> 甲\n> 乙");
        assert_eq!(&out[sel.range()], "甲\n> 乙");

        // 嵌套列表选区切换与取消保留选区范围。
        let nested_ul = "- 父\n  - 子甲\n  - 子乙";
        let s = nested_ul.find("子甲").unwrap();
        let e = nested_ul.find("子乙").unwrap() + "子乙".len();
        let (ol, sel) = apply(
            nested_ul,
            Selection { anchor: s, head: e },
            FormatCmd::OrderedList,
        );
        assert!(ol.contains("1. 子甲\n  2. 子乙"), "{ol:?}");
        assert!(sel.range().start < sel.range().end);
    }

    #[test]
    fn closest_block_insert_and_delete_inside_list_and_quote() {
        // 列表项首段前插入空段（保留在同一列表项内）。
        let list = "- 第一项\n- 第二项";
        let (out, sel) = apply(
            list,
            Selection::caret(list.find("第一项").unwrap()),
            FormatCmd::InsertParagraphBefore,
        );
        assert_eq!(out, "- \n\n  第一项\n- 第二项");
        assert_eq!(sel, Selection::caret(2));

        // 列表项第 2 子段前插入缩进空子段。
        let multi_sub = "- 首段\n\n  次段";
        let (out, sel) = apply(
            multi_sub,
            Selection::caret(multi_sub.find("次段").unwrap()),
            FormatCmd::InsertParagraphBefore,
        );
        assert_eq!(out, "- 首段\n\n  \n\n  次段");
        assert_eq!(sel, Selection::caret("- 首段\n\n  ".len()));

        // DeleteBlock 在列表项内仅删除当前项并重排剩余有序兄弟。
        let ol = "1. 甲\n2. 乙\n3. 丙";
        let (out, _) = apply(
            ol,
            Selection::caret(ol.find("乙").unwrap()),
            FormatCmd::DeleteBlock,
        );
        assert_eq!(out, "1. 甲\n2. 丙");

        // DeleteBlock 在引用块内仅删除当前段，保留其余段。
        let q = "> 首段\n>\n> 次段";
        let (out, _) = apply(
            q,
            Selection::caret(q.find("次段").unwrap()),
            FormatCmd::DeleteBlock,
        );
        assert_eq!(out, "> 首段");

        // InsertParagraphBefore / After 在引用内保留引用层级（沿用 visibility 引擎的 `>\n> ` 规范）。
        let (out, _) = apply(
            q,
            Selection::caret(q.find("首段").unwrap()),
            FormatCmd::InsertParagraphAfter,
        );
        assert_eq!(out, "> 首段\n>\n> \n> 次段");
    }

    #[test]
    fn inline_boundaries_mixed_selection_and_clear_format() {
        // 1. 光标停在 `|**bold**` 之前或 `**bold**|` 之后不误取消（严格内部判定）。
        let b = "**bold**";
        let md = Markdown::parse(b);
        assert!(md.inline_spans_strictly_at(0).is_empty());
        assert!(md.inline_spans_strictly_at(b.len()).is_empty());
        assert!(!md.inline_spans_strictly_at(3).is_empty());

        // 光标停在 `**bold**|` 右侧不误取消，而是插入新的空定界符 `****`（总计 6 个星号）。
        let (out_after, sel_after) = apply("**bold**", Selection::caret(8), FormatCmd::Bold);
        assert_eq!(out_after, "**bold******");
        assert_eq!(sel_after, Selection::caret(10));

        // 2. 两侧均为标点/空白时不扩词，直接插入空定界符。
        let (out_punct, sel_punct) = apply("a , 。 b", Selection::caret("a , ".len()), FormatCmd::Bold);
        assert_eq!(out_punct, "a , ****。 b");
        assert_eq!(sel_punct, Selection::caret("a , **".len()));

        // 3. 混合选区 `hello **world**` 再加粗：先去内部重复标记再整体包裹一次。
        let mix_src = "hello **world**";
        let (out_mix, _) = apply(
            mix_src,
            Selection { anchor: 0, head: mix_src.len() },
            FormatCmd::Bold,
        );
        assert_eq!(out_mix, "**hello world**");

        // 4. 全覆盖加粗文本 `**foo** **bar**` 再加粗：直接取消。
        let full_cov = "**foo** **bar**";
        let (out_uncov, _) = apply(
            full_cov,
            Selection { anchor: 0, head: full_cov.len() },
            FormatCmd::Bold,
        );
        assert_eq!(out_uncov, "foo bar");

        // 5. ClearFormat 仅剥离行内格式标记，保留 `# ` / `> ` / `- ` 前缀与 `:smile:` 源码。
        let styled_heading = "# **加粗** *斜体* :smile:";
        let (out_clear, _) = apply(
            styled_heading,
            Selection { anchor: 0, head: styled_heading.len() },
            FormatCmd::ClearFormat,
        );
        assert_eq!(out_clear, "# 加粗 斜体 :smile:");

        // 6. ClearFormat 支持空定界符 `~~~~` 与 `[]()`。
        let empty_strike = "前 ~~~~ 后";
        let (out_es, sel_es) = apply_live(
            empty_strike,
            Selection::caret("前 ~~".len()),
            FormatCmd::ClearFormat,
        );
        assert_eq!(out_es, "前  后");
        assert_eq!(sel_es, Selection::caret("前 ".len()));
    }
}
