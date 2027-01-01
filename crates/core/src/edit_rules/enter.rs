//! 回车分块、原子锁定围栏/公式/YAML/分割线/TOC/表格、列表续写与退出容器规则。

use super::{
    EditOptions, EditPlan, apply_renumber_tail, edit, effective_newline,
    next_line_is_non_empty, plan_visible_blank_line_enter, plan_visible_blank_paragraph_before,
    replace,
};
use crate::list::ListDoc;
use crate::list::ops::{
    next_list_item_prefix, plan_empty_quote_enter, plan_list_subparagraph_enter,
    plan_upstream_item,
};
use crate::{
    BlockKind, Continuation, LinePrefix, Markdown, OrderedListStyle, Selection,
    continuation_with_style, parse_prefix,
};

/// 回车触发模式：普通回车、软换行（`Shift+Enter`）与项内/引用内分段（`Ctrl+Enter`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnterMode {
    Normal,
    Soft,
    Ctrl,
}

/// 判断整行（去掉首尾空白后）是否为 CommonMark 水平分割线（3+ 同款 `-`/`*`/`_`，中间允许空格/制表符）。
fn is_ascii_hr_line(trimmed: &str) -> bool {
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    if !matches!(first, b'-' | b'*' | b'_') {
        return false;
    }
    let mut count = 0usize;
    for b in trimmed.bytes() {
        if b == first {
            count += 1;
        } else if !matches!(b, b' ' | b'\t') {
            return false;
        }
    }
    count >= 3
}

/// 结合容器上下文解析水平分割线（支持顶层、引用内、嵌套列表内及引用内列表）。
/// 返回 `(line_prefix, sep_line, normalized_hr)`；无容器归属的 4+ 空格缩进或代码块/公式块/HTML 块内返回 `None`。
fn parse_hr_line_in_context(
    text: &str,
    md: &Markdown,
    start: usize,
    line: &str,
    remap_cjk: bool,
) -> Option<(String, String, String)> {
    if md.code_block_at(start).is_some()
        || md.html_block_at(start).is_some()
        || md.math.iter().any(|m| {
            m.kind == crate::MathKind::Display && m.range.start <= start && start < m.range.end
        })
    {
        return None;
    }
    let parsed = parse_prefix(line);
    let (cur_quote, cur_indent, tail_raw) = match parsed.as_ref() {
        Some(pre) if !pre.marker.is_empty() => return None,
        Some(pre) if !pre.quote.is_empty() => {
            (pre.quote.as_str(), pre.indent.as_str(), &line[pre.content..])
        }
        _ => {
            let ws = line
                .bytes()
                .take_while(|&b| b == b' ' || b == b'\t')
                .count();
            ("", &line[..ws], &line[ws..])
        }
    };
    let tail = tail_raw.trim_end_matches([' ', '\t']);
    let hr = if is_ascii_hr_line(tail) {
        tail.to_owned()
    } else if remap_cjk && is_cjk_dash_line(tail, 3) {
        "---".to_owned()
    } else {
        return None;
    };
    let owns_list = !cur_indent.is_empty()
        && find_owning_list_item(text, md, start, line, cur_quote, cur_indent).is_some();
    let in_container = !cur_quote.is_empty()
        || owns_list
        || md.quote_depth(start) > 0
        || md.item_depth_on_line(start, line) > 0
        || md.in_footnote_def_block(start);
    let indent_cols = crate::list::indent_columns_cm(cur_indent);
    if !in_container && (indent_cols > 3 || cur_indent.contains('\t')) {
        return None;
    }
    let line_prefix = if in_container {
        format!("{cur_quote}{cur_indent}")
    } else {
        String::new()
    };
    let sep_line = cur_quote.trim_end().to_owned();
    Some((line_prefix, sep_line, hr))
}

/// 解析位于列表项首行（含无序、有序、任务与引用内列表）的水平分割线。
/// 与无序标记同字符碰撞且含内部空格的纯分割线（如 `- - - -` / `* * * *`）不视作列表分割线。
fn parse_list_item_hr_line(
    md: &Markdown,
    start: usize,
    line: &str,
    remap_cjk: bool,
) -> Option<(LinePrefix, String)> {
    if md.code_block_at(start).is_some()
        || md.html_block_at(start).is_some()
        || md.math.iter().any(|m| {
            m.kind == crate::MathKind::Display && m.range.start <= start && start < m.range.end
        })
    {
        return None;
    }
    let pre = parse_prefix(line)?;
    if pre.marker.is_empty() {
        return None;
    }
    let body_start = pre.body_start();
    let tail = line[body_start..].trim_end_matches([' ', '\t']);
    let hr = if is_ascii_hr_line(tail) {
        let first = tail.as_bytes()[0];
        let marker_ch = pre.marker.as_bytes()[0];
        if pre.task.is_none()
            && matches!(marker_ch, b'-' | b'*')
            && first == marker_ch
            && !tail.bytes().all(|b| b == first)
        {
            return None;
        }
        tail.to_owned()
    } else if remap_cjk && is_cjk_dash_line(tail, 3) {
        "---".to_owned()
    } else {
        return None;
    };
    Some((pre, hr))
}

/// 判断水平分割线之前是否缺少与上一行非空内容之间的分隔空行（防止上方文字变为 Setext H2）。
fn prev_line_needs_hr_separator(text: &str, start: usize, quote_depth: usize) -> bool {
    if start == 0 {
        return false;
    }
    let Some(before) = text[..start]
        .strip_suffix("\r\n")
        .or_else(|| text[..start].strip_suffix('\n'))
    else {
        return false;
    };
    let prev_start = before.rfind('\n').map_or(0, |i| i + 1);
    let prev = &before[prev_start..];
    if quote_depth == 0 {
        !prev.trim().is_empty()
    } else {
        !prev.trim().is_empty()
            && !(crate::list::is_pure_quote_blank_line(prev)
                && crate::list::quote_depth_of(prev) == quote_depth)
    }
}

/// 构造水平分割线回车编辑计划（上方缺失分隔空行时自动补齐，下方保留容器前缀并落入可见空段）。
fn build_hr_enter_plan(
    text: &str,
    start: usize,
    line_raw_end: usize,
    nl: &str,
    line_prefix: &str,
    sep_line: &str,
    hr: &str,
) -> EditPlan {
    let quote_depth = crate::list::quote_depth_of(sep_line);
    let prefix = if prev_line_needs_hr_separator(text, start, quote_depth) {
        format!("{sep_line}{nl}")
    } else {
        String::new()
    };
    let tail = if !sep_line.is_empty() {
        format!("{nl}{sep_line}{nl}{line_prefix}")
    } else if !line_prefix.is_empty() {
        format!("{nl}{nl}{line_prefix}")
    } else {
        format!("{nl}{nl}")
    };
    let replacement = format!("{prefix}{line_prefix}{hr}{tail}");
    let caret = start + replacement.len();
    edit(start..line_raw_end, replacement, caret)
}

/// 判断是否为中文破折号组成的分割线/YAML 触发行（如 `———`、`——`）。
fn is_cjk_dash_line(trimmed: &str, min_count: usize) -> bool {
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == '—' {
            count += 1;
        } else {
            return false;
        }
    }
    count >= min_count
}

/// 解析待提交的代码块围栏后缀（≥3 个 `` ` `` / `~` / 中文 `·` + 可选语言 info）。
fn parse_fence_tail(rest: &str, remap_cjk: bool) -> Option<(char, usize, &str)> {
    let ch = rest.chars().next()?;
    let allowed = matches!(ch, '`' | '~') || (remap_cjk && ch == '·');
    if !allowed {
        return None;
    }
    let count = rest.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return None;
    }
    let info = &rest[count * ch.len_utf8()..];
    if ch == '`' && info.contains('`') {
        return None;
    }
    if ch == '·' && info.contains('·') {
        return None;
    }
    Some((ch, count, info.trim()))
}

/// 锁定围栏/公式块时计算与下一非空行之间的分隔串：
/// 若块与下一行同处引用内，保留共有层级的无尾随空格 `>` 分隔行，防止拆分引用块。
fn container_sep_after(text: &str, end: usize, open_prefix: &str, nl: &str) -> String {
    let rest = &text[end..];
    let Some(after_nl) = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')) else {
        return String::new();
    };
    let next_end = after_nl.find('\n').unwrap_or(after_nl.len());
    let next_line = after_nl[..next_end].trim_end_matches('\r');
    if next_line.trim().is_empty() {
        return String::new();
    }
    let cur_quote_depth = parse_prefix(open_prefix).map_or(0, |p| p.quote_depth());
    if cur_quote_depth > 0 {
        let shared = cur_quote_depth.min(crate::list::quote_depth_of(next_line));
        if shared > 0 {
            return format!("{nl}{}", "> ".repeat(shared).trim_end());
        }
    }
    nl.to_owned()
}

/// 结合容器上下文解析待提交的代码块围栏行：
/// 返回 `(open_prefix, body_indent, fence_char, count, lang)`。
/// 覆盖三种形态：
/// 1. 列表项同行（`- ```rust`、`  1. ```py`、`> - ``` `）；
/// 2. 任意层级列表缩进续行 / 引用内列表续行（含 L2+ 4+ 空格、Tab 及空项下首空续行）；
/// 3. 顶层 / 普通引用（0–3 空格，顶层误带 1–3 空格规整至列 0）。
fn parse_pending_fence_in_context(
    text: &str,
    md: &Markdown,
    start: usize,
    line: &str,
    opts: &EditOptions,
) -> Option<(String, String, char, usize, String)> {
    // 1. 列表项同行围栏（如 `- ```rust`、`1. ```py`、`> - ``` `），仅在无任务复选框时触发。
    if let Some(pre) = parse_prefix(line)
        && !pre.marker.is_empty()
        && pre.task.is_none()
    {
        let after = &line[pre.content..];
        let extra_ws = after.bytes().take_while(|&b| b == b' ').count();
        if extra_ws <= 3
            && let Some((ch, count, lang)) =
                parse_fence_tail(&after[extra_ws..], opts.remap_cjk_punctuation)
        {
            let open_prefix = line[..pre.content].to_owned();
            let body_indent = pre.item_continuation_indent(opts.indent);
            return Some((open_prefix, body_indent, ch, count, lang.to_owned()));
        }
    }

    // 2. 引用/列表续行或顶层围栏。
    let parsed = parse_prefix(line);
    let (cur_quote, cur_indent, rest) = match parsed.as_ref() {
        Some(pre) if pre.marker.is_empty() && !pre.quote.is_empty() => {
            (pre.quote.as_str(), pre.indent.as_str(), &line[pre.content..])
        }
        None => {
            let ws = line
                .bytes()
                .take_while(|&b| b == b' ' || b == b'\t')
                .count();
            ("", &line[..ws], &line[ws..])
        }
        _ => return None,
    };
    let (ch, count, lang) = parse_fence_tail(rest, opts.remap_cjk_punctuation)?;
    let owns_list = !cur_indent.is_empty()
        && find_owning_list_item(text, md, start, line, cur_quote, cur_indent).is_some();
    let in_container = !cur_quote.is_empty()
        || owns_list
        || md.quote_depth(start) > 0
        || md.item_depth_on_line(start, line) > 0
        || md.in_footnote_def_block(start);
    let indent_cols = crate::list::indent_columns_cm(cur_indent);
    if !in_container && (indent_cols > 3 || cur_indent.contains('\t')) {
        return None;
    }
    let effective_indent = if in_container {
        format!("{cur_quote}{cur_indent}")
    } else {
        String::new()
    };
    Some((
        effective_indent.clone(),
        effective_indent,
        ch,
        count,
        lang.to_owned(),
    ))
}

/// 结合容器上下文解析待提交的块级数学公式 `$$` 行：返回 `(open_prefix, body_indent)`。
fn parse_pending_math_in_context(
    text: &str,
    md: &Markdown,
    start: usize,
    line: &str,
    opts: &EditOptions,
) -> Option<(String, String)> {
    // 1. 列表项同行 `- $$` / `1. $$` / `> - $$`。
    if let Some(pre) = parse_prefix(line)
        && !pre.marker.is_empty()
        && pre.task.is_none()
    {
        let after = &line[pre.content..];
        let extra_ws = after.bytes().take_while(|&b| b == b' ').count();
        if extra_ws <= 3 && after[extra_ws..].trim_end_matches([' ', '\t']) == "$$" {
            let open_prefix = line[..pre.content].to_owned();
            let body_indent = pre.item_continuation_indent(opts.indent);
            return Some((open_prefix, body_indent));
        }
    }

    // 2. 任意层级列表续行 / 引用内 / 顶层 0–3 空格。
    let parsed = parse_prefix(line);
    let (cur_quote, cur_indent, rest) = match parsed.as_ref() {
        Some(pre) if pre.marker.is_empty() && !pre.quote.is_empty() => {
            (pre.quote.as_str(), pre.indent.as_str(), &line[pre.content..])
        }
        None => {
            let ws = line
                .bytes()
                .take_while(|&b| b == b' ' || b == b'\t')
                .count();
            ("", &line[..ws], &line[ws..])
        }
        _ => return None,
    };
    if rest.trim_end_matches([' ', '\t']) != "$$" {
        return None;
    }
    let owns_list = !cur_indent.is_empty()
        && find_owning_list_item(text, md, start, line, cur_quote, cur_indent).is_some();
    let in_container = !cur_quote.is_empty()
        || owns_list
        || md.quote_depth(start) > 0
        || md.item_depth_on_line(start, line) > 0
        || md.in_footnote_def_block(start);
    let indent_cols = crate::list::indent_columns_cm(cur_indent);
    if !in_container && (indent_cols > 3 || cur_indent.contains('\t')) {
        return None;
    }
    let prefix = format!("{cur_quote}{cur_indent}");
    Some((prefix.clone(), prefix))
}

/// 解析位于 `item_start` 所在行的所属列表项前缀（任务复选框由 `LinePrefix.task` 统一承载）。
fn parse_owner_item_at(text: &str, item_start: usize) -> Option<LinePrefix> {
    let ls = text[..item_start.min(text.len())]
        .rfind('\n')
        .map_or(0, |i| i + 1);
    let le = text[ls..].find('\n').map_or(text.len(), |i| ls + i);
    let owner_line = text[ls..le].trim_end_matches('\r');
    let owner_pre = parse_prefix(owner_line)?;
    if owner_pre.marker.is_empty() {
        return None;
    }
    Some(owner_pre)
}

/// 定位当前列表续行（非空续行或 `Shift+Enter` 刚产生的带缩进空续行）所属的最内层列表项。
pub(super) fn find_owning_list_item(
    text: &str,
    md: &Markdown,
    start: usize,
    line: &str,
    cur_quote: &str,
    cur_indent: &str,
) -> Option<LinePrefix> {
    if cur_indent.is_empty() {
        return None;
    }
    if md.html_block_at(start).is_some()
        || md.tables.iter().any(|t| t.start <= start && start < t.end)
        || md.math.iter().any(|m| {
            m.kind == crate::MathKind::Display && m.range.start <= start && start < m.range.end
        })
        || md.heading_prefix_range(start, line).is_some()
    {
        return None;
    }

    // 1. 优先复用已解析语法树中的最内层列表项（准确处理多层嵌套及外层项续行）。
    if let Some(mark) = md.item_mark_on_line(start, line)
        && let Some(owner_pre) = parse_owner_item_at(text, mark.item.start)
        && owner_pre.quote == cur_quote
    {
        return Some(owner_pre);
    }

    // 2. 向上扫描兜底：覆盖 `Shift+Enter` 空白续行、空列表项下首空续行与异步解析尚未完成时的刚键入续行。
    let cur_indent_cols = crate::list::indent_columns_cm(cur_indent);
    let mut scan = start;
    let mut bare_blanks = 0usize;
    while scan > 0 {
        let before = text[..scan]
            .strip_suffix("\r\n")
            .or_else(|| text[..scan].strip_suffix('\n'))?;
        let prev_start = before.rfind('\n').map_or(0, |i| i + 1);
        let prev_line = &before[prev_start..];
        let prev_rest = if cur_quote.is_empty() {
            prev_line
        } else if let Some(rest) = prev_line.strip_prefix(cur_quote) {
            rest
        } else if prev_line.trim_end() == cur_quote.trim_end() {
            ""
        } else {
            return None;
        };
        if prev_rest.trim().is_empty() {
            if prev_rest.is_empty() {
                bare_blanks += 1;
                if bare_blanks >= 2 {
                    return None;
                }
            }
            scan = prev_start;
            continue;
        }
        bare_blanks = 0;

        let probe = md.list_probe_offset(prev_start, prev_line);
        let idx = md
            .item_marks
            .partition_point(|mark| mark.item.start <= probe);
        for mark in md.item_marks[..idx].iter().rev() {
            if probe >= mark.item.end {
                continue;
            }
            if let Some(owner_pre) = parse_owner_item_at(text, mark.item.start)
                && owner_pre.quote == cur_quote
                && crate::list::indent_columns_cm(&owner_pre.indent) < cur_indent_cols
            {
                return Some(owner_pre);
            }
        }

        if let Some(prev_pre) = parse_prefix(prev_line)
            && !prev_pre.marker.is_empty()
            && prev_pre.quote == cur_quote
            && crate::list::indent_columns_cm(&prev_pre.indent) < cur_indent_cols
        {
            return Some(prev_pre);
        }

        let prev_lead_len = prev_rest
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        if prev_lead_len > 0 {
            scan = prev_start;
            continue;
        }
        return None;
    }
    None
}

/// 列表项续行按 `Enter`：在所属列表项同一层级创建下一个同类型列表项，有序列表自动顺延重排。
#[allow(clippy::too_many_arguments)]
fn plan_list_continuation_enter(
    text: &str,
    r: std::ops::Range<usize>,
    start: usize,
    line: &str,
    line_raw_end: usize,
    nl: &str,
    md: &Markdown,
    opts: EditOptions,
    cur_quote: &str,
    cur_indent: &str,
) -> Option<EditPlan> {
    let owner_pre = find_owning_list_item(text, md, start, line, cur_quote, cur_indent)?;
    let next_prefix = next_list_item_prefix(&owner_pre, opts.indent, opts.ol_style);
    let indent_end = start + cur_quote.len() + cur_indent.len();
    let mut plan = if r.start <= indent_end {
        // 空续行（如 `- a\n  |`）或光标在续行正文起点（`- a\n  |world`）：
        // 原地将前导缩进替换为新列表项前缀，不残留多余空白行。
        let replace_end = indent_end.max(r.end);
        edit(
            start..replace_end,
            next_prefix.clone(),
            start + next_prefix.len(),
        )
    } else {
        replace(r, &format!("{nl}{next_prefix}"))
    };
    if owner_pre.ordered
        && opts.ol_style == OrderedListStyle::Increment
        && plan.range.end <= line_raw_end
    {
        apply_renumber_tail(
            text,
            line_raw_end,
            &owner_pre,
            owner_pre.number.unwrap_or(1).saturating_add(2),
            &mut plan,
        );
    }
    Some(plan)
}

/// 判断单行是否属于应排除在段落软折行拆段之外的特殊块行。
fn is_non_paragraph_soft_break_line(
    md: &Markdown,
    line_start: usize,
    line_raw_end: usize,
    line: &str,
) -> bool {
    line.trim().is_empty()
        || md.heading_prefix_range(line_start, line).is_some()
        || md.alert_on_line(line_start, line_raw_end).is_some()
        || md.link_def_on_line(line_start, line_raw_end).is_some()
        || md.footnote_def_at(line_start).is_some()
        || md.setext_underline(line_start)
        || md.html_block_at(line_start).is_some()
        || md.code_block_at(line_start).is_some()
        || md.tables.iter().any(|t| t.start <= line_start && line_start < t.end)
        || md.math.iter().any(|m| {
            m.kind == crate::MathKind::Display
                && m.range.start <= line_start
                && line_start < m.range.end
        })
}

/// 返回某一行在所属段落内的 `(内容起点偏移, 拆段分隔符, 引用深度, 是否为列表项首行)`。
/// 列表与引用内拆段统一使用无脏尾随空格的标准分隔行（顶层 `\n`、引用内 `\n>`）。
fn paragraph_line_break_meta(
    start: usize,
    line: &str,
    md: &Markdown,
    nl: &str,
    _opts: &EditOptions,
) -> (usize, String, usize, bool) {
    if let Some(prefix) = parse_prefix(line) {
        if !prefix.marker.is_empty() {
            let qdepth = prefix.quote_depth();
            let sep = if qdepth == 0 {
                nl.to_owned()
            } else {
                format!("{nl}{}", prefix.quote.trim_end())
            };
            return (start + prefix.body_start(), sep, qdepth, true);
        }
        if !prefix.quote.is_empty() {
            let qdepth = prefix.quote_depth();
            if !prefix.indent.is_empty() && md.item_depth_on_line(start, line) > 0 {
                return (
                    start + prefix.quote.len() + prefix.indent.len(),
                    format!("{nl}{}", prefix.quote.trim_end()),
                    qdepth,
                    false,
                );
            }
            return (
                start + prefix.quote.len(),
                format!("{nl}{}", prefix.quote.trim_end()),
                qdepth,
                false,
            );
        }
    }
    let lead_len = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    if lead_len > 0 && md.item_depth_on_line(start, line) > 0 {
        return (start + lead_len, nl.to_owned(), 0, false);
    }
    (start, nl.to_owned(), 0, false)
}

/// 计算某一行在紧邻下一段行内跳过容器前缀/前导缩进后的正文起点字节偏移。
fn neighbor_content_start(line_start: usize, line: &str) -> usize {
    if let Some(prefix) = parse_prefix(line)
        && prefix.marker.is_empty()
        && !prefix.quote.is_empty()
    {
        return line_start + prefix.quote.len() + prefix.indent.len();
    }
    let lead_len = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    line_start + lead_len
}

/// 1:1 对标 Typora 1.14.9 `breakOn` / `h()`：
/// 在多行软折行段落（含引用块与列表项续行）中，当光标紧邻段内 `\n`（行尾 `dasa|` 或下一行行首 `|dasd`）
/// 按 `Shift+Enter` 时，不插入临时空行或 `\`，直接将段落拆为两段并将光标落至下一段正文起点。
#[allow(clippy::too_many_arguments)]
fn plan_adjacent_paragraph_soft_break(
    text: &str,
    r: std::ops::Range<usize>,
    start: usize,
    end: usize,
    line: &str,
    line_raw_end: usize,
    nl: &str,
    md: &Markdown,
    opts: &EditOptions,
) -> Option<EditPlan> {
    if r.start < start || r.end > line_raw_end {
        return None;
    }
    if is_non_paragraph_soft_break_line(md, start, line_raw_end, line) {
        return None;
    }
    let cur_line = text[..start].bytes().filter(|&b| b == b'\n').count();
    let owner = md.blocks_at_line(cur_line).next()?;
    let valid_owner = matches!(
        owner.kind,
        BlockKind::Paragraph | BlockKind::ListItem { .. }
    );
    if !valid_owner || owner.first_line >= owner.last_line {
        return None;
    }

    let (content_start, sep, cur_qdepth, is_list_item_head) =
        paragraph_line_break_meta(start, line, md, nl, opts);

    // 情形 A：行尾（或同行选区末尾贴合行尾），且下一行仍属于同一段落。
    if r.end == line_raw_end && cur_line < owner.last_line && end < text.len() {
        let next_start = end + 1;
        let next_end = text[next_start..]
            .find('\n')
            .map_or(text.len(), |i| next_start + i);
        let next_line = text[next_start..next_end].trim_end_matches('\r');
        let next_raw_end = next_start + next_line.len();
        if !is_non_paragraph_soft_break_line(md, next_start, next_raw_end, next_line) {
            let next_pre = parse_prefix(next_line);
            let next_starts_item = next_pre.as_ref().is_some_and(|p| !p.marker.is_empty());
            let next_qdepth = next_pre.as_ref().map_or(0, LinePrefix::quote_depth);
            let next_owner = md.blocks_at_line(cur_line + 1).next();
            let same_owner = next_owner.is_some_and(|b| {
                b.kind == owner.kind && b.first_line == owner.first_line && b.last_line == owner.last_line
            });
            if !next_starts_item && next_qdepth == cur_qdepth && same_owner {
                let next_caret = neighbor_content_start(next_start, next_line);
                let between = &text[line_raw_end..next_caret];
                let replacement = format!("{sep}{between}");
                let caret = r.start + replacement.len();
                return Some(edit(r.start..next_caret, replacement, caret));
            }
        }
    }

    // 情形 B：非首行正文起点（或同行选区起点贴合正文起点），且上一行仍属于同一段落。
    if !is_list_item_head && r.start == content_start && cur_line > owner.first_line && start > 0 {
        let prev_end = start - 1;
        let prev_start = text[..prev_end].rfind('\n').map_or(0, |i| i + 1);
        let prev_line = text[prev_start..prev_end].trim_end_matches('\r');
        let prev_raw_end = prev_start + prev_line.len();
        if !is_non_paragraph_soft_break_line(md, prev_start, prev_raw_end, prev_line) {
            let prev_pre = parse_prefix(prev_line);
            let prev_qdepth = prev_pre.as_ref().map_or(0, LinePrefix::quote_depth);
            let prev_owner = md.blocks_at_line(cur_line - 1).next();
            let same_owner = prev_owner.is_some_and(|b| {
                b.kind == owner.kind && b.first_line == owner.first_line && b.last_line == owner.last_line
            });
            if prev_qdepth == cur_qdepth && same_owner {
                let effective_sep = match prev_pre.as_ref() {
                    Some(pre) if !pre.marker.is_empty() => {
                        if pre.quote_depth() == 0 {
                            nl.to_owned()
                        } else {
                            format!("{nl}{}", pre.quote.trim_end())
                        }
                    }
                    _ => sep,
                };
                let between = &text[prev_raw_end..r.start];
                let replacement = format!("{effective_sep}{between}");
                let caret = prev_raw_end + replacement.len();
                return Some(edit(prev_raw_end..r.end, replacement, caret));
            }
        }
    }

    None
}

/// 在引用块内按 `Ctrl+Enter` 新建引用内段落（不跳出引用块；支持行中拆分、文末与中段可见空段）。
fn plan_quote_ctrl_enter(
    text: &str,
    r: std::ops::Range<usize>,
    start: usize,
    line_raw_end: usize,
    nl: &str,
    md: &Markdown,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, r.clone());
    let idx = doc.line_at_offset(r.start);
    let cur = doc.lines.get(idx)?;
    if cur.in_literal || cur.quote_depth == 0 {
        return None;
    }
    if md.alert_on_line(start, line_raw_end).is_some() {
        let q_prefix = cur.normalized_quote_prefix();
        return Some(replace(r, &format!("{nl}{q_prefix}")));
    }
    let qd = cur.quote_depth;
    let q_prefix = cur.normalized_quote_prefix();
    let q_sep = cur.quote_sep();
    if r.end >= cur.end && doc.line_at_offset(r.end) == idx {
        let (_, bound_end) = doc.quote_block_bounds(idx, qd);
        let next_nonblank = (idx + 1..bound_end).find(|&i| !doc.lines[i].is_gap_for(qd));
        if let Some(next_idx) = next_nonblank {
            let replace_end = doc.lines[next_idx].start;
            let head = format!("{nl}{q_sep}{nl}{q_prefix}");
            let caret = r.start + head.len();
            let replacement = format!("{head}{nl}{q_sep}{nl}");
            return Some(edit(r.start..replace_end, replacement, caret));
        }
    }
    Some(replace(r, &format!("{nl}{q_sep}{nl}{q_prefix}")))
}

pub fn plan_enter(text: &str, sel: Selection, md: &Markdown, soft: bool) -> EditPlan {
    plan_enter_with(text, sel, md, soft, EditOptions::default())
}

/// 兼容旧签名的回车编辑规划（`soft = true` 等价于 `EnterMode::Soft`，`false` 等价于 `EnterMode::Normal`）。
pub fn plan_enter_with(
    text: &str,
    sel: Selection,
    md: &Markdown,
    soft: bool,
    opts: EditOptions,
) -> EditPlan {
    let mode = if soft {
        EnterMode::Soft
    } else {
        EnterMode::Normal
    };
    plan_enter_mode(text, sel, md, mode, opts)
}

/// 统一回车编辑规划：支持 `Normal` / `Soft`（`Shift+Enter`）/ `Ctrl`（`Ctrl+Enter`），
/// 覆盖 FrontMatter、代码块缩进继承、围栏/公式/YAML/HR/TOC/表格锁定、列表项内多段、`upStream` 与引用块分段。
pub fn plan_enter_mode(
    text: &str,
    sel: Selection,
    md: &Markdown,
    mode: EnterMode,
    opts: EditOptions,
) -> EditPlan {
    let r = sel.range();
    let at = r.start;
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[start..end].trim_end_matches('\r');
    let line_raw_end = start + line.len();
    let nl = effective_newline(text, opts.default_line_ending);

    // 1. YAML Front Matter 正文：保留当前缩进。
    if md.front_matter.as_ref().is_some_and(|block| block.contains(&at))
        && !md.front_matter_fence(start)
    {
        let indent: String = text[start..at]
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .collect();
        return replace(r, &format!("{nl}{indent}"));
    }

    // 2. 已闭合代码块正文内部（含 ` ```\n``` ` 空内容块）：继承容器前缀与用户前导缩进，始终仅插入单个换行。
    let closed_code = md
        .code_block_at(at)
        .or_else(|| at.checked_sub(1).and_then(|p| md.code_block_at(p)))
        .filter(|b| {
            if b.fenced && b.close_line.is_none() {
                return false;
            }
            if b.content.is_empty() {
                b.fenced && b.close_line.is_some() && at == b.content.start
            } else {
                b.content.start <= at && at <= b.editable_content_end(text)
            }
        });
    if let Some(code) = closed_code {
        let line_end = start + line.len();
        let content_start = md.code_line_content_start(code, start, line_end).min(at);
        if !code.fenced {
            let container_prefix = super::paste::indented_code_continuation_prefix(
                text,
                md,
                code,
                start,
                line_end,
                content_start,
                &opts,
            );
            let visible_start = if content_start > start {
                content_start
            } else {
                code.range.start.clamp(start, line_end)
            };
            let user_indent: String = if at >= visible_start {
                text[visible_start..at]
                    .chars()
                    .take_while(|c| matches!(c, ' ' | '\t'))
                    .collect()
            } else {
                String::new()
            };
            return replace(r, &format!("{nl}{container_prefix}{user_indent}"));
        }
        let container_prefix = &text[start..content_start];
        let user_indent: String = text[content_start..at]
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .collect();
        return replace(r, &format!("{nl}{container_prefix}{user_indent}"));
    }

    // 2.1 已闭合块级数学公式正文内部（`$$...$$` / `\[...\]`）：
    //     仅插入单个换行并保留容器前缀与用户前导缩进，避免误走段落拆行把光标放到闭合围栏前。
    let closed_math = md.math.iter().find(|m| {
        if m.kind != crate::MathKind::Display {
            return false;
        }
        let body = super::display_math_body_range(text, m);
        r.start >= body.start && r.end <= body.end
    });
    if let Some(math) = closed_math {
        let multiline = math.open.end < math.content.start;
        let opening_line = text[..math.open.start].rfind('\n').map_or(0, |i| i + 1);
        let open_line_prefix = &text[opening_line..math.open.start];
        let container_prefix: String = if multiline {
            let prefix_len = math
                .display_body_prefix_len(open_line_prefix, line)
                .min(at - start);
            text[start..start + prefix_len].to_owned()
        } else if let Some(pre) = parse_prefix(open_line_prefix)
            && !pre.marker.is_empty()
        {
            pre.item_continuation_indent(opts.indent)
        } else {
            open_line_prefix.to_owned()
        };
        let user_indent: String = if multiline {
            let visible_start = (start + container_prefix.len()).min(at);
            text[visible_start..at]
                .chars()
                .take_while(|c| matches!(c, ' ' | '\t'))
                .collect()
        } else {
            String::new()
        };
        return replace(r, &format!("{nl}{container_prefix}{user_indent}"));
    }

    // 2.5 `Ctrl+Enter`（对标 Typora 1.14.18 `pressReturn(ctrl=true)`）：
    // 列表/任务项内新建子段落（不跳出列表）；引用块内新建引用段落（不跳出引用）；普通段落按标准 `\n\n` 分段。
    if mode == EnterMode::Ctrl {
        if let Some(plan) = plan_list_subparagraph_enter(text, sel, opts.clone(), nl) {
            return plan;
        }
        if let Some(plan) = plan_quote_ctrl_enter(text, r.clone(), start, line_raw_end, nl, md) {
            return plan;
        }
        if r.is_empty() && line.trim().is_empty() {
            return plan_visible_blank_line_enter(text, start, line_raw_end, at, nl);
        }
        return replace(r, &format!("{nl}{nl}"));
    }

    // 3. 软换行（Shift+Enter）：紧邻段内 `\n` 时对标 Typora 1.14.18 直接拆段并跳至下一段起点；
    //    其余场景（行中/段末）保持软换行，列表项与列表续行保留内容列缩进。
    if mode == EnterMode::Soft {
        if let Some(plan) = plan_adjacent_paragraph_soft_break(
            text,
            r.clone(),
            start,
            end,
            line,
            line_raw_end,
            nl,
            md,
            &opts,
        ) {
            return plan;
        }
        // 引用块内软换行空行（如 `> a\n> |`）连按第 2 次 `Shift+Enter`：干净拆出引用内新段（无尾随空格分隔行）。
        if r.is_empty()
            && let Some(prefix) = parse_prefix(line)
            && prefix.marker.is_empty()
            && !prefix.has_content
            && !prefix.quote.is_empty()
        {
            let doc = ListDoc::parse_around(text, at..at);
            let idx = doc.line_at_offset(at);
            if doc.is_quote_soft_break_blank(idx)
                && idx > 0
                && md
                    .alert_on_line(doc.lines[idx - 1].start, doc.lines[idx - 1].raw_end)
                    .is_none()
            {
                let q_prefix = doc.lines[idx].normalized_quote_prefix();
                let q_sep = doc.lines[idx].quote_sep();
                let replacement = format!("{q_sep}{nl}{q_prefix}");
                let caret = start + replacement.len();
                return edit(start..line_raw_end, replacement, caret);
            }
        }
        if let Some(prefix) = parse_prefix(line) {
            if !prefix.marker.is_empty() {
                let cont_indent = prefix.item_continuation_indent(opts.indent);
                return replace(r, &format!("{nl}{cont_indent}"));
            }
            if !prefix.quote.is_empty() {
                if !prefix.indent.is_empty()
                    && (md.item_depth_on_line(start, line) > 0 || !prefix.has_content)
                {
                    return replace(r, &format!("{nl}{}{}", prefix.quote, prefix.indent));
                }
                if md.quote_depth(start) > 0 {
                    return replace(r, &format!("{nl}{}", prefix.quote));
                }
            }
        }
        // 列表续行（或连续按 Shift+Enter 产生的带缩进空续行）沿用当前行前导缩进，不脱离列表项。
        let lead_len = line
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        if lead_len > 0 && (md.item_depth_on_line(start, line) > 0 || lead_len == line.len()) {
            return replace(r, &format!("{nl}{}", &line[..lead_len]));
        }
        return replace(r, nl);
    }

    // 4. 空选区行尾块级结构原子锁定（围栏代码块 / 数学块 / YAML / 分割线 / [TOC] / 表格）。
    let t = line.trim();
    if at == line_raw_end && r.is_empty() {
        // (a) 围栏代码块锁定（```` ``` ```` / `~~~` / 中文 `···` + 可选语言名，支持列表同行与任意深度列表续行）。
        if let Some((open_prefix, body_indent, ch, count, lang)) =
            parse_pending_fence_in_context(text, md, start, line, &opts)
        {
            let norm_ch = if ch == '·' { '`' } else { ch };
            let fence: String = std::iter::repeat_n(norm_ch, count).collect();
            let effective_lang = if lang.is_empty() {
                opts.default_code_lang_markdown
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
            } else {
                lang.as_str()
            };
            let open = format!("{open_prefix}{fence}{effective_lang}");
            let close = format!("{body_indent}{fence}");
            let sep_after = container_sep_after(text, end, &open_prefix, nl);
            let replacement = format!("{open}{nl}{body_indent}{nl}{close}{sep_after}");
            let caret = start + open.len() + nl.len() + body_indent.len();
            return edit(start..line_raw_end, replacement, caret);
        }

        // (b) 块级数学公式 `$$` 锁定（支持列表同行 `- $$` 与任意深度列表续行）。
        if let Some((open_prefix, body_indent)) =
            parse_pending_math_in_context(text, md, start, line, &opts)
        {
            let sep_after = container_sep_after(text, end, &open_prefix, nl);
            let replacement = format!("{open_prefix}$${nl}{body_indent}{nl}{body_indent}$${sep_after}");
            let caret = start + open_prefix.len() + 2 + nl.len() + body_indent.len();
            return edit(start..line_raw_end, replacement, caret);
        }

        // (c) 首行 YAML Front Matter（`---` 或中文 `———` / `——`）。
        if start == 0
            && (t == "---" || (opts.remap_cjk_punctuation && is_cjk_dash_line(t, 2)))
        {
            let replacement = format!("---{nl}{nl}---");
            return edit(start..line_raw_end, replacement, 3 + nl.len());
        }

        // (d) 水平分割线（`---` / `***` / `___` / `****` 或非首行中文 `———`，含引用/列表前缀；
        //     上方紧邻非空行时自动前插分隔空行，避免将上方文字误变为 Setext H2；首行 `---` 与 `——` 已在 (c) 走 YAML）。
        if let Some((line_prefix, sep_line, hr)) =
            parse_hr_line_in_context(text, md, start, line, opts.remap_cjk_punctuation)
        {
            return build_hr_enter_plan(text, start, line_raw_end, nl, &line_prefix, &sep_line, &hr);
        }

        // (e) `[TOC]` / 中文 `【TOC】` 目录块锁定。
        if t.eq_ignore_ascii_case("[toc]")
            || (opts.remap_cjk_punctuation && t.eq_ignore_ascii_case("【toc】"))
        {
            let replacement = format!("[TOC]{nl}{nl}");
            let caret = start + "[TOC]".len() + 2 * nl.len();
            return edit(start..line_raw_end, replacement, caret);
        }

        // (f) 单行管道表头 `| a | b |` + Enter 建表。
        if md.tables.iter().all(|v| !v.contains(&start))
            && let Some(inner) = t.strip_prefix('|').and_then(|v| v.strip_suffix('|'))
            && !inner.trim().is_empty()
        {
            let mut escaped = false;
            let mut count = 1;
            for ch in inner.chars() {
                if ch == '|' && !escaped {
                    count += 1;
                }
                escaped = ch == '\\' && !escaped;
            }
            let rule = format!("|{}", " --- |".repeat(count));
            return edit(
                r,
                format!("{nl}{rule}{nl}|{}", "  |".repeat(count)),
                at + 2 * nl.len() + rule.len() + 2,
            );
        }
    }

    // 4.5 光标位于纯水平分割线内部（如 `--|-` / `> --|-`）时仍锁定整行并补齐上方分隔空行，避免拆断横线。
    if r.is_empty()
        && at > start
        && !(start == 0 && t == "---")
        && let Some((line_prefix, sep_line, hr)) =
            parse_hr_line_in_context(text, md, start, line, opts.remap_cjk_punctuation)
        && at > start + line_prefix.len()
    {
        return build_hr_enter_plan(text, start, line_raw_end, nl, &line_prefix, &sep_line, &hr);
    }

    // 4.6 列表项内分割线（如 `- ---|` / `- --|-` / `* ***|` / `- ___|` / `1. ---|` / `- [ ] ---|`）：
    //     保持列表上下文与原项分割线（中文 `———` 归一化为 `---`），并续建同级新列表项。
    if r.is_empty()
        && let Some((pre, hr)) =
            parse_list_item_hr_line(md, start, line, opts.remap_cjk_punctuation)
        && at > start + pre.body_start()
    {
        let body_start = pre.body_start();
        let next = next_list_item_prefix(&pre, opts.indent, opts.ol_style);
        let replacement = format!("{}{hr}{nl}{next}", &line[..body_start]);
        let caret = start + replacement.len();
        let mut plan = edit(start..line_raw_end, replacement, caret);
        if pre.ordered && opts.ol_style == OrderedListStyle::Increment {
            apply_renumber_tail(
                text,
                line_raw_end,
                &pre,
                pre.number.unwrap_or(1).saturating_add(2),
                &mut plan,
            );
        }
        return plan;
    }

    // 5. 列表与引用续写 / 退出（区分“第 1 段软换行续行”与“第 2+ 松散子段落”，严格对齐 Typora 1.14.18）。
    let parsed_prefix = parse_prefix(line);
    if parsed_prefix
        .as_ref()
        .is_none_or(|pre| pre.marker.is_empty())
    {
        let (cur_quote, cur_indent) = match parsed_prefix.as_ref() {
            Some(pre) => (pre.quote.as_str(), pre.indent.as_str()),
            None => {
                let lead = line
                    .bytes()
                    .take_while(|&b| b == b' ' || b == b'\t')
                    .count();
                ("", &line[..lead])
            }
        };
        if !cur_indent.is_empty() {
            let doc = ListDoc::parse_around(text, r.clone());
            let idx = doc.line_at_offset(at);
            // 紧贴在更深列表项下方的无空行懒续行（如 `- outer\n  - inner\n  lazy cont`）在 CommonMark 中
            // 属于 `inner` 第 1 段落，交由 `plan_list_continuation_enter`（优先查 `md.item_mark_on_line`）处理。
            let is_tight_lazy_cont = idx > 0
                && !doc.lines[idx - 1].is_gap_for(doc.lines[idx].quote_depth)
                && !doc.lines[idx - 1].is_indented_blank
                && doc.lines[idx - 1].indent_cols >= doc.lines[idx].indent_cols
                && !doc.lines[idx].is_indented_blank;
            if !is_tight_lazy_cont
                && let Some(owner_idx) = doc.owning_item(idx)
                && !doc.is_first_paragraph_in_item(owner_idx, idx)
            {
                // 第 2+ 子段落：空子段走 `upStream` 升为同级新列表项，非空子段继续在项内建新子段落。
                let is_empty_subpara = doc.lines[idx].is_indented_blank
                    || line[cur_quote.len() + cur_indent.len()..].trim().is_empty();
                if is_empty_subpara {
                    if let Some(plan) = plan_upstream_item(text, sel, opts.clone(), nl) {
                        return plan;
                    }
                } else if let Some(plan) = plan_list_subparagraph_enter(text, sel, opts.clone(), nl)
                {
                    return plan;
                }
            }
        }
        if let Some(plan) = plan_list_continuation_enter(
            text,
            r.clone(),
            start,
            line,
            line_raw_end,
            nl,
            md,
            opts.clone(),
            cur_quote,
            cur_indent,
        ) {
            return plan;
        }
    }
    if let Some(pre) = parsed_prefix {
        // 空列表/任务项（顶层/嵌套/引用内）：严格按 Typora `upStream` 逐层解包（嵌套先变父项可见空子段）。
        if !pre.marker.is_empty() && pre.is_empty_item(line) {
            if let Some(plan) = plan_upstream_item(text, sel, opts, nl) {
                return plan;
            }
            return replace(start..line_raw_end, &pre.quote);
        }
        // 纯空引用行：先区分由 `Shift+Enter` 产生的软换行空行（结束软换行并在引用内另起新段）
        // 与真正独立的空引用段（逐层退出引用至可见空段）。
        if pre.marker.is_empty() && !pre.has_content && !pre.quote.is_empty() {
            let doc = ListDoc::parse_around(text, at..at);
            let idx = doc.line_at_offset(at);
            if doc.is_quote_soft_break_blank(idx)
                && idx > 0
                && md
                    .alert_on_line(doc.lines[idx - 1].start, doc.lines[idx - 1].raw_end)
                    .is_none()
            {
                let qd = doc.lines[idx].quote_depth;
                let q_prefix = doc.lines[idx].normalized_quote_prefix();
                let q_sep = doc.lines[idx].quote_sep();
                let (_, bound_end) = doc.quote_block_bounds(idx, qd);
                let next_nonblank =
                    (idx + 1..bound_end).find(|&i| !doc.lines[i].is_gap_for(qd));
                if let Some(next_idx) = next_nonblank {
                    // 线性 k-1 模型：1 行分隔 `>` + 1 行可见空引用段 `> ` 即精确显示 1 个空段。
                    let replacement = format!("{q_sep}{nl}{q_prefix}{nl}");
                    let caret = start + q_sep.len() + nl.len() + q_prefix.len();
                    return edit(start..doc.lines[next_idx].start, replacement, caret);
                }
                let replacement = format!("{q_sep}{nl}{q_prefix}");
                let caret = start + replacement.len();
                return edit(start..line_raw_end, replacement, caret);
            }
            if let Some(plan) = plan_empty_quote_enter(text, sel, nl) {
                return plan;
            }
            return replace(start..line_raw_end, "");
        }
        // 已勾选或未勾选的非空任务项在正文起点回车：上方插入未勾选空任务，下方保留原勾选状态与正文。
        if let Some(task) = pre.task
            && task.has_trailing_space
            && r.is_empty()
            && at == start + pre.body_start()
        {
            let marker_start = pre.quote.len() + pre.indent.len();
            let orig_prefix = &line[marker_start..pre.body_start()];
            let upper = format!("{}{}{}[ ] ", pre.quote, pre.indent, pre.marker);
            let lower = format!("{}{}{}", pre.quote, pre.indent, orig_prefix);
            let replacement = format!("{upper}{nl}{lower}");
            let caret = start + replacement.len();
            return edit(start..at, replacement, caret);
        }
        // 引用内另起一段时，空的引用标记行分隔前后两段；若为 GFM 警告框首行（`> [!NOTE]`），
        // 对齐 Typora 直接续写下一行 `> `，不额外插入空 `>` 分隔行。
        if pre.marker.is_empty() && !pre.quote.is_empty() {
            if md.alert_on_line(start, line_raw_end).is_some() {
                return replace(r, &format!("{nl}{}", pre.quote));
            }
            // 若行尾下方紧邻同层纯空引用分隔行（如 `> a|\n>\n> b`），按线性 k-1 模型仅追加 1 行可见空引用段。
            if r.is_empty() && at == line_raw_end && line_raw_end < text.len() {
                let next_start = line_raw_end + 1;
                let next_raw_end = text[next_start..]
                    .find('\n')
                    .map_or(text.len(), |i| next_start + i);
                let next_line = text[next_start..next_raw_end].trim_end_matches('\r');
                if crate::list::is_pure_quote_blank_line(next_line)
                    && crate::list::quote_depth_of(next_line) == pre.quote_depth()
                {
                    let q_sep = pre.quote.trim_end();
                    let replacement = format!("{nl}{q_sep}{nl}{}", pre.quote);
                    let caret = at + replacement.len();
                    return edit(at..next_start + next_line.len(), replacement, caret);
                }
            }
            return replace(
                r,
                &format!("{nl}{}{nl}{}", pre.quote.trim_end(), pre.quote),
            );
        }
        if let Some(Continuation::Prefix(next)) =
            continuation_with_style(line, opts.indent, opts.ol_style)
        {
            // 对标 Typora 1.14.18 `splitAt`：任务项行中拆分继承原勾选态，行尾新建未勾选任务 `[ ] `。
            let task_suffix = if let Some(task) = pre.task.filter(|t| t.has_trailing_space) {
                let mid_line_split = r.start > start + pre.body_start() && r.end < line_raw_end;
                if mid_line_split && task.checked {
                    "[x] "
                } else {
                    "[ ] "
                }
            } else {
                ""
            };
            let mut plan = replace(r, &format!("{nl}{next}{task_suffix}"));
            if pre.ordered
                && opts.ol_style == OrderedListStyle::Increment
                && plan.range.end <= line_raw_end
            {
                apply_renumber_tail(
                    text,
                    line_raw_end,
                    &pre,
                    pre.number.unwrap_or(1).saturating_add(2),
                    &mut plan,
                );
            }
            return plan;
        }
    }

    // 6. ATX 标题行首回车：在上方插入可见空段；行中或行尾回车：拆分为普通正文段落（不延续 `#`）。
    if at == md.live_content_start(start, line) && md.heading_prefix_range(start, line).is_some() {
        return plan_visible_blank_paragraph_before(text, start, nl);
    }
    // 7. Typora 1.14.9 双换行空段 / 软换行退出 / 文末单换行 / 软折行拆分规则。
    if r.is_empty() && line.trim().is_empty() {
        return plan_visible_blank_line_enter(text, start, line_raw_end, at, nl);
    }
    if r.is_empty() && at == line_raw_end {
        let rest = &text[at..];
        if rest == nl {
            return edit(at..text.len(), format!("{nl}{nl}"), at + 2 * nl.len());
        }
        // 下方已有至少 1 个分隔空行（如 `a|\n\nb`）：线性 k-1 模型下仅追加 1 个换行，精确新建 1 个可见空段。
        if rest.starts_with(&format!("{nl}{nl}")) {
            return edit(at..at, nl, at + 2 * nl.len());
        }
        if next_line_is_non_empty(text, end) {
            let existing_nl_len = if rest.starts_with("\r\n") {
                2
            } else if rest.starts_with('\n') {
                1
            } else {
                0
            };
            return edit(at..at, nl, at + nl.len() + existing_nl_len);
        }
    }
    // 非空段首行行首且上方已有至少 1 个分隔空行（如 `abc\n\n|def`）：线性 k-1 下仅插入 1 个换行，严格 +1 个可见空段。
    if r.is_empty() && at == start && !line.trim().is_empty() && text[..start].ends_with(&format!("{nl}{nl}")) {
        return edit(at..at, nl, at + nl.len());
    }
    replace(r, &format!("{nl}{nl}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MarkdownOptions;

    fn apply(text: &str, caret: usize, soft: bool) -> (String, usize) {
        let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
        let plan = plan_enter(text, Selection::caret(caret), &md, soft);
        let mut out = text.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    }

    #[test]
    fn list_inline_and_nested_continuation_lock_code_and_math_blocks() {
        // 1. 空列表项同行 `- ```rust` + Enter → 标准 CommonMark 同行写法。
        let s1 = "- ```rust";
        let (out1, caret1) = apply(s1, s1.len(), false);
        assert_eq!(out1, "- ```rust\n  \n  ```");
        assert_eq!(caret1, "- ```rust\n  ".len());

        let s1_ol = "  1. ```py";
        let (out1_ol, caret1_ol) = apply(s1_ol, s1_ol.len(), false);
        assert_eq!(out1_ol, "  1. ```py\n     \n     ```");
        assert_eq!(caret1_ol, "  1. ```py\n     ".len());

        // 2. 空列表项下首空续行 `- \n  ```rust` + Enter 保留列表缩进不跳出列表。
        let s2 = "- \n  ```rust";
        let (out2, caret2) = apply(s2, s2.len(), false);
        assert_eq!(out2, "- \n  ```rust\n  \n  ```");
        assert_eq!(caret2, "- \n  ```rust\n  ".len());

        // 3. 2/3 级嵌套列表续行（4/6 空格）与中文 `···` / 引用内列表均正确锁定嵌套代码块。
        let s3 = "- a\n  - b\n    ```py";
        let (out3, caret3) = apply(s3, s3.len(), false);
        assert_eq!(out3, "- a\n  - b\n    ```py\n    \n    ```");
        assert_eq!(caret3, "- a\n  - b\n    ```py\n    ".len());

        let s4 = "- a\n  - b\n    - c\n      ···ts";
        let (out4, caret4) = apply(s4, s4.len(), false);
        assert_eq!(out4, "- a\n  - b\n    - c\n      ```ts\n      \n      ```");
        assert_eq!(caret4, "- a\n  - b\n    - c\n      ```ts\n      ".len());

        let s5 = "> - a\n>   ~~~go";
        let (out5, caret5) = apply(s5, s5.len(), false);
        assert_eq!(out5, "> - a\n>   ~~~go\n>   \n>   ~~~");
        assert_eq!(caret5, "> - a\n>   ~~~go\n>   ".len());

        // 4. 列表同行 `- $$` 与 L2 列表续行 `    $$` 锁定嵌套数学块。
        let m1 = "- $$";
        let (mout1, mcaret1) = apply(m1, m1.len(), false);
        assert_eq!(mout1, "- $$\n  \n  $$");
        assert_eq!(mcaret1, "- $$\n  ".len());

        let m2 = "- a\n  - b\n    $$";
        let (mout2, mcaret2) = apply(m2, m2.len(), false);
        assert_eq!(mout2, "- a\n  - b\n    $$\n    \n    $$");
        assert_eq!(mcaret2, "- a\n  - b\n    $$\n    ".len());

        // 5. 顶层 4 空格缩进代码块行不误触围栏锁定。
        let top_code = "普通段落\n\n    ```rust";
        let (out_top, _) = apply(top_code, top_code.len(), false);
        assert!(!out_top.ends_with("\n    ```"));
    }

    #[test]
    fn tab_after_list_marker_keeps_the_code_fence_in_the_item() {
        for input in ["-\t```rust", "1.\t```rust", "> -\t```rust"] {
            let (output, caret) = apply(input, input.len(), false);
            let markdown = Markdown::parse(&output);
            assert_eq!(markdown.code_blocks.len(), 1, "{output:?}");
            assert!(markdown.pending_fences.is_empty(), "{output:?}");
            let code = &markdown.code_blocks[0];
            assert!(code.close_line.is_some(), "{output:?}");
            assert_eq!(markdown.item_depth(caret), 1, "{output:?}");
        }
    }

    fn assert_caret_on_visible_blank_line(text: &str, caret: usize, label: &str) {
        let doc = crate::Document::new(text);
        let line = doc.line_at(caret);
        assert!(
            !crate::blocks::is_live_separator_blank_line(
                |i| doc.line(i).1.trim().is_empty(),
                line,
                doc.line_count(),
            ),
            "{label}: caret={caret} on line {line} is hidden in {text:?}"
        );
    }

    #[test]
    fn shift_enter_then_enter_always_lands_on_visible_paragraph() {
        // 1. 正文末尾 Shift+Enter → Enter：结束软换行直接另起标准新段（不残留多余空段）。
        let (s1, c1) = apply("abc", 3, true);
        assert_eq!(s1, "abc\n");
        let (s2, c2) = apply(&s1, c1, false);
        assert_eq!(s2, "abc\n\n");
        assert_eq!(c2, s2.len());
        assert_caret_on_visible_blank_line(&s2, c2, "paragraph_eof");

        // 2. 两段之间 Shift+Enter → Enter：在两段之间形成 1 个可见空段（线性 k-1）。
        let (m1, mc1) = apply("abc\n\ndef", 3, true);
        assert_eq!(m1, "abc\n\n\ndef");
        let (m2, mc2) = apply(&m1, mc1, false);
        assert_eq!(m2, "abc\n\n\n\ndef");
        assert_eq!(mc2, "abc\n\n".len());
        assert_caret_on_visible_blank_line(&m2, mc2, "between_paragraphs");

        // 3. 软折行正文行尾 Shift+Enter：直接拆段并将光标落至 `|def`，再按 Enter 严格新增 1 个可见空段。
        let (b1, bc1) = apply("abc\ndef", 3, true);
        assert_eq!(b1, "abc\n\ndef");
        assert_eq!(bc1, "abc\n\n".len());
        let (b2, bc2) = apply(&b1, bc1, false);
        assert_eq!(b2, "abc\n\n\ndef");
        assert_eq!(bc2, "abc\n\n\n".len());

        // 4. 空文档 Shift+Enter → Enter。
        let (e1, ec1) = apply("", 0, true);
        assert_eq!(e1, "\n");
        let (e2, ec2) = apply(&e1, ec1, false);
        assert_eq!(e2, "\n\n");
        assert_eq!(ec2, 1);
        assert_caret_on_visible_blank_line(&e2, ec2, "empty_doc");

        // 5. 连续空行及空格后按 Enter：单换行步进。
        let (o1, oc1) = apply("abc\n\n\n", 6, false);
        assert_eq!(o1, "abc\n\n\n\n");
        assert_caret_on_visible_blank_line(&o1, oc1, "odd_soft_breaks");

        let (sp, spc) = apply("abc\n   ", 7, false);
        assert_eq!(sp, "abc\n\n");
        assert_caret_on_visible_blank_line(&sp, spc, "soft_break_spaces");

        // 6. 已有可见空段继续按 Enter 按单换行步进新增 1 个可见空段。
        let (v1, vc1) = apply("abc\n\n", 5, false);
        assert_eq!(v1, "abc\n\n\n");
        assert_eq!(vc1, 6);
        assert_caret_on_visible_blank_line(&v1, vc1, "visible_empty_para");
    }

    #[test]
    fn hr_toc_and_heading_line_start_enter_stay_visible_before_following_or_preceding_blocks() {
        // HR / CJK HR / [TOC] 后紧跟非空行时按 Enter，落点不能被隐藏。
        let hr = "Hello\n\n---\nWorld";
        let (out, caret) = apply(hr, "Hello\n\n---".len(), false);
        assert_eq!(out, "Hello\n\n---\n\n\nWorld");
        assert_caret_on_visible_blank_line(&out, caret, "ascii_hr_before_text");

        let four_star_bof = "****\nWorld";
        let (out, caret) = apply(four_star_bof, "****".len(), false);
        assert_eq!(out, "****\n\n\nWorld");
        assert_caret_on_visible_blank_line(&out, caret, "four_star_bof_before_text");

        let (out, caret) = apply("****", "****".len(), false);
        assert_eq!(out, "****\n\n");
        assert_caret_on_visible_blank_line(&out, caret, "four_star_bof_eof");

        // 首行 --- 仍保持 YAML Front Matter 行为。
        let (yaml, yaml_caret) = apply("---", "---".len(), false);
        assert_eq!(yaml, "---\n\n---");
        assert_eq!(yaml_caret, 4);

        let cjk_hr = "Hello\n\n———\nWorld";
        let (out, caret) = apply(cjk_hr, "Hello\n\n———".len(), false);
        assert_eq!(out, "Hello\n\n---\n\n\nWorld");
        assert_caret_on_visible_blank_line(&out, caret, "cjk_hr_before_text");

        let toc = "[TOC]\nWorld";
        let (out, caret) = apply(toc, "[TOC]".len(), false);
        assert_eq!(out, "[TOC]\n\n\nWorld");
        assert_caret_on_visible_blank_line(&out, caret, "toc_before_text");

        // ATX 标题行首按 Enter 且上方是单换行 / 奇数空行时，上方新段必须可见。
        for (label, text, caret) in [
            ("after_single_nl", "Hello\n# Title", "Hello\n# ".len()),
            ("bof_single_nl", "\n# Title", "\n# ".len()),
            ("after_triple_nl", "Hello\n\n\n# Title", "Hello\n\n\n# ".len()),
        ] {
            let (out, next) = apply(text, caret, false);
            assert_caret_on_visible_blank_line(&out, next, label);
        }
    }

    #[test]
    fn enter_then_shift_enter_then_type_preserves_soft_break_in_paragraph() {
        use crate::{BlockTree, TopBlockKind, soft_break_hard_break_anchor};

        let apply_with_nl = |text: &str, caret: usize, soft: bool, nl: crate::edit_rules::LineEnding| {
            let opts = EditOptions {
                default_line_ending: nl,
                ..EditOptions::default()
            };
            let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
            let plan = plan_enter_with(text, Selection::caret(caret), &md, soft, opts);
            let mut out = text.to_owned();
            out.replace_range(plan.range, &plan.replacement);
            (out, plan.selection.head)
        };

        // 线性 k - 1 模型下，Enter → Shift+Enter 后输入首字无需插入 `\` 硬换行，上方可见空段天然保留。
        for (ending, nl) in [
            (crate::edit_rules::LineEnding::Lf, "\n"),
            (crate::edit_rules::LineEnding::Crlf, "\r\n"),
        ] {
            let (s1, c1) = apply_with_nl("abc", 3, false, ending);
            assert_eq!(s1, format!("abc{nl}{nl}"));
            let (s2, c2) = apply_with_nl(&s1, c1, true, ending);
            assert_eq!(s2, format!("abc{nl}{nl}{nl}"));
            assert_eq!(soft_break_hard_break_anchor(&s2, &(c2..c2)), None);

            let typed = format!("{s2}x");
            let md = Markdown::parse(&typed);
            let tree = BlockTree::build(&typed, &md);
            let kinds: Vec<_> = tree.items.iter().map(|b| b.kind).collect();
            assert_eq!(
                kinds,
                vec![
                    TopBlockKind::Paragraph,
                    TopBlockKind::Empty,
                    TopBlockKind::Paragraph
                ]
            );
        }

        // 2. 两段之间 Enter → Shift+Enter：线性 k-1 下无需 `\`，输入首字自动补分隔空行并保留空段。
        let (m1, mc1) = apply("abc\n\ndef", 3, false);
        assert_eq!(m1, "abc\n\n\ndef");
        let (m2, mc2) = apply(&m1, mc1, true);
        assert_eq!(m2, "abc\n\n\n\ndef");
        let sep = crate::empty_paragraph_trailing_separator(
            &m2,
            mc2,
            Some(&Markdown::parse(&m2)),
            EditOptions::default(),
        )
        .expect("两段间末空段输字应自动补分隔换行");
        let mut m_typed = m2.clone();
        m_typed.insert_str(mc2, &format!("x{sep}"));
        assert_eq!(m_typed, "abc\n\n\nx\n\ndef");
        let m_tree = BlockTree::build(&m_typed, &Markdown::parse(&m_typed));
        let m_kinds: Vec<_> = m_tree.items.iter().map(|b| b.kind).collect();
        assert_eq!(
            m_kinds,
            vec![
                TopBlockKind::Paragraph,
                TopBlockKind::Empty,
                TopBlockKind::Paragraph,
                TopBlockKind::Paragraph,
            ]
        );

        // 3. 软折行正文 Enter → Shift+Enter：线性 k-1 直接产生可见空段，不注入 `\`。
        let (b1, bc1) = apply("abc\ndef", 3, false);
        assert_eq!(b1, "abc\n\ndef");
        let (b2, bc2) = apply(&b1, bc1, true);
        assert_eq!(b2, "abc\n\n\ndef");
        assert_eq!(bc2, "abc\n\n\n".len());
        let b_tree = BlockTree::build(&b2, &Markdown::parse(&b2));
        let b_kinds: Vec<_> = b_tree.items.iter().map(|b| b.kind).collect();
        assert_eq!(
            b_kinds,
            vec![
                TopBlockKind::Paragraph,
                TopBlockKind::Empty,
                TopBlockKind::Paragraph,
            ]
        );

        // 4. 空文档 Enter → Shift+Enter：线性 k-1 模型不再依赖 `\` 锚点。
        let (e1, ec1) = apply("", 0, false);
        assert_eq!(e1, "\n\n");
        let (e2, ec2) = apply(&e1, ec1, true);
        assert_eq!(e2, "\n\n\n");
        assert_eq!(soft_break_hard_break_anchor(&e2, &(ec2..ec2)), None);

        // 5. 普通软换行、空段自身与文档头部单/双换行不误触发硬换行锚点。
        for (text, caret) in [
            ("abc\n", 4),
            ("abc\n\n", 5),
            ("abc\n\n\n\n", 7),
            ("\n", 1),
            ("\n\n", 2),
        ] {
            assert_eq!(
                soft_break_hard_break_anchor(text, &(caret..caret)),
                None,
                "不应触发: {text:?}"
            );
        }
    }

    #[test]
    fn typora_shift_enter_splits_paragraph_at_adjacent_newline() {
        use crate::{BlockTree, TopBlockKind, blocks::LIST_ITEM_GAP, blocks::PARAGRAPH_GAP};

        let apply_sel = |text: &str, sel: Selection, nl: crate::edit_rules::LineEnding| {
            let opts = EditOptions {
                default_line_ending: nl,
                ..EditOptions::default()
            };
            let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
            let plan = plan_enter_with(text, sel, &md, true, opts);
            let mut out = text.to_owned();
            out.replace_range(plan.range, &plan.replacement);
            (out, plan.selection.head)
        };

        // 1. 截图精确场景（LF & CRLF）：行尾 `dasa|` 与下一行行首 `|dasd` 均拆段并跳至 `|dasd`。
        for (ending, nl) in [
            (crate::edit_rules::LineEnding::Lf, "\n"),
            (crate::edit_rules::LineEnding::Crlf, "\r\n"),
        ] {
            let src = format!("asd{nl}dasa{nl}dasd{nl}dadsad");
            let eol = format!("asd{nl}dasa").len();
            let sol = format!("asd{nl}dasa{nl}").len();
            let expected = format!("asd{nl}dasa{nl}{nl}dasd{nl}dadsad");
            let expected_caret = format!("asd{nl}dasa{nl}{nl}").len();

            let (out_eol, caret_eol) = apply_sel(&src, Selection::caret(eol), ending);
            assert_eq!(out_eol, expected, "EOL 拆段失败: {ending:?}");
            assert_eq!(caret_eol, expected_caret, "EOL 光标落点错误: {ending:?}");

            let (out_sol, caret_sol) = apply_sel(&src, Selection::caret(sol), ending);
            assert_eq!(out_sol, expected, "SOL 拆段失败: {ending:?}");
            assert_eq!(caret_sol, expected_caret, "SOL 光标落点错误: {ending:?}");

            let tree = BlockTree::build(&out_eol, &Markdown::parse(&out_eol));
            assert_eq!(
                tree.items.iter().map(|b| b.kind).collect::<Vec<_>>(),
                vec![TopBlockKind::Paragraph, TopBlockKind::Paragraph]
            );
            assert_eq!(tree.items[1].gap_before, PARAGRAPH_GAP);
        }

        // 2. 行中与段末保持软换行（不拆段）。
        let (mid, mid_c) = apply("asd\ndasa\ndasd", "asd\nda".len(), true);
        assert_eq!(mid, "asd\nda\nsa\ndasd");
        assert_eq!(mid_c, "asd\nda\n".len());

        let (eof, eof_c) = apply("asd\ndasa\ndasd\ndadsad", "asd\ndasa\ndasd\ndadsad".len(), true);
        assert_eq!(eof, "asd\ndasa\ndasd\ndadsad\n");
        assert_eq!(eof_c, eof.len());

        // 3. 同行非空选区：先删选区再拆段，光标落至下一段正文起点。
        let src = "asd\ndasa\ndasd\ndadsad";
        let (sel_eol, sel_eol_c) = apply_sel(
            src,
            Selection { anchor: 6, head: 8 }, // 选中 "sa"
            crate::edit_rules::LineEnding::Lf,
        );
        assert_eq!(sel_eol, "asd\nda\n\ndasd\ndadsad");
        assert_eq!(sel_eol_c, "asd\nda\n\n".len());

        let (sel_sol, sel_sol_c) = apply_sel(
            src,
            Selection { anchor: 9, head: 11 }, // 选中 "da"
            crate::edit_rules::LineEnding::Lf,
        );
        assert_eq!(sel_sol, "asd\ndasa\n\nsd\ndadsad");
        assert_eq!(sel_sol_c, "asd\ndasa\n\n".len());

        // 4. 引用块多行段落（含行尾与行首）。
        let q = "> asd\n> dasa\n> dasd";
        let (q_eol, q_eol_c) = apply(q, "> asd\n> dasa".len(), true);
        assert_eq!(q_eol, "> asd\n> dasa\n>\n> dasd");
        assert_eq!(q_eol_c, "> asd\n> dasa\n>\n> ".len());

        let (q_sol, q_sol_c) = apply(q, "> asd\n> dasa\n> ".len(), true);
        assert_eq!(q_sol, "> asd\n> dasa\n>\n> dasd");
        assert_eq!(q_sol_c, "> asd\n> dasa\n>\n> ".len());

        let q_tree = BlockTree::build(&q_eol, &Markdown::parse(&q_eol));
        assert_eq!(q_tree.items[0].children.len(), 2);
        assert_eq!(q_tree.items[0].children[1].gap_before, PARAGRAPH_GAP);

        // 5. 列表项首行与续行（保持同一列表项内拆段，不拆断列表，分隔空行无尾随空格）。
        let l1 = "- asd\n  dasd";
        let (l1_eol, l1_eol_c) = apply(l1, "- asd".len(), true);
        assert_eq!(l1_eol, "- asd\n\n  dasd");
        assert_eq!(l1_eol_c, "- asd\n\n  ".len());

        let (l1_sol, l1_sol_c) = apply(l1, "- asd\n  ".len(), true);
        assert_eq!(l1_sol, "- asd\n\n  dasd");
        assert_eq!(l1_sol_c, "- asd\n\n  ".len());

        let l2 = "- asd\n  dasa\n  dasd";
        let (l2_eol, l2_eol_c) = apply(l2, "- asd\n  dasa".len(), true);
        assert_eq!(l2_eol, "- asd\n  dasa\n\n  dasd");
        assert_eq!(l2_eol_c, "- asd\n  dasa\n\n  ".len());

        let (l2_sol, l2_sol_c) = apply(l2, "- asd\n  dasa\n  ".len(), true);
        assert_eq!(l2_sol, "- asd\n  dasa\n\n  dasd");
        assert_eq!(l2_sol_c, "- asd\n  dasa\n\n  ".len());

        let l_tree = BlockTree::build(&l2_eol, &Markdown::parse(&l2_eol));
        assert_eq!(l_tree.items.len(), 1);
        assert_eq!(l_tree.items[0].children[0].children.len(), 2);
        assert_eq!(l_tree.items[0].children[0].children[1].gap_before, LIST_ITEM_GAP);

        // 6. 嵌套引用与引用内列表续行。
        let nq = "> > asd\n> > dasa\n> > dasd";
        let (nq_out, nq_c) = apply(nq, "> > asd\n> > dasa".len(), true);
        assert_eq!(nq_out, "> > asd\n> > dasa\n> >\n> > dasd");
        assert_eq!(nq_c, "> > asd\n> > dasa\n> >\n> > ".len());

        let ql = "> - asd\n>   dasa\n>   dasd";
        let (ql_out, ql_c) = apply(ql, "> - asd\n>   dasa".len(), true);
        assert_eq!(ql_out, "> - asd\n>   dasa\n>\n>   dasd");
        assert_eq!(ql_c, "> - asd\n>   dasa\n>\n>   ".len());

        // 7. 负例防护：相邻项/标题/分割线/Alert 首行不误拆。
        let (sib, sib_c) = apply("- a\n- b", "- a".len(), true);
        assert_eq!(sib, "- a\n  \n- b");
        assert_eq!(sib_c, "- a\n  ".len());

        let (hd, hd_c) = apply("abc\n# H1", 3, true);
        assert_eq!(hd, "abc\n\n# H1");
        assert_eq!(hd_c, 4);

        let (hr, hr_c) = apply("abc\n---", 3, true);
        assert_eq!(hr, "abc\n\n---");
        assert_eq!(hr_c, 4);

        let (al, al_c) = apply("> [!NOTE]\n> body", "> [!NOTE]".len(), true);
        assert_eq!(al, "> [!NOTE]\n> \n> body");
        assert_eq!(al_c, "> [!NOTE]\n> ".len());
    }

    #[test]
    fn hr_enter_after_non_empty_line_inserts_separator_to_prevent_setext_heading() {
        // 1. 顶层非空行下方输入 `---` / `***` / `___` / 中文 `———` 按回车：前插空行且不再成 Setext 标题。
        for (input, expected_out) in [
            ("文字\n---", "文字\n\n---\n\n"),
            ("文字\n***", "文字\n\n***\n\n"),
            ("文字\n___", "文字\n\n___\n\n"),
            ("文字\n———", "文字\n\n---\n\n"),
            ("文字\n  ---", "文字\n\n---\n\n"),
        ] {
            let (out, caret) = apply(input, input.len(), false);
            assert_eq!(out, expected_out, "input={input:?}");
            assert_eq!(caret, out.len(), "input={input:?}");
            let md = Markdown::parse_live(&out, MarkdownOptions::all(), None);
            assert!(
                md.headings.is_empty() && !md.has_setext_lines(),
                "`{out:?}` 不应把上方文字解析为 Setext 标题"
            );
        }

        // 2. 引用、Alert 首行、嵌套引用与引用内列表：前插同层 `>` / `> >` 分隔行。
        for (input, expected_out) in [
            ("> 文字\n> ---", "> 文字\n>\n> ---\n>\n> "),
            ("> [!NOTE]\n> ---", "> [!NOTE]\n>\n> ---\n>\n> "),
            ("> > 文字\n> > ---", "> > 文字\n> >\n> > ---\n> >\n> > "),
            ("> - 项\n>   ---", "> - 项\n>\n>   ---\n>\n>   "),
            ("> 文字\n>\n> ---", "> 文字\n>\n> ---\n>\n> "),
        ] {
            let (out, caret) = apply(input, input.len(), false);
            assert_eq!(out, expected_out, "input={input:?}");
            assert_eq!(caret, out.len(), "input={input:?}");
            let md = Markdown::parse_live(&out, MarkdownOptions::all(), None);
            assert!(
                md.headings.is_empty() && !md.has_setext_lines(),
                "`{out:?}` 不应把上方文字解析为 Setext 标题"
            );
        }

        // 3. 顶层无序/有序列表缩进续行输入 `---` 按回车：前插空行且保持列表缩进。
        for (input, expected_out) in [
            ("- 项\n  ---", "- 项\n\n  ---\n\n  "),
            ("1. 项\n   ---", "1. 项\n\n   ---\n\n   "),
            ("- 项\n\n  ---", "- 项\n\n  ---\n\n  "),
        ] {
            let (out, caret) = apply(input, input.len(), false);
            assert_eq!(out, expected_out, "input={input:?}");
            assert_eq!(caret, out.len(), "input={input:?}");
            let md = Markdown::parse_live(&out, MarkdownOptions::all(), None);
            assert!(
                md.headings.is_empty() && !md.has_setext_lines(),
                "`{out:?}` 不应把上方文字解析为 Setext 标题"
            );
        }

        // 4. 光标位于水平分割线内部（`--|-` / `> --|-`）回车仍锁定整行而不拆断横线。
        let (mid, mid_caret) = apply("文字\n---", "文字\n--".len(), false);
        assert_eq!(mid, "文字\n\n---\n\n");
        assert_eq!(mid_caret, mid.len());
        let (qmid, qmid_caret) = apply("> 文字\n> ---", "> 文字\n> --".len(), false);
        assert_eq!(qmid, "> 文字\n>\n> ---\n>\n> ");
        assert_eq!(qmid_caret, qmid.len());

        // 5. 反向保护：`===` 仍保留 Setext H1（对标 Typora）、代码块内 `---` 与无列表归属的 4 空格 `    ---` 不触发 HR。
        let (setext_h1, _) = apply("标题\n===", "标题\n===".len(), false);
        assert_eq!(setext_h1, "标题\n===\n\n");
        let md_h1 = Markdown::parse_live(&setext_h1, MarkdownOptions::all(), None);
        assert_eq!(md_h1.headings.len(), 1);
        assert_eq!(md_h1.headings[0].level, 1);

        let code = "```md\n文字\n---\n```";
        let (code_out, _) = apply(code, "```md\n文字\n---".len(), false);
        assert_eq!(code_out, "```md\n文字\n---\n\n```");

        let indented_code = "段落\n\n    ---";
        let (ind_out, _) = apply(indented_code, indented_code.len(), false);
        assert_eq!(ind_out, "段落\n\n    ---\n    ");

        // 已是独立 `---` 光标在行首 0 时不触发 HR 锁定；已有 `文字\n\n---` 不重复补空行。
        let (dup, _) = apply("文字\n\n---", "文字\n\n---".len(), false);
        assert_eq!(dup, "文字\n\n---\n\n");
    }

    #[test]
    fn list_item_hr_enter_keeps_item_and_continues_sibling_item() {
        let apply = |text: &str, caret: usize, remap_cjk: bool| -> (String, usize) {
            let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
            let opts = EditOptions {
                remap_cjk_punctuation: remap_cjk,
                ..EditOptions::default()
            };
            let plan = plan_enter_with(text, Selection::caret(caret), &md, false, opts);
            let mut out = text.to_owned();
            out.replace_range(plan.range, &plan.replacement);
            (out, plan.selection.head)
        };

        // 1. 无序/嵌套/有序/任务/引用内列表分割线行尾按 Enter 续建同级列表项。
        for (input, caret, expected_out, expected_caret) in [
            ("- ---", "- ---".len(), "- ---\n- ", "- ---\n- ".len()),
            (
                "- 1\n  - 2\n    - 3\n      - 4\n      - ---",
                "- 1\n  - 2\n    - 3\n      - 4\n      - ---".len(),
                "- 1\n  - 2\n    - 3\n      - 4\n      - ---\n      - ",
                "- 1\n  - 2\n    - 3\n      - 4\n      - ---\n      - ".len(),
            ),
            ("* ***", "* ***".len(), "* ***\n* ", "* ***\n* ".len()),
            ("- ___", "- ___".len(), "- ___\n- ", "- ___\n- ".len()),
            ("1. ---\n2. b", "1. ---".len(), "1. ---\n2. \n3. b", "1. ---\n2. ".len()),
            ("- [ ] ---", "- [ ] ---".len(), "- [ ] ---\n- [ ] ", "- [ ] ---\n- [ ] ".len()),
            ("> - ---", "> - ---".len(), "> - ---\n> - ", "> - ---\n> - ".len()),
        ] {
            let (out, got_caret) = apply(input, caret, false);
            assert_eq!(out, expected_out, "input={input:?}");
            assert_eq!(got_caret, expected_caret, "input={input:?}");
        }

        // 2. 光标在列表项分割线内部（`- --|-` / `> - --|-`）回车锁定整行不拆断横线。
        let (mid, mid_caret) = apply("- ---", "- --".len(), false);
        assert_eq!(mid, "- ---\n- ");
        assert_eq!(mid_caret, mid.len());
        let (qmid, qmid_caret) = apply("> - ---", "> - --".len(), false);
        assert_eq!(qmid, "> - ---\n> - ");
        assert_eq!(qmid_caret, qmid.len());

        // 3. 中文 `———` 在 `remap_cjk = true` 下归一化为 `---` 并续建同级项。
        let (cjk, cjk_caret) = apply("- ———", "- ———".len(), true);
        assert_eq!(cjk, "- ---\n- ");
        assert_eq!(cjk_caret, cjk.len());

        // 4. 光标在 `body_start`（`- |---`）保持常规行首拆项行为，不走分割线锁定。
        let (head, head_caret) = apply("- ---", 2, false);
        assert_eq!(head, "- \n- ---");
        assert_eq!(head_caret, 5);

        // 5. 纯空格分隔分割线 `- - - -` 不按列表分割线锁定（`parse_list_item_hr_line` 返回 None）。
        let spaced = "- - - -";
        let md_spaced = Markdown::parse_live(spaced, MarkdownOptions::all(), None);
        assert!(parse_list_item_hr_line(&md_spaced, 0, spaced, false).is_none());
    }

    #[test]
    fn display_math_enter_stays_inside_body_and_preserves_container_prefix() {
        let apply = |text: &str, caret: usize, mode: EnterMode| -> (String, usize) {
            let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
            let plan = plan_enter_mode(text, Selection::caret(caret), &md, mode, EditOptions::default());
            let mut out = text.to_owned();
            out.replace_range(plan.range, &plan.replacement);
            (out, plan.selection.head)
        };

        for (input, caret, mode, expected_out, expected_caret) in [
            ("$$\na+b\n$$", "$$\na+b".len(), EnterMode::Normal, "$$\na+b\n\n$$", "$$\na+b\n".len()),
            ("$$\r\na+b\r\n$$", "$$\r\na+b".len(), EnterMode::Normal, "$$\r\na+b\r\n\r\n$$", "$$\r\na+b\r\n".len()),
            ("$$\r\n\r\n$$", "$$\r\n".len(), EnterMode::Normal, "$$\r\n\r\n\r\n$$", "$$\r\n\r\n".len()),
            ("$$\n  a+b\n$$", "$$\n  a+b".len(), EnterMode::Normal, "$$\n  a+b\n  \n$$", "$$\n  a+b\n  ".len()),
            ("> $$\r\n> x+y\r\n> $$", "> $$\r\n> x+y".len(), EnterMode::Normal, "> $$\r\n> x+y\r\n> \r\n> $$", "> $$\r\n> x+y\r\n> ".len()),
            ("- $$\n  x+y\n  $$", "- $$\n  x+y".len(), EnterMode::Normal, "- $$\n  x+y\n  \n  $$", "- $$\n  x+y\n  ".len()),
            ("> $$\r\n> \r\n> $$", "> $$\r\n> ".len(), EnterMode::Normal, "> $$\r\n> \r\n> \r\n> $$", "> $$\r\n> \r\n> ".len()),
            ("\\[\na+b\n\\]", "\\[\na+b".len(), EnterMode::Normal, "\\[\na+b\n\n\\]", "\\[\na+b\n".len()),
            ("$$\na+b\n$$", "$$\na+b".len(), EnterMode::Soft, "$$\na+b\n\n$$", "$$\na+b\n".len()),
            ("$$\na+b\n$$", "$$\na+b".len(), EnterMode::Ctrl, "$$\na+b\n\n$$", "$$\na+b\n".len()),
        ] {
            let (out, got_caret) = apply(input, caret, mode);
            assert_eq!(out, expected_out, "input={input:?} mode={mode:?}");
            assert_eq!(got_caret, expected_caret, "input={input:?} mode={mode:?}");
        }

        // CRLF 公式块回车后再键入与退格均留在可编辑正文内，不再被闭合围栏锁死。
        let (after_enter, caret1) = apply("$$\r\na+b\r\n$$", "$$\r\na+b".len(), EnterMode::Normal);
        let mut with_c = after_enter.clone();
        with_c.insert(caret1, 'c');
        assert_eq!(with_c, "$$\r\na+b\r\nc\r\n$$");
        let md_c = Markdown::parse_live(&with_c, MarkdownOptions::all(), None);
        let bk1 = crate::edit_rules::plan_erase_with(
            &with_c,
            Selection::caret(caret1 + 1),
            &md_c,
            false,
            EditOptions::default(),
        )
        .unwrap();
        let mut after_bk1 = with_c.clone();
        after_bk1.replace_range(bk1.range, &bk1.replacement);
        assert_eq!(after_bk1, "$$\r\na+b\r\n\r\n$$");
        assert_eq!(bk1.selection, Selection::caret(caret1));
    }

    #[test]
    fn quote_fence_and_math_lock_preserve_shared_quote_separator() {
        let apply = |text: &str, caret: usize| -> String {
            let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
            let plan = plan_enter_with(text, Selection::caret(caret), &md, false, EditOptions::default());
            let mut out = text.to_owned();
            out.replace_range(plan.range, &plan.replacement);
            out
        };

        for (input, caret, expected) in [
            ("> ```rust\n> next", "> ```rust".len(), "> ```rust\n> \n> ```\n>\n> next"),
            ("> ```rust\r\n> next", "> ```rust".len(), "> ```rust\r\n> \r\n> ```\r\n>\r\n> next"),
            ("> > ```rust\n> > next", "> > ```rust".len(), "> > ```rust\n> > \n> > ```\n> >\n> > next"),
            ("> > ```rust\n> next", "> > ```rust".len(), "> > ```rust\n> > \n> > ```\n>\n> next"),
            ("> ```rust\noutside", "> ```rust".len(), "> ```rust\n> \n> ```\n\noutside"),
            ("> $$\n> next", "> $$".len(), "> $$\n> \n> $$\n>\n> next"),
            ("> $$\r\n> next", "> $$".len(), "> $$\r\n> \r\n> $$\r\n>\r\n> next"),
            ("> $$\noutside", "> $$".len(), "> $$\n> \n> $$\n\noutside"),
        ] {
            assert_eq!(apply(input, caret), expected, "input={input:?}");
        }
    }
}
