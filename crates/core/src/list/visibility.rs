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

/// 计算指定连续空行段内包含的可见空段数量（线性 `k - 1` 模型）。
#[inline]
pub(crate) fn visible_empty_count(blank_lines: usize, _has_adjacent_block: bool) -> usize {
    blank_lines.saturating_sub(1)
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
        (false, false) => (if n == 1 { 0 } else { n }, target_idx),
        (false, true) => (n + 1, target_idx),
        (true, false) => (n + 1, target_idx + 2),
        (true, true) => (n + 2, target_idx + 2),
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
    let (line_count, caret_slot) = match (has_prev, has_next) {
        (false, false) => (if n == 1 { 1 } else { n + 1 }, target_idx),
        (false, true) => (n + 1, target_idx),
        (true, false) | (true, true) => (n + 1, target_idx + 1),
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
        let is_visible = match (has_prev, has_next) {
            (false, false) => slot == 0 || slot + 1 < line_count,
            (false, true) => slot + 1 < line_count,
            (true, false) | (true, true) => slot > 0,
        };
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

/// 统一规划器：将顶层（`quote_prefix == ""`）或引用块内的半开行区间 `removed_lines`
/// 规整为 1 个可见空段（保留前后已有可见空段），空区间 `after+1..after+1` 表示在 `after` 行之后原地插入。
fn plan_visible_empty_gap(
    doc: &ListDoc<'_>,
    anchor_line: usize,
    removed_lines: Range<usize>,
    quote_prefix: &str,
    nl: &str,
) -> ListEdit {
    let lines = &doc.lines;
    let depth = quote_depth_of(quote_prefix);
    let (bound_first, bound_end) = if depth == 0 {
        (0, lines.len())
    } else {
        doc.quote_block_bounds(anchor_line, depth)
    };
    let is_gap = |i: usize| lines[i].is_gap_for(depth);

    let prev_nonblank = (bound_first..removed_lines.start)
        .rev()
        .find(|&i| !is_gap(i));
    let next_nonblank = (removed_lines.end..bound_end).find(|&i| !is_gap(i));

    let blank_before = match prev_nonblank {
        Some(p) => removed_lines.start.saturating_sub(p + 1),
        None => removed_lines.start.saturating_sub(bound_first),
    };
    let blank_after = match next_nonblank {
        Some(n) => n.saturating_sub(removed_lines.end),
        None => bound_end.saturating_sub(removed_lines.end),
    };

    let k_before = visible_empty_count(blank_before, prev_nonblank.is_some());
    let k_after = visible_empty_count(blank_after, next_nonblank.is_some());

    if depth == 0 {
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
    } else {
        let replace_start = prev_nonblank.map_or(lines[bound_first].start, |p| lines[p].end);
        let replace_end = next_nonblank.map_or(lines[bound_end - 1].end, |n| lines[n].start);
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
}

/// 将顶层行区间 `first_line..=last_line` 替换为 1 个可见空段（保留前后已有可见空段）。
pub(crate) fn plan_replace_lines_with_visible_empty_paragraph(
    doc: &ListDoc<'_>,
    first_line: usize,
    last_line: usize,
    nl: &str,
) -> ListEdit {
    plan_visible_empty_gap(doc, first_line, first_line..last_line + 1, "", nl)
}

/// 在顶层第 `after_line` 行之后原地插入 1 个可见空段（保留其后已有可见空段）。
pub(crate) fn plan_insert_visible_empty_paragraph_after(
    doc: &ListDoc<'_>,
    after_line: usize,
    nl: &str,
) -> ListEdit {
    let at = after_line + 1;
    plan_visible_empty_gap(doc, after_line, at..at, "", nl)
}

/// 将引用块内行区间 `first_line..=last_line` 替换为 1 个引用层可见空段。
pub(crate) fn plan_replace_lines_with_visible_quote_paragraph(
    doc: &ListDoc<'_>,
    first_line: usize,
    last_line: usize,
    quote_prefix: &str,
    nl: &str,
) -> ListEdit {
    plan_visible_empty_gap(doc, first_line, first_line..last_line + 1, quote_prefix, nl)
}

/// 在引用块内第 `after_line` 行之后原地插入 1 个引用层可见空段。
pub(crate) fn plan_insert_visible_quote_paragraph_after(
    doc: &ListDoc<'_>,
    after_line: usize,
    quote_prefix: &str,
    nl: &str,
) -> ListEdit {
    let at = after_line + 1;
    plan_visible_empty_gap(doc, after_line, at..at, quote_prefix, nl)
}

/// 列表项内可见缩进空子段规划器：将 `removed_lines`（或空区间表示原地插入）替换为属于 `owner_idx`
/// 的 1 个严格可见且无脏尾随空格分隔行的缩进空子段（顶层 `"- p\n\n  "` / `"- p\n\n  \n\n  - c2"`，
/// 引用内 `"> - p\n>\n>   "` / `"> - p\n>\n>   \n>\n>   - c2"`）。
pub(crate) fn plan_list_empty_subparagraph_gap(
    doc: &ListDoc<'_>,
    owner_idx: usize,
    removed_lines: Range<usize>,
    child_indent: &str,
    nl: &str,
) -> ListEdit {
    let lines = &doc.lines;
    let owner = &lines[owner_idx];
    let qd = owner.quote_depth;
    let (bound_first, bound_end) = doc.quote_block_bounds(owner_idx, qd);
    let prev_nonblank = (bound_first..removed_lines.start)
        .rev()
        .find(|&i| !lines[i].is_gap_for(qd))
        .unwrap_or(owner_idx);
    let next_nonblank = (removed_lines.end..bound_end).find(|&i| !lines[i].is_gap_for(qd));

    let replace_start = lines[prev_nonblank].end;
    let replace_end = next_nonblank.map_or_else(
        || {
            if qd == 0 {
                doc.text.len()
            } else {
                lines[bound_end - 1].end
            }
        },
        |n| lines[n].start,
    );

    let sep_line = if qd == 0 {
        String::new()
    } else {
        owner.quote_sep()
    };
    let mut replacement = format!("{nl}{sep_line}{nl}{child_indent}");
    let caret = replace_start + replacement.len();
    if next_nonblank.is_some() {
        replacement.push_str(nl);
        replacement.push_str(&sep_line);
        replacement.push_str(nl);
    }

    ListEdit {
        range: replace_start..replace_end,
        replacement,
        selection: Selection::caret(caret),
    }
}

/// 统一公开入口：将 `replace_range` 规整为顶层（`quote_prefix == ""`）或引用层可见空段。
pub fn plan_exit_to_visible_empty_paragraph(
    text: &str,
    replace_range: Range<usize>,
    quote_prefix: &str,
    nl: &str,
) -> ListEdit {
    let doc = ListDoc::parse_around(text, replace_range.clone());
    let first_line = doc.line_at_offset(replace_range.start);
    let last_line = if replace_range.end > replace_range.start {
        doc.line_at_offset(replace_range.end.saturating_sub(1))
    } else {
        first_line
    };
    plan_visible_empty_gap(&doc, first_line, first_line..last_line + 1, quote_prefix, nl)
}
