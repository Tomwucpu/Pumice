//! Live 模式可见空段不变量引擎：统一顶层 `\n\n` 与引用层 `>\n> ` 的空段可见性判定与规整。
//!
//! 保证所有退出列表、退出引用、中段拆段与取消列表操作产生的新空行都满足
//! `!is_live_separator_blank_line`（顶层）或 `is_quote_separator_visible_in_run`（引用层），
//! 从而彻底根除「空行不渲染、光标消失」缺陷。

use std::ops::Range;

use crate::document::Selection;

use super::model::{ListDoc, ListEdit, normalize_quote_prefix, quote_depth_of};

/// 唯一事实来源：判断引用块 `[quote_first..quote_end)` 内部连续纯引用分隔行
/// `[run_first..run_end)` 中的第 `line` 行是否为**可见的独立空引用段**。
///
/// 与顶层 `blocks::is_blank_line_visible_in_run` 严格同构：
/// - 全为空引用行（`run_first == quote_first && run_end == quote_end`）：偶数偏移可见；
/// - 引用头部空行（`run_first == quote_first && run_end < quote_end`）：偶数偏移且后留至少 1 行分隔；
/// - 引用尾部空行（`run_first > quote_first && run_end == quote_end`）：相对起点奇数偏移可见；
/// - 引用两块之间（`run_first > quote_first && run_end < quote_end`）：相对起点奇数偏移且后留至少 1 行分隔。
#[inline]
pub fn is_quote_separator_visible_in_run(
    line: usize,
    run_first: usize,
    run_end: usize,
    quote_first: usize,
    quote_end: usize,
) -> bool {
    if line < run_first || line >= run_end || quote_first >= quote_end {
        return false;
    }
    let rel_first = run_first.saturating_sub(quote_first);
    let rel_end = run_end.saturating_sub(quote_first);
    let rel_line = line.saturating_sub(quote_first);
    let total = quote_end.saturating_sub(quote_first);
    crate::blocks::is_blank_line_visible_in_run(rel_line, rel_first, rel_end, total)
}

/// 判断引用块 `[quote_first..quote_end)` 内的第 `line` 行是否为实时模式下应隐藏的纯引用分隔行。
pub fn is_live_hidden_quote_separator_line(
    is_quote_sep: impl Fn(usize) -> bool,
    line: usize,
    quote_first: usize,
    quote_end: usize,
) -> bool {
    if line < quote_first || line >= quote_end || !is_quote_sep(line) {
        return false;
    }
    let mut run_first = line;
    while run_first > quote_first && is_quote_sep(run_first - 1) {
        run_first -= 1;
    }
    let mut run_end = line + 1;
    while run_end < quote_end && is_quote_sep(run_end) {
        run_end += 1;
    }
    !is_quote_separator_visible_in_run(line, run_first, run_end, quote_first, quote_end)
}

/// 计算指定连续空行段内包含的可见空段数量。
#[inline]
pub(crate) fn visible_empty_count(blank_lines: usize, has_adjacent_block: bool) -> usize {
    if has_adjacent_block {
        blank_lines.saturating_sub(1) / 2
    } else {
        blank_lines / 2
    }
}

/// 计算在 `(has_prev, has_next)` 边界下呈现 `total_visible` 个顶层可见空段所需的总换行符数，
/// 以及第 `target_idx`（0 起算）个可见空段对应的换行索引。
#[inline]
pub(crate) fn top_level_empty_newlines(
    has_prev: bool,
    has_next: bool,
    total_visible: usize,
    target_idx: usize,
) -> (usize, usize) {
    let n = total_visible.max(1);
    match (has_prev, has_next) {
        (false, false) => (2 * (n - 1), 2 * target_idx),
        (false, true) => (2 * n, 2 * target_idx),
        (true, false) => (2 * n, 2 * target_idx + 2),
        (true, true) => (2 * n + 2, 2 * target_idx + 2),
    }
}

/// 构造引用块内在 `(has_prev, has_next)` 边界下呈现 `total_visible` 个可见空引用段的文本与目标光标偏移。
///
/// 返回 `(文本片段, 光标相对片段起点的字节偏移)`。
pub(crate) fn build_quote_empty_gap(
    has_prev: bool,
    has_next: bool,
    total_visible: usize,
    target_idx: usize,
    quote_prefix: &str,
    nl: &str,
) -> (String, usize) {
    let n = total_visible.max(1);
    let q_prefix = normalize_quote_prefix(quote_prefix);
    let q_sep = q_prefix.trim_end();
    let (line_count, caret_slot, visible_parity) = match (has_prev, has_next) {
        (false, false) => (2 * n - 1, 2 * target_idx, 0usize),
        (false, true) => (2 * n, 2 * target_idx, 0usize),
        (true, false) => (2 * n, 2 * target_idx + 1, 1usize),
        (true, true) => (2 * n + 1, 2 * target_idx + 1, 1usize),
    };

    let mut out = String::new();
    let mut caret_rel = 0usize;
    if has_prev {
        out.push_str(nl);
    }
    for slot in 0..line_count {
        if slot > 0 {
            out.push_str(nl);
        }
        let is_visible = slot % 2 == visible_parity && (!has_next || slot + 1 < line_count);
        if is_visible {
            out.push_str(&q_prefix);
        } else {
            out.push_str(q_sep);
        }
        if slot == caret_slot {
            caret_rel = out.len();
        }
    }
    if has_next {
        out.push_str(nl);
    }
    (out, caret_rel)
}

/// 将顶层行区间 `first_line..=last_line` 替换为 1 个可见空段（保留前后已有可见空段）。
pub(crate) fn plan_replace_lines_with_visible_empty_paragraph(
    doc: &ListDoc<'_>,
    first_line: usize,
    last_line: usize,
    nl: &str,
) -> ListEdit {
    let lines = &doc.lines;
    let total = lines.len();

    let prev_nonblank = (0..first_line).rev().find(|&i| !lines[i].is_blank);
    let next_nonblank = (last_line + 1..total).find(|&i| !lines[i].is_blank);

    let blank_before = match prev_nonblank {
        Some(p) => first_line.saturating_sub(p + 1),
        None => first_line,
    };
    let blank_after = match next_nonblank {
        Some(n) => n.saturating_sub(last_line + 1),
        None => total.saturating_sub(1).saturating_sub(last_line),
    };

    let k_before = visible_empty_count(blank_before, prev_nonblank.is_some());
    let k_after = visible_empty_count(blank_after, next_nonblank.is_some());
    let (total_nls, caret_nl_idx) = top_level_empty_newlines(
        prev_nonblank.is_some(),
        next_nonblank.is_some(),
        k_before + 1 + k_after,
        k_before,
    );

    let replace_start = prev_nonblank.map_or(0, |p| lines[p].end);
    let replace_end = next_nonblank.map_or(doc.text.len(), |n| lines[n].start);
    let replacement = nl.repeat(total_nls);
    let caret = replace_start + caret_nl_idx * nl.len();

    ListEdit {
        range: replace_start..replace_end,
        replacement,
        selection: Selection::caret(caret),
    }
}

/// 在顶层第 `after_line` 行之后原地插入 1 个可见空段（保留其后已有可见空段）。
pub(crate) fn plan_insert_visible_empty_paragraph_after(
    doc: &ListDoc<'_>,
    after_line: usize,
    nl: &str,
) -> ListEdit {
    let lines = &doc.lines;
    let total = lines.len();

    let prev_nonblank = (0..=after_line).rev().find(|&i| !lines[i].is_blank);
    let next_nonblank = (after_line + 1..total).find(|&i| !lines[i].is_blank);

    let blank_before = match prev_nonblank {
        Some(p) => after_line.saturating_sub(p),
        None => after_line + 1,
    };
    let blank_after = match next_nonblank {
        Some(n) => n.saturating_sub(after_line + 1),
        None => total.saturating_sub(1).saturating_sub(after_line),
    };

    let k_before = visible_empty_count(blank_before, prev_nonblank.is_some());
    let k_after = visible_empty_count(blank_after, next_nonblank.is_some());
    let (total_nls, caret_nl_idx) = top_level_empty_newlines(
        prev_nonblank.is_some(),
        next_nonblank.is_some(),
        k_before + 1 + k_after,
        k_before,
    );

    let replace_start = prev_nonblank.map_or(0, |p| lines[p].end);
    let replace_end = next_nonblank.map_or(doc.text.len(), |n| lines[n].start);
    let replacement = nl.repeat(total_nls);
    let caret = replace_start + caret_nl_idx * nl.len();

    ListEdit {
        range: replace_start..replace_end,
        replacement,
        selection: Selection::caret(caret),
    }
}

/// 将引用块内行区间 `first_line..=last_line` 替换为 1 个引用层可见空段。
pub(crate) fn plan_replace_lines_with_visible_quote_paragraph(
    doc: &ListDoc<'_>,
    first_line: usize,
    last_line: usize,
    quote_prefix: &str,
    nl: &str,
) -> ListEdit {
    let depth = quote_depth_of(quote_prefix);
    if depth == 0 {
        return plan_replace_lines_with_visible_empty_paragraph(doc, first_line, last_line, nl);
    }
    let lines = &doc.lines;
    let (quote_first, quote_end) = doc.quote_block_bounds(first_line, depth);
    let is_q_gap = |i: usize| lines[i].is_gap_for(depth);

    let prev_nonblank = (quote_first..first_line).rev().find(|&i| !is_q_gap(i));
    let next_nonblank = (last_line + 1..quote_end).find(|&i| !is_q_gap(i));

    let blank_before = match prev_nonblank {
        Some(p) => first_line.saturating_sub(p + 1),
        None => first_line.saturating_sub(quote_first),
    };
    let blank_after = match next_nonblank {
        Some(n) => n.saturating_sub(last_line + 1),
        None => quote_end.saturating_sub(1).saturating_sub(last_line),
    };

    let k_before = visible_empty_count(blank_before, prev_nonblank.is_some());
    let k_after = visible_empty_count(blank_after, next_nonblank.is_some());

    let replace_start = prev_nonblank.map_or(lines[quote_first].start, |p| lines[p].end);
    let replace_end = next_nonblank.map_or(lines[quote_end - 1].end, |n| lines[n].start);

    let (replacement, caret_rel) = build_quote_empty_gap(
        prev_nonblank.is_some(),
        next_nonblank.is_some(),
        k_before + 1 + k_after,
        k_before,
        quote_prefix,
        nl,
    );
    ListEdit {
        range: replace_start..replace_end,
        replacement,
        selection: Selection::caret(replace_start + caret_rel),
    }
}

/// 在引用块内第 `after_line` 行之后原地插入 1 个引用层可见空段。
pub(crate) fn plan_insert_visible_quote_paragraph_after(
    doc: &ListDoc<'_>,
    after_line: usize,
    quote_prefix: &str,
    nl: &str,
) -> ListEdit {
    let depth = quote_depth_of(quote_prefix);
    if depth == 0 {
        return plan_insert_visible_empty_paragraph_after(doc, after_line, nl);
    }
    let lines = &doc.lines;
    let (quote_first, quote_end) = doc.quote_block_bounds(after_line, depth);
    let is_q_gap = |i: usize| lines[i].is_gap_for(depth);

    let prev_nonblank = (quote_first..=after_line).rev().find(|&i| !is_q_gap(i));
    let next_nonblank = (after_line + 1..quote_end).find(|&i| !is_q_gap(i));

    let blank_before = match prev_nonblank {
        Some(p) => after_line.saturating_sub(p),
        None => after_line + 1 - quote_first,
    };
    let blank_after = match next_nonblank {
        Some(n) => n.saturating_sub(after_line + 1),
        None => quote_end.saturating_sub(1).saturating_sub(after_line),
    };

    let k_before = visible_empty_count(blank_before, prev_nonblank.is_some());
    let k_after = visible_empty_count(blank_after, next_nonblank.is_some());

    let replace_start = prev_nonblank.map_or(lines[quote_first].start, |p| lines[p].end);
    let replace_end = next_nonblank.map_or(lines[quote_end - 1].end, |n| lines[n].start);

    let (replacement, caret_rel) = build_quote_empty_gap(
        prev_nonblank.is_some(),
        next_nonblank.is_some(),
        k_before + 1 + k_after,
        k_before,
        quote_prefix,
        nl,
    );
    ListEdit {
        range: replace_start..replace_end,
        replacement,
        selection: Selection::caret(replace_start + caret_rel),
    }
}

/// 统一公开入口：将 `replace_range` 规整为顶层（`quote_prefix == ""`）或引用层可见空段。
pub fn plan_exit_to_visible_empty_paragraph(
    text: &str,
    replace_range: Range<usize>,
    quote_prefix: &str,
    nl: &str,
) -> ListEdit {
    let doc = ListDoc::parse(text);
    let first_line = doc.line_at_offset(replace_range.start);
    let last_line = if replace_range.end > replace_range.start {
        doc.line_at_offset(replace_range.end.saturating_sub(1))
    } else {
        first_line
    };
    if quote_depth_of(quote_prefix) == 0 {
        plan_replace_lines_with_visible_empty_paragraph(&doc, first_line, last_line, nl)
    } else {
        plan_replace_lines_with_visible_quote_paragraph(
            &doc,
            first_line,
            last_line,
            quote_prefix,
            nl,
        )
    }
}
