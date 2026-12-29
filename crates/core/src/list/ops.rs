//! 高层结构化列表与引用编辑操作：
//! 1. `plan_empty_item_enter`: 空列表/任务项（顶层/嵌套/引用内）按 `Enter` 退级或退出拆段；
//! 2. `plan_empty_quote_enter`: 空引用行按 `Enter` 逐层退出至可见空段；
//! 3. `plan_item_split_paragraph_after`: 列表内 `Ctrl+Enter` 原地拆出顶层/引用内可见空段；
//! 4. `plan_continuation_backspace`: 续行行首按 `Backspace` 一步消除换行与隐藏缩进并入上行；
//! 5. `plan_collapse_empty_paragraph_between_lists`: 两列表间唯一可见空段 `Backspace`/`Delete` 收拢合并与顺延重排；
//! 6. `plan_forward_delete_into_list_item`: 行尾 `Delete` 合并下一列表项并同步保护嵌套子项深度；
//! 7. `plan_list_format_toggle`: 松散列表感知的格式切换、子项缩进同步与取消列表拆段。

use std::collections::BTreeMap;

use crate::document::Selection;
use crate::edit_rules::{EditOptions, EditPlan, effective_newline};
use crate::markdown::{BlockKind, Markdown, MathKind, OrderedListStyle};

use super::indent::plan_list_outdent;
use super::model::{
    DocLine, IndentOptions, ListDoc, ListEdit, ListFormatCtx, ListItemKind, ListStyle,
    OrderedLevel, PrefixRewrite, adjust_indent_by_delta, apply_prefix_rewrites, format_ol_prefix,
    format_task_prefix_with, format_ul_prefix_with, indent_columns_cm_from, parse_prefix,
    strip_innermost_quote,
};
use super::renumber::collect_renumber_rewrites;
use super::visibility::{
    build_quote_empty_gap, is_quote_separator_visible_in_run,
    plan_insert_visible_empty_paragraph_after, plan_insert_visible_quote_paragraph_after,
    plan_replace_lines_with_visible_empty_paragraph,
    plan_replace_lines_with_visible_quote_paragraph, top_level_empty_newlines,
};

#[inline]
fn to_edit_plan(edit: ListEdit) -> EditPlan {
    EditPlan {
        range: edit.range,
        replacement: edit.replacement,
        selection: edit.selection,
        expand_owner: None,
    }
}

/// 定位拆段或退出点下方受影响列表尾部的末行索引（用于一次原子编辑完成子项提升与重排）。
pub(crate) fn split_tail_end_line(
    doc: &ListDoc<'_>,
    first_tail_line: usize,
    quote_depth: usize,
) -> Option<usize> {
    let lines = &doc.lines;
    let head = lines.get(first_tail_line)?;
    if head.in_literal || head.quote_depth != quote_depth {
        return None;
    }
    if head.indent_cols == 0 && !head.is_item() {
        return None;
    }
    let mut scan = first_tail_line;
    let mut gap_run = 0usize;
    let mut last_valid = first_tail_line;
    while scan < lines.len() {
        let cur = &lines[scan];
        if cur.in_literal {
            break;
        }
        if cur.is_gap_for(quote_depth) {
            gap_run += 1;
            if gap_run >= 3 {
                break;
            }
            scan += 1;
            continue;
        }
        gap_run = 0;
        if cur.quote_depth != quote_depth {
            break;
        }
        if cur.indent_cols > 0 || cur.is_item() {
            last_valid = scan;
            scan += 1;
        } else {
            break;
        }
    }
    Some(last_valid)
}

/// 对拆段点下方的尾部文本执行两步规整：
/// 1. 按递减缩进段将失去父级的嵌套后代提升至一级列表（杜绝产生缩进代码块）；
/// 2. 将下方一级有序列表重置从 `1.` 起算（兼容先出现提升子项再出现原一级有序兄弟的混合场景）。
pub(crate) fn lift_and_renumber_split_tail(
    tail_text: &str,
    quote_depth: usize,
    orig_ordered_delim: Option<char>,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
) -> String {
    if tail_text.is_empty() {
        return String::new();
    }

    // 1. 递减缩进段提升失去父级的嵌套后代。
    let mut working = tail_text.to_owned();
    {
        let sub = ListDoc::parse(&working);
        if let Some(first) = sub.lines.first()
            && !first.in_literal
            && first.quote_depth == quote_depth
            && first.indent_cols > 0
        {
            let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
            let mut base_indent = first.indent_cols;
            let mut gap_run = 0usize;
            for (idx, l) in sub.lines.iter().enumerate() {
                if l.in_literal {
                    break;
                }
                if l.is_gap_for(quote_depth) {
                    gap_run += 1;
                    if gap_run >= 3 {
                        break;
                    }
                    continue;
                }
                gap_run = 0;
                if l.quote_depth != quote_depth || l.indent_cols == 0 {
                    break;
                }
                if l.indent_cols < base_indent {
                    base_indent = l.indent_cols;
                }
                let new_indent = adjust_indent_by_delta(
                    &l.indent_str,
                    l.indent_cols,
                    -(base_indent as isize),
                    None,
                );
                if new_indent != l.indent_str {
                    rewrites.insert(
                        idx,
                        PrefixRewrite {
                            old_prefix_len: l.quote.len() + l.indent_str.len(),
                            new_prefix: format!("{}{}", l.quote, new_indent),
                        },
                    );
                }
            }
            if let Some(edit) =
                apply_prefix_rewrites(&working, &sub.lines, Selection::caret(0), &rewrites)
            {
                working.replace_range(edit.range, &edit.replacement);
            }
        }
    }

    // 2. 重排拆段下方的一级有序列表（从 1. 起算）。
    if ol_style == OrderedListStyle::Increment {
        let after = ListDoc::parse(&working);
        let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
        if let Some(first) = after.lines.first()
            && !first.in_literal
            && first.quote_depth == quote_depth
            && first.indent_cols == 0
        {
            if first.kind == Some(ListItemKind::Ordered) {
                collect_renumber_rewrites(
                    &after,
                    0,
                    OrderedLevel::new(quote_depth, 0, first.delimiter),
                    1,
                    ListStyle::new(opts, ol_style),
                    &[],
                    &mut rewrites,
                );
            } else if let Some(orig_delim) = orig_ordered_delim {
                // 若前面刚提升了无序/任务子项，继续向下定位原一级有序列表起点并重置为 1.。
                let mut scan = 0usize;
                let mut gap_run = 0usize;
                while scan < after.lines.len() {
                    let l = &after.lines[scan];
                    if l.in_literal {
                        break;
                    }
                    if l.is_gap_for(quote_depth) {
                        gap_run += 1;
                        if gap_run >= 3 {
                            break;
                        }
                        scan += 1;
                        continue;
                    }
                    gap_run = 0;
                    if l.quote_depth != quote_depth {
                        break;
                    }
                    if l.indent_cols == 0
                        && l.kind == Some(ListItemKind::Ordered)
                        && l.delimiter == orig_delim
                    {
                        collect_renumber_rewrites(
                            &after,
                            scan,
                            OrderedLevel::new(quote_depth, 0, orig_delim),
                            1,
                            ListStyle::new(opts, ol_style),
                            &[],
                            &mut rewrites,
                        );
                        break;
                    }
                    if l.indent_cols > 0 || l.is_item() {
                        scan += 1;
                    } else {
                        break;
                    }
                }
            }
        }
        if let Some(edit) =
            apply_prefix_rewrites(&working, &after.lines, Selection::caret(0), &rewrites)
        {
            working.replace_range(edit.range, &edit.replacement);
        }
    }

    working
}

/// 将基础可见空段退出/拆段编辑与下方尾部（子项提升 + 有序重置）合成为单次原子 `ListEdit`。
fn combine_split_with_tail(
    doc: &ListDoc<'_>,
    mut base: ListEdit,
    quote_depth: usize,
    orig_ordered_delim: Option<char>,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
) -> ListEdit {
    if base.range.end >= doc.text.len() {
        return base;
    }
    let first_tail = doc.line_at_offset(base.range.end);
    if doc.lines[first_tail].start != base.range.end {
        return base;
    }
    let Some(last_tail) = split_tail_end_line(doc, first_tail, quote_depth) else {
        return base;
    };
    let tail_span = base.range.end..doc.lines[last_tail].raw_end;
    let orig_tail = &doc.text[tail_span.clone()];
    let transformed =
        lift_and_renumber_split_tail(orig_tail, quote_depth, orig_ordered_delim, opts, ol_style);
    if transformed != orig_tail {
        base.replacement.push_str(&transformed);
        base.range.end = tail_span.end;
    }
    base
}

/// 1. 内部版：空列表/任务项（顶层/嵌套/引用内）按 `Enter`（亦供一级空项 `Shift+Tab` 与 `Backspace` 复用）。
pub(crate) fn plan_empty_item_enter_edit(
    text: &str,
    sel: Selection,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
    nl: &str,
) -> Option<ListEdit> {
    let doc = ListDoc::parse_around(text, sel.range());
    let r = sel.range();
    let idx = doc.line_at_offset(r.start);
    let line = doc.lines.get(idx)?;
    if line.in_literal || !line.is_empty_item(text) {
        return None;
    }

    // 嵌套空项（L2+）：委托反缩进逐级退一级，原后续同级兄弟自然归为子项并重排。
    if doc.find_parent_item(idx).is_some()
        && let Some(outdented) = plan_list_outdent(text, sel, opts, ol_style)
    {
        return Some(outdented);
    }

    // 一级空项（顶层或引用内一级）：退出到可见空段，同步提升嵌套子项并重置下方有序列表。
    let qd = line.quote_depth;
    let orig_delim = (line.kind == Some(ListItemKind::Ordered)).then_some(line.delimiter);
    let base = if qd == 0 {
        plan_replace_lines_with_visible_empty_paragraph(&doc, idx, idx, nl)
    } else {
        let quote_prefix = line.normalized_quote_prefix();
        plan_replace_lines_with_visible_quote_paragraph(&doc, idx, idx, &quote_prefix, nl)
    };
    Some(combine_split_with_tail(
        &doc, base, qd, orig_delim, opts, ol_style,
    ))
}

/// 1. 公开版：空列表/任务项按 `Enter`。
pub fn plan_empty_item_enter(
    text: &str,
    sel: Selection,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    plan_empty_item_enter_edit(text, sel, opts.indent, opts.ol_style, nl).map(to_edit_plan)
}

/// 2. 内部版：纯空引用行按 `Enter` 逐层退出至外层引用或顶层可见空段。
pub(crate) fn plan_empty_quote_enter_edit(
    text: &str,
    sel: Selection,
    nl: &str,
) -> Option<ListEdit> {
    let doc = ListDoc::parse_around(text, sel.range());
    let idx = doc.line_at_offset(sel.range().start);
    let line = doc.lines.get(idx)?;
    if line.in_literal || !line.is_quote_blank || line.quote_depth == 0 {
        return None;
    }

    let d = line.quote_depth;
    let (quote_first, quote_end) = doc.quote_block_bounds(idx, d);
    let is_same_qblank = |i: usize| doc.lines[i].is_quote_blank && doc.lines[i].quote_depth == d;
    let is_hidden_sep = |target: usize| -> bool {
        if !is_same_qblank(target) {
            return false;
        }
        let mut run_first = target;
        while run_first > quote_first && is_same_qblank(run_first - 1) {
            run_first -= 1;
        }
        let mut run_end = target + 1;
        while run_end < quote_end && is_same_qblank(run_end) {
            run_end += 1;
        }
        !is_quote_separator_visible_in_run(target, run_first, run_end, quote_first, quote_end)
    };

    // 吸收紧邻前/后至多 1 行隐藏的同层引用分隔行（如 `> a\n>\n> |` 吸收第 1 行 `>`）。
    let absorb_first = if idx > quote_first && is_hidden_sep(idx - 1) {
        idx - 1
    } else {
        idx
    };
    let absorb_last = if idx + 1 < quote_end && is_hidden_sep(idx + 1) {
        idx + 1
    } else {
        idx
    };

    if d == 1 {
        Some(plan_replace_lines_with_visible_empty_paragraph(
            &doc,
            absorb_first,
            absorb_last,
            nl,
        ))
    } else {
        let outer_quote = strip_innermost_quote(&line.quote);
        Some(plan_replace_lines_with_visible_quote_paragraph(
            &doc,
            absorb_first,
            absorb_last,
            &outer_quote,
            nl,
        ))
    }
}

/// 2. 公开版：纯空引用行按 `Enter` 退出。
pub fn plan_empty_quote_enter(text: &str, sel: Selection, nl: &str) -> Option<EditPlan> {
    plan_empty_quote_enter_edit(text, sel, nl).map(to_edit_plan)
}

/// 3. 列表内 `Ctrl+Enter`（`InsertParagraphAfter`）：
/// 在当前项（及其非列表续行）下方原地拆出顶层（或引用内）可见空段，
/// 将下方失去父级的嵌套子项提升为一级列表，有序下半段重排为 `1.`。
pub fn plan_item_split_paragraph_after(
    text: &str,
    sel: Selection,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let idx = doc.line_at_offset(sel.range().start);
    let cur = doc.lines.get(idx)?;
    if cur.in_literal {
        return None;
    }

    // 位于空引用行时按 Ctrl+Enter：逐层退出引用到可见空段。
    if cur.is_quote_blank {
        return plan_empty_quote_enter(text, sel, nl);
    }

    // 一级空列表项且存在前驱或后继同级项时，与 Enter 保持一致直接原地退出/拆段。
    if cur.is_empty_item(text) && doc.find_parent_item(idx).is_none() {
        let qd = cur.quote_depth;
        let (q_first, q_end) = doc.quote_block_bounds(idx, qd);
        let has_prev = (q_first..idx).any(|i| !doc.lines[i].is_gap_for(qd));
        let has_next = (idx + 1..q_end).any(|i| !doc.lines[i].is_gap_for(qd));
        if has_prev || has_next {
            return plan_empty_item_enter(text, sel, opts, nl);
        }
    }

    let owner_idx = doc.owning_item(idx)?;
    let owner = &doc.lines[owner_idx];
    let qd = owner.quote_depth;

    // 停在当前项自有非列表续行之后、任何嵌套子列表项之前。
    let split_after = doc.own_continuation_end_from(owner_idx, idx);

    let level1_idx = doc.enclosing_level1_item(owner_idx).unwrap_or(owner_idx);
    let orig_delim =
        (doc.lines[level1_idx].kind == Some(ListItemKind::Ordered)).then_some(doc.lines[level1_idx].delimiter);

    let base = if qd == 0 {
        plan_insert_visible_empty_paragraph_after(&doc, split_after, nl)
    } else {
        let quote_prefix = owner.normalized_quote_prefix();
        plan_insert_visible_quote_paragraph_after(&doc, split_after, &quote_prefix, nl)
    };
    Some(to_edit_plan(combine_split_with_tail(
        &doc,
        base,
        qd,
        orig_delim,
        opts.indent,
        opts.ol_style,
    )))
}

/// 判断给定偏移是否落在不可合并的原子块内部（围栏代码 / 块级公式 / 表格 / HTML 块 / 分割线）。
fn is_atomic_block_at(md: &Markdown, probe: usize, line_start: usize) -> bool {
    md.code_block_at(probe).is_some_and(|b| b.fenced)
        || md.html_block_at(probe).is_some()
        || md.tables.iter().any(|t| t.start <= probe && probe < t.end)
        || md
            .math
            .iter()
            .any(|m| m.kind == MathKind::Display && m.range.start <= probe && probe < m.range.end)
        || md
            .blocks
            .iter()
            .any(|b| b.kind == BlockKind::Rule && b.range.start <= line_start && line_start < b.range.end)
}

/// 4. 列表续行行首按 `Backspace`：一步删除前导换行（含松散续段前的隐藏空行/引用分隔）
/// 与隐藏缩进，直接并入上一行行尾，彻底消除视觉无变化的中间空步。
pub fn plan_continuation_backspace(
    text: &str,
    md: &Markdown,
    at: usize,
    hide_end: usize,
) -> Option<EditPlan> {
    if at != hide_end {
        return None;
    }
    let doc = ListDoc::parse_around(text, at..at);
    let idx = doc.line_at_offset(at);
    if idx == 0 {
        return None;
    }
    let cur = &doc.lines[idx];
    if cur.in_literal || cur.is_item() {
        return None;
    }
    let qd = cur.quote_depth;

    // 向上跳过至多 2 行同层隐藏分隔行（覆盖松散续段 `1. A\n\n   |B` 与引用松散续段 `> 1. A\n>\n>    |B`）。
    let mut prev_idx = idx;
    let mut gap_count = 0usize;
    let found_prev = loop {
        if prev_idx == 0 {
            break None;
        }
        prev_idx -= 1;
        let p = &doc.lines[prev_idx];
        if p.in_literal {
            break None;
        }
        if p.is_gap_for(qd) {
            gap_count += 1;
            if gap_count >= 3 {
                break None;
            }
            continue;
        }
        if p.quote_depth != qd {
            break None;
        }
        break Some(prev_idx);
    }?;

    let prev = &doc.lines[found_prev];
    if prev.end > prev.start && is_atomic_block_at(md, prev.end - 1, prev.start) {
        return None;
    }
    if prev.end >= hide_end {
        return None;
    }
    Some(EditPlan {
        range: prev.end..hide_end,
        replacement: String::new(),
        selection: Selection::caret(prev.end),
        expand_owner: None,
    })
}

/// 判断两个列表项是否同款可合并为单一列表（同类有序且分隔符一致，或同属无序/任务）。
#[inline]
fn lists_compatible_for_merge(a: &DocLine, b: &DocLine) -> bool {
    match (a.kind, b.kind) {
        (Some(ListItemKind::Ordered), Some(ListItemKind::Ordered)) => a.delimiter == b.delimiter,
        (
            Some(ListItemKind::Unordered | ListItemKind::Task),
            Some(ListItemKind::Unordered | ListItemKind::Task),
        ) => true,
        _ => false,
    }
}

/// 将上下两列表之间的唯一可见空段收拢合并，若为同类有序列表则顺延重排下半段编号。
fn build_list_merge_plan(
    doc: &ListDoc<'_>,
    upper_line_idx: usize,
    upper_l1_idx: usize,
    lower_line_idx: usize,
    caret_at_lower_body: bool,
    fmt: ListFormatCtx<'_>,
) -> EditPlan {
    let text = doc.text;
    let lines = &doc.lines;
    let upper_line = &lines[upper_line_idx];
    let upper_l1 = &lines[upper_l1_idx];
    let lower_line = &lines[lower_line_idx];
    let quote_depth = upper_l1.quote_depth;
    let compatible = lists_compatible_for_merge(upper_l1, lower_line);

    let sep = if compatible {
        fmt.nl.to_owned()
    } else if quote_depth == 0 {
        format!("{}{}", fmt.nl, fmt.nl)
    } else {
        format!("{}{}{}", fmt.nl, upper_l1.quote_sep(), fmt.nl)
    };

    let merge_start = upper_line.end;
    let mut range_end = lower_line.start;
    let mut replacement = sep.clone();
    let mut caret_after_lower_prefix = lower_line.body_byte;

    // 合并同类有序列表时，按上一级末项编号 + 1 顺延重排下半段。
    if compatible
        && upper_l1.kind == Some(ListItemKind::Ordered)
        && fmt.style.ol_style == OrderedListStyle::Increment
        && let Some(tail_end) = split_tail_end_line(doc, lower_line_idx, quote_depth)
    {
        let start_num = upper_l1.ordered_num.unwrap_or(1).saturating_add(1);
        let mut rewrites = BTreeMap::new();
        collect_renumber_rewrites(
            doc,
            lower_line_idx,
            OrderedLevel::new(quote_depth, 0, upper_l1.delimiter),
            start_num,
            fmt.style,
            &[],
            &mut rewrites,
        );
        if let Some(rw_first) = rewrites.get(&lower_line_idx) {
            caret_after_lower_prefix =
                lower_line.body_byte - rw_first.old_prefix_len + rw_first.new_prefix.len();
        }
        if let Some(edit) = apply_prefix_rewrites(text, lines, Selection::caret(0), &rewrites) {
            let tail_slice_start = lower_line.start;
            let mut tail_rebuilt = text[tail_slice_start..lines[tail_end].raw_end].to_owned();
            let rel_start = edit.range.start - tail_slice_start;
            let rel_end = edit.range.end - tail_slice_start;
            tail_rebuilt.replace_range(rel_start..rel_end, &edit.replacement);
            replacement.push_str(&tail_rebuilt);
            range_end = lines[tail_end].raw_end;
        }
    }

    let caret = if caret_at_lower_body {
        merge_start + sep.len() + caret_after_lower_prefix
    } else {
        merge_start
    };
    EditPlan {
        range: merge_start..range_end,
        replacement,
        selection: Selection::caret(caret),
        expand_owner: None,
    }
}

/// 5. 两列表间的唯一可见空段收拢与顺延重排：
/// - 在唯一空段行（如 `1. a\n\n|\n\n1. b` 或 `> 1. a\n>\n> |\n>\n> 1. b`）按 `Backspace` 或 `Delete`；
/// - 在上半段末项行尾（如 `1. a|\n\n\n\n1. b`）跨唯一空段按 `Delete`。
pub fn plan_collapse_empty_paragraph_between_lists(
    text: &str,
    sel: Selection,
    forward: bool,
    opts: EditOptions,
) -> Option<EditPlan> {
    if !sel.range().is_empty() {
        return None;
    }
    let at = sel.range().start;
    let line_start = text.get(..at)?.rfind('\n').map_or(0, |pos| pos + 1);
    let raw = text[line_start..].split('\n').next()?;
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    let prefix = parse_prefix(line);
    let quote_depth = prefix.as_ref().map_or(0, |p| p.quote_depth());
    let line_end = line_start + line.len();
    let on_empty_paragraph = if quote_depth == 0 {
        at == line_start && line.trim().is_empty()
    } else {
        let quote_end = prefix.as_ref()?.quote.len();
        (at == line_start + quote_end || at == line_end) && line[quote_end..].trim().is_empty()
    };

    // 先用光标附近的四行排除普通字素删除，再构建含列表归属关系的全文行表。
    let gap_start = if on_empty_paragraph {
        text[..line_start.checked_sub(1)?]
            .rfind('\n')
            .map_or(0, |pos| pos + 1)
    } else if forward && at == line_end {
        line_start + raw.len() + 1
    } else {
        return None;
    };
    let mut nearby_lines = text.get(gap_start..)?.split('\n');
    for _ in 0..3 {
        let raw = nearby_lines.next()?;
        let is_gap = if quote_depth == 0 {
            raw.trim().is_empty()
        } else {
            parse_prefix(raw).is_some_and(|p| {
                p.quote_depth() == quote_depth && raw[p.quote.len()..].trim().is_empty()
            })
        };
        if !is_gap {
            return None;
        }
    }
    let lower = nearby_lines.next()?;
    let lower_prefix = parse_prefix(lower.strip_suffix('\r').unwrap_or(lower))?;
    if lower_prefix.marker.is_empty()
        || !lower_prefix.indent.is_empty()
        || lower_prefix.quote_depth() != quote_depth
    {
        return None;
    }

    let doc = ListDoc::parse_around(text, at..at);
    let nl = effective_newline(text, opts.default_line_ending);
    let lines = &doc.lines;
    let idx = doc.line_at_offset(at);
    let cur = lines.get(idx)?;
    if cur.in_literal {
        return None;
    }

    // 路径 A：光标停在唯一可见空段行（顶层空行或引用内空行）。
    if (cur.is_blank && at == cur.start)
        || (cur.is_quote_blank && (at == cur.end || at == cur.start + cur.quote.len()))
    {
        let qd = cur.quote_depth;
        let (bound_first, bound_end) = doc.quote_block_bounds(idx, qd);
        let mut run_first = idx;
        while run_first > bound_first && lines[run_first - 1].is_gap_for(qd) {
            run_first -= 1;
        }
        let mut run_end = idx + 1;
        while run_end < bound_end && lines[run_end].is_gap_for(qd) {
            run_end += 1;
        }
        // 严格匹配夹在两块之间的唯一可见空段（恰 3 行间隔且光标位于中间可见行）。
        if run_first > bound_first
            && run_end < bound_end
            && run_end - run_first == 3
            && idx == run_first + 1
        {
            let upper_line_idx = run_first - 1;
            let lower_line_idx = run_end;
            let lower = &lines[lower_line_idx];
            if lower.is_item()
                && lower.indent_cols == 0
                && lower.quote_depth == qd
                && let Some(upper_l1_idx) = doc.enclosing_level1_item(upper_line_idx)
                && lines[upper_l1_idx].quote_depth == qd
            {
                return Some(build_list_merge_plan(
                    &doc,
                    upper_line_idx,
                    upper_l1_idx,
                    lower_line_idx,
                    forward,
                    ListFormatCtx::new(opts.indent, opts.ol_style, nl),
                ));
            }
        }
        return None;
    }

    // 路径 B：前向 `Delete` 且光标位于上半列表末行行尾（`1. a|\n\n\n\n1. b` 或 `> 1. a|\n>\n> \n>\n> 1. b`）。
    if forward && at == cur.end && !cur.is_blank && !cur.is_quote_blank {
        let qd = cur.quote_depth;
        let upper_l1_idx = doc.enclosing_level1_item(idx)?;
        if lines[upper_l1_idx].quote_depth != qd {
            return None;
        }
        let (_, bound_end) = doc.quote_block_bounds(idx, qd);
        let run_first = idx + 1;
        let mut run_end = run_first;
        while run_end < bound_end && lines[run_end].is_gap_for(qd) {
            run_end += 1;
        }
        if run_end - run_first == 3 && run_end < bound_end {
            let lower = &lines[run_end];
            if lower.is_item()
                && lower.indent_cols == 0
                && lower.quote_depth == qd
                && lists_compatible_for_merge(&lines[upper_l1_idx], lower)
            {
                return Some(build_list_merge_plan(
                    &doc,
                    idx,
                    upper_l1_idx,
                    run_end,
                    false,
                    ListFormatCtx::new(opts.indent, opts.ol_style, nl),
                ));
            }
        }
    }

    None
}

/// 6. 项尾 / 行尾 `Delete` 合并下一列表项：
/// 剥离下一项的列表标记与任务复选框，并同步提升/对齐其嵌套子项缩进（防止产生 ≥4 空格缩进代码块），
/// 同时重排下一项原同级剩余有序兄弟。
pub fn plan_forward_delete_into_list_item(
    text: &str,
    at: usize,
    next_start: usize,
    opts: EditOptions,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, at..next_start);
    let lines = &doc.lines;
    let cur_idx = doc.line_at_offset(at);
    let next_idx = doc.line_at_offset(next_start);
    if next_idx <= cur_idx || next_idx >= lines.len() {
        return None;
    }
    let next = &lines[next_idx];
    if next.in_literal || !next.is_item() {
        return None;
    }

    let merge_end = (next.start + next.body_byte).min(next.end);
    let qd = next.quote_depth;
    let sub_end = doc.subtree_end(next_idx);

    let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
    // 若 `next` 带有嵌套子树，根据合并宿主 `cur_owner` 的缩进合法区间决定子项提升或对齐。
    if sub_end > next_idx {
        let min_child_cols = lines[(next_idx + 1)..=sub_end]
            .iter()
            .filter(|l| !l.is_gap_for(qd) && !l.in_literal && l.quote_depth == qd)
            .map(|l| l.indent_cols)
            .min();
        if let Some(min_c) = min_child_cols {
            let cur_owner = doc
                .owning_item(cur_idx)
                .filter(|&o| lines[o].quote_depth == qd);
            let delta: isize = match cur_owner {
                // 合并进非列表普通行：所有直接子项提升到一级（缩进 0），绝不残余 ≥4 空格变代码块。
                None => -(min_c as isize),
                Some(owner_idx) => {
                    let owner = &lines[owner_idx];
                    if next.indent_cols > owner.indent_cols {
                        // 合并直接子项到父项：孙子项提升一级至 `next.indent_cols`（合法范围 [owner.content_col, owner.content_col+3]）。
                        let target = next
                            .indent_cols
                            .clamp(owner.content_col, owner.content_col + 3);
                        target as isize - min_c as isize
                    } else if next.indent_cols == owner.indent_cols {
                        // 合并同级兄弟项：子项归属 `owner`，仅当越界（如将变代码块或不足内容列）时对齐。
                        if min_c < owner.content_col || min_c > owner.content_col + 3 {
                            owner.content_col as isize - min_c as isize
                        } else {
                            0
                        }
                    } else {
                        // 合并更浅层级项到深层子项：子项归属 `next` 的祖先或一级。
                        let target_col = doc
                            .find_parent_item(next_idx)
                            .map_or(0, |p| lines[p].content_col);
                        if min_c > target_col + 3 {
                            target_col as isize - min_c as isize
                        } else {
                            0
                        }
                    }
                }
            };
            if delta != 0 {
                for k in (next_idx + 1)..=sub_end {
                    let desc = &lines[k];
                    if desc.is_gap_for(qd) || desc.in_literal || desc.quote_depth != qd {
                        continue;
                    }
                    let new_indent =
                        adjust_indent_by_delta(&desc.indent_str, desc.indent_cols, delta, None);
                    if new_indent != desc.indent_str {
                        rewrites.insert(
                            k,
                            PrefixRewrite {
                                old_prefix_len: desc.quote.len() + desc.indent_str.len(),
                                new_prefix: format!("{}{}", desc.quote, new_indent),
                            },
                        );
                    }
                }
            }
        }
    }

    // 重排 `next` 之后剩余的同级有序兄弟。
    if next.kind == Some(ListItemKind::Ordered) && opts.ol_style == OrderedListStyle::Increment {
        collect_renumber_rewrites(
            &doc,
            sub_end + 1,
            OrderedLevel::new(qd, next.indent_cols, next.delimiter),
            next.ordered_num.unwrap_or(1),
            ListStyle::new(opts.indent, opts.ol_style),
            &[],
            &mut rewrites,
        );
    }

    if let Some(tail_edit) = apply_prefix_rewrites(text, lines, Selection::caret(0), &rewrites)
        && tail_edit.range.start >= merge_end
    {
        let mut replacement = String::new();
        replacement.push_str(&text[merge_end..tail_edit.range.start]);
        replacement.push_str(&tail_edit.replacement);
        return Some(EditPlan {
            range: at..tail_edit.range.end,
            replacement,
            selection: Selection::caret(at),
            expand_owner: None,
        });
    }

    Some(EditPlan {
        range: at..merge_end,
        replacement: String::new(),
        selection: Selection::caret(at),
        expand_owner: None,
    })
}

/// 取消列表时收集的独立输出块片段。
enum CancelledSegment {
    /// 非空段落或提升后的独立子列表块（文本不含尾部换行），附带可选光标相对块起点的字节偏移。
    NonEmpty {
        text: String,
        caret_anchor: Option<usize>,
        caret_head: Option<usize>,
    },
    /// 空列表项产生的可见空段，附带该段是否命中锚点/光标。
    Empty {
        has_anchor: bool,
        has_head: bool,
    },
}

/// 拼接已取消一级列表段所需的边界与引用前缀上下文。
struct CancelAssemblyCtx<'a> {
    base_offset: usize,
    has_prev_outside: bool,
    has_next_outside: bool,
    quote_prefix: &'a str,
    quote_sep: &'a str,
    nl: &'a str,
}

/// 将一组已取消的一级列表段按 Typora 可见空段与 `\n\n`（或引用层 `\n>\n`）规则拼接输出。
fn assemble_cancelled_segments(
    segments: Vec<CancelledSegment>,
    ctx: CancelAssemblyCtx<'_>,
) -> (String, Option<usize>, Option<usize>) {
    let CancelAssemblyCtx {
        base_offset,
        has_prev_outside,
        has_next_outside,
        quote_prefix,
        quote_sep,
        nl,
    } = ctx;
    let qd = super::model::quote_depth_of(quote_prefix);
    let para_sep = if qd == 0 {
        format!("{nl}{nl}")
    } else {
        format!("{nl}{quote_sep}{nl}")
    };

    let mut out = String::new();
    let mut new_anchor: Option<usize> = None;
    let mut new_head: Option<usize> = None;
    let mut prev_emitted_nonempty = has_prev_outside;

    let mut i = 0usize;
    while i < segments.len() {
        match &segments[i] {
            CancelledSegment::NonEmpty {
                text,
                caret_anchor,
                caret_head,
            } => {
                if !out.is_empty() {
                    out.push_str(&para_sep);
                }
                let start = base_offset + out.len();
                if let Some(rel) = caret_anchor {
                    new_anchor = Some(start + rel);
                }
                if let Some(rel) = caret_head {
                    new_head = Some(start + rel);
                }
                out.push_str(text);
                prev_emitted_nonempty = true;
                i += 1;
            }
            CancelledSegment::Empty { .. } => {
                let run_start = i;
                while i < segments.len() && matches!(segments[i], CancelledSegment::Empty { .. }) {
                    i += 1;
                }
                let count = i - run_start;
                let has_next_nonempty = i < segments.len() || has_next_outside;
                let mut anchor_slot = None;
                let mut head_slot = None;
                for (slot, seg) in segments[run_start..i].iter().enumerate() {
                    if let CancelledSegment::Empty {
                        has_anchor,
                        has_head,
                    } = seg
                    {
                        if *has_anchor {
                            anchor_slot = Some(slot);
                        }
                        if *has_head {
                            head_slot = Some(slot);
                        }
                    }
                }
                let gap_base = base_offset + out.len();
                if qd == 0 {
                    let (total_nls, _) =
                        top_level_empty_newlines(prev_emitted_nonempty, has_next_nonempty, count, 0);
                    if let Some(slot) = anchor_slot {
                        let (_, idx_nl) = top_level_empty_newlines(
                            prev_emitted_nonempty,
                            has_next_nonempty,
                            count,
                            slot,
                        );
                        new_anchor = Some(gap_base + idx_nl * nl.len());
                    }
                    if let Some(slot) = head_slot {
                        let (_, idx_nl) = top_level_empty_newlines(
                            prev_emitted_nonempty,
                            has_next_nonempty,
                            count,
                            slot,
                        );
                        new_head = Some(gap_base + idx_nl * nl.len());
                    }
                    out.push_str(&nl.repeat(total_nls));
                } else {
                    let (chunk, _) = build_quote_empty_gap(
                        prev_emitted_nonempty,
                        has_next_nonempty,
                        count,
                        0,
                        quote_prefix,
                        nl,
                    );
                    if let Some(slot) = anchor_slot {
                        let (_, rel) = build_quote_empty_gap(
                            prev_emitted_nonempty,
                            has_next_nonempty,
                            count,
                            slot,
                            quote_prefix,
                            nl,
                        );
                        new_anchor = Some(gap_base + rel);
                    }
                    if let Some(slot) = head_slot {
                        let (_, rel) = build_quote_empty_gap(
                            prev_emitted_nonempty,
                            has_next_nonempty,
                            count,
                            slot,
                            quote_prefix,
                            nl,
                        );
                        new_head = Some(gap_base + rel);
                    }
                    out.push_str(&chunk);
                }
                // `out` 已经包含了紧邻下一个非空段所需的尾部分隔换行，直接输出下一段正文即可。
                if i < segments.len()
                    && let CancelledSegment::NonEmpty {
                        text,
                        caret_anchor,
                        caret_head,
                    } = &segments[i]
                {
                    let start = base_offset + out.len();
                    if let Some(rel) = caret_anchor {
                        new_anchor = Some(start + rel);
                    }
                    if let Some(rel) = caret_head {
                        new_head = Some(start + rel);
                    }
                    out.push_str(text);
                    prev_emitted_nonempty = true;
                    i += 1;
                }
            }
        }
    }

    (out, new_anchor, new_head)
}

/// 将选定的一级列表项集合批量取消为独立段落（供多选一级 `Shift+Tab` 与取消列表命令复用）。
pub(crate) fn plan_cancel_selected_level1_items(
    doc: &ListDoc<'_>,
    targets: &[usize],
    sel: Selection,
    orig_kind: ListItemKind,
    fmt: ListFormatCtx<'_>,
) -> Option<ListEdit> {
    if targets.is_empty() {
        return None;
    }
    let text = doc.text;
    let lines = &doc.lines;
    let nl = fmt.nl;
    let first_item = *targets.first()?;
    let last_item = *targets.last()?;
    let qd = lines[first_item].quote_depth;
    let quote_prefix = lines[first_item].normalized_quote_prefix();
    let quote_sep = lines[first_item].quote_sep();
    let span_end_line = doc.subtree_end(last_item);

    let (q_first, q_end) = doc.quote_block_bounds(first_item, qd);
    // 段落拼装只接收同一容器中的连续列表项，避免覆盖中间的独立块。
    if last_item >= q_end
        || targets.windows(2).any(|pair| {
            let first_gap = doc.subtree_end(pair[0]) + 1;
            let next_item = pair[1];
            !lines[next_item].same_quote(&lines[first_item])
                || first_gap > next_item
                || next_item - first_gap >= 3
                || lines[first_gap..next_item]
                    .iter()
                    .any(|line| line.in_literal || !line.is_gap_for(qd))
        })
    {
        return None;
    }
    let prev_outside = (q_first..first_item)
        .rev()
        .find(|&i| !lines[i].is_gap_for(qd));
    let next_outside = (span_end_line + 1..q_end).find(|&i| !lines[i].is_gap_for(qd));

    let gap_before = prev_outside.map_or(0, |p| first_item.saturating_sub(p + 1));
    let gap_after = next_outside.map_or(0, |n| n.saturating_sub(span_end_line + 1));

    let mut segments: Vec<CancelledSegment> = Vec::new();
    for &item_idx in targets {
        let item = &lines[item_idx];
        let sub_end = doc.subtree_end(item_idx);
        let is_empty_head = item.is_empty_item(text);

        // 收集当前项的自身正文与非列表续行。
        let own_end = doc.own_continuation_end(item_idx);

        if is_empty_head && own_end == item_idx {
            let has_anchor = sel.anchor >= item.start && sel.anchor <= item.raw_end;
            let has_head = sel.head >= item.start && sel.head <= item.raw_end;
            segments.push(CancelledSegment::Empty {
                has_anchor,
                has_head,
            });
        } else {
            let mut para = String::new();
            let mut anchor_rel = None;
            let mut head_rel = None;
            for line_i in item_idx..=own_end {
                if line_i > item_idx {
                    para.push_str(nl);
                }
                let l = &lines[line_i];
                let line_out_start = para.len();
                let raw_no_cr = &text[l.start..l.end];
                let (old_pre, new_pre) = if line_i == item_idx {
                    (l.body_byte, l.quote.clone())
                } else if l.is_gap_for(qd) {
                    (0, String::new())
                } else {
                    let ni = adjust_indent_by_delta(
                        &l.indent_str,
                        l.indent_cols,
                        -(item.content_col as isize),
                        None,
                    );
                    (l.quote.len() + l.indent_str.len(), format!("{}{}", l.quote, ni))
                };
                if sel.anchor >= l.start && sel.anchor <= l.raw_end {
                    let rel = sel.anchor - l.start;
                    let mapped = if rel >= old_pre {
                        rel - old_pre + new_pre.len()
                    } else {
                        rel.min(new_pre.len())
                    };
                    anchor_rel = Some(line_out_start + mapped);
                }
                if sel.head >= l.start && sel.head <= l.raw_end {
                    let rel = sel.head - l.start;
                    let mapped = if rel >= old_pre {
                        rel - old_pre + new_pre.len()
                    } else {
                        rel.min(new_pre.len())
                    };
                    head_rel = Some(line_out_start + mapped);
                }
                para.push_str(&new_pre);
                para.push_str(&raw_no_cr[old_pre..]);
            }
            segments.push(CancelledSegment::NonEmpty {
                text: para,
                caret_anchor: anchor_rel,
                caret_head: head_rel,
            });
        }

        // 若该项下方挂有嵌套子列表，提升为一级独立列表块。
        let child_start = (own_end + 1..=sub_end).find(|&i| !lines[i].is_gap_for(qd));
        if let Some(cs) = child_start {
            let child_raw = &text[lines[cs].start..lines[sub_end].end];
            let lifted = lift_and_renumber_split_tail(
                child_raw,
                qd,
                None,
                fmt.style.indent,
                fmt.style.ol_style,
            );
            segments.push(CancelledSegment::NonEmpty {
                text: lifted,
                caret_anchor: None,
                caret_head: None,
            });
        }
    }

    let first_is_empty = matches!(segments.first(), Some(CancelledSegment::Empty { .. }));
    let last_is_empty = matches!(segments.last(), Some(CancelledSegment::Empty { .. }));
    let need_outer_prev_sep = prev_outside.is_some() && (gap_before == 0 || first_is_empty);
    let need_outer_next_sep = next_outside.is_some() && (gap_after == 0 || last_is_empty);

    let range_start = if need_outer_prev_sep {
        lines[prev_outside.unwrap()].end
    } else if first_is_empty && prev_outside.is_none() {
        if qd == 0 { 0 } else { lines[q_first].start }
    } else {
        lines[first_item].start
    };

    // 可见空段或不同类型的列表标记已经划定独立列表的边界。
    let tail_end_line = next_outside
        .filter(|&n| gap_after < 3 && lists_compatible_for_merge(&lines[last_item], &lines[n]))
        .and_then(|n| split_tail_end_line(doc, n, qd));
    let range_end = if let Some(te) = tail_end_line {
        lines[te].raw_end
    } else if need_outer_next_sep {
        lines[next_outside.unwrap()].start
    } else if last_is_empty && next_outside.is_none() {
        if qd == 0 {
            text.len()
        } else {
            lines[q_end - 1].end
        }
    } else {
        lines[span_end_line].raw_end
    };

    let para_sep = if qd == 0 {
        format!("{nl}{nl}")
    } else {
        format!("{nl}{quote_sep}{nl}")
    };

    let mut out = String::new();
    // 若首段是非空段落且前方紧贴非空块，先补一段分隔；若首段是空段则由 assemble_cancelled_segments 统一生成。
    if need_outer_prev_sep && !first_is_empty {
        out.push_str(&para_sep);
    }

    let body_base = range_start + out.len();
    let (body_out, new_anchor, new_head) = assemble_cancelled_segments(
        segments,
        CancelAssemblyCtx {
            base_offset: body_base,
            has_prev_outside: prev_outside.is_some(),
            has_next_outside: next_outside.is_some(),
            quote_prefix: &quote_prefix,
            quote_sep: &quote_sep,
            nl,
        },
    );
    out.push_str(&body_out);

    if let Some(te) = tail_end_line {
        let next_idx = next_outside.unwrap();
        if !last_is_empty {
            if need_outer_next_sep {
                out.push_str(&para_sep);
            } else {
                out.push_str(&text[lines[span_end_line].end..lines[next_idx].start]);
            }
        }
        let orig_tail = &text[lines[next_idx].start..lines[te].raw_end];
        let orig_delim =
            (orig_kind == ListItemKind::Ordered).then_some(lines[first_item].delimiter);
        let transformed = lift_and_renumber_split_tail(
            orig_tail,
            qd,
            orig_delim,
            fmt.style.indent,
            fmt.style.ol_style,
        );
        out.push_str(&transformed);
    } else if need_outer_next_sep && !last_is_empty {
        out.push_str(&para_sep);
    } else if !last_is_empty && lines[span_end_line].raw_end > lines[span_end_line].end {
        out.push('\r');
    }

    let fallback = range_start + out.len();
    let final_selection = if sel.range().is_empty() {
        Selection::caret(new_head.unwrap_or(fallback))
    } else {
        Selection {
            anchor: new_anchor.unwrap_or(body_base),
            head: new_head.unwrap_or(body_base + body_out.len()),
        }
    };

    Some(ListEdit {
        range: range_start..range_end,
        replacement: out,
        selection: final_selection,
    })
}

/// 7. 列表格式切换与取消命令（`OrderedList` / `UnorderedList` / `TaskList`）：
/// - 松散列表感知（跨单空行/引用分隔行，遇可见空段断开），自动覆盖尾项子树；
/// - 无序 ↔ 有序互转按新旧父项内容列差值同步平移子项缩进，保持 CommonMark 嵌套不塌陷；
/// - 取消列表时各项拆为独立段落（`\n\n` / `\n>\n`），同步提升子项并保障空项可见。
pub fn plan_list_format_toggle(
    text: &str,
    sel: Selection,
    target_kind: ListItemKind,
    opts: EditOptions,
    nl: &str,
) -> (EditPlan, bool) {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let r = sel.range();
    let at = r.start.min(text.len());
    let first_sel_line = doc.line_at_offset(at);
    let mut last_sel_line = doc.line_at_offset(r.end.min(text.len()));
    if last_sel_line > first_sel_line && r.end == lines[last_sel_line].start {
        last_sel_line -= 1;
    }

    let (span_first, span_last, depth_filter) = if r.is_empty() && lines[first_sel_line].is_item() {
        let cur = &lines[first_sel_line];
        let (f, l) = doc.contiguous_list_span(first_sel_line);
        (f, l, Some((cur.quote_depth, cur.indent_cols)))
    } else {
        (first_sel_line, last_sel_line, None)
    };

    let is_target_line = |l: &DocLine| -> bool {
        if l.in_literal {
            return false;
        }
        if let Some((qd, ic)) = depth_filter {
            l.is_item() && l.quote_depth == qd && l.indent_cols == ic
        } else if span_first == span_last {
            true
        } else {
            !l.is_blank && !l.is_quote_blank
        }
    };

    let target_indices: Vec<usize> = (span_first..=span_last)
        .filter(|&i| is_target_line(&lines[i]))
        .collect();

    let all_target = !target_indices.is_empty()
        && target_indices
            .iter()
            .all(|&i| lines[i].kind == Some(target_kind));

    // 分支 A：取消列表（所有目标行均已是目标列表类型）。
    if all_target {
        // 单行一级空列表项直接走可见空段退出。
        if target_indices.len() == 1
            && span_first == span_last
            && lines[target_indices[0]].is_empty_item(text)
            && doc.find_parent_item(target_indices[0]).is_none()
            && let Some(plan) = plan_empty_item_enter(text, sel, opts.clone(), nl)
        {
            return (plan, true);
        }

        // 所有目标项均为一级项（`indent_cols == 0`）：拆为独立段落（`\n\n`），提升子项并保障空项可见。
        if target_indices
            .iter()
            .all(|&i| doc.find_parent_item(i).is_none())
            && let Some(edit) = plan_cancel_selected_level1_items(
                &doc,
                &target_indices,
                sel,
                target_kind,
                ListFormatCtx::new(opts.indent, opts.ol_style, nl),
            )
        {
            return (to_edit_plan(edit), true);
        }

        // 嵌套项或跨块选区逐行取消。保留已有分隔与字面块，并同步左移有效的子项。
        let span_start = lines[span_first].start;
        let span_end = lines[span_last].raw_end;
        let mut out = String::new();
        let mut tracked_caret: Option<usize> = None;
        let mut active_shift: Option<(usize, isize)> = None;
        let mut previous_target_depth = None;

        for idx in span_first..=span_last {
            let l = &lines[idx];
            let raw_no_cr = &text[l.start..l.end];
            if idx > span_first {
                out.push_str(&text[lines[idx - 1].end..l.start]);
            }
            if is_target_line(l) {
                if let Some(depth) = previous_target_depth {
                    if depth == l.quote_depth {
                        out.push_str(&l.quote_sep());
                    }
                    out.push_str(nl);
                }
                let out_row_start = span_start + out.len();
                let new_prefix = format!("{}{}", l.quote, l.indent_str);
                let old_body = l.body_byte;
                out.push_str(&new_prefix);
                out.push_str(&raw_no_cr[old_body..]);
                if r.is_empty() && at >= l.start && at <= l.raw_end {
                    let body_off = (at - l.start).saturating_sub(old_body);
                    tracked_caret = Some(out_row_start + new_prefix.len() + body_off);
                }
                let shift = l.content_col.saturating_sub(l.indent_cols) as isize;
                active_shift = Some((l.quote_depth, -shift));
                previous_target_depth = Some(l.quote_depth);
            } else {
                if l.in_literal || l.is_blank || l.is_quote_blank {
                    out.push_str(raw_no_cr);
                    if l.in_literal {
                        active_shift = None;
                    }
                } else if let Some((pqd, delta)) = active_shift
                    && l.quote_depth == pqd
                    && delta != 0
                {
                    let ni = adjust_indent_by_delta(&l.indent_str, l.indent_cols, delta, None);
                    let old_pre = l.quote.len() + l.indent_str.len();
                    out.push_str(&l.quote);
                    out.push_str(&ni);
                    out.push_str(&raw_no_cr[old_pre..]);
                } else {
                    out.push_str(raw_no_cr);
                }
                previous_target_depth = None;
            }
        }
        if lines[span_last].raw_end > lines[span_last].end {
            out.push('\r');
        }
        let caret = tracked_caret.unwrap_or(span_start + out.len());
        return (
            EditPlan {
                range: span_start..span_end,
                replacement: out,
                selection: Selection::caret(caret),
                expand_owner: None,
            },
            true,
        );
    }

    // 分支 B：应用或切换列表类型（支持无序 ↔ 有序互转按新内容列同步平移子项缩进）。
    let edit_last = if let Some(&last_t) = target_indices.last()
        && lines[last_t].is_item()
    {
        span_last.max(doc.subtree_end(last_t))
    } else {
        span_last
    };
    let span_start = lines[span_first].start;
    let span_end = lines[edit_last].raw_end;

    let mut result = String::with_capacity(span_end - span_start + 32);
    let mut order_num = 1u64;
    let mut tracked_caret: Option<usize> = None;
    let mut active_child_delta: Option<(usize, usize, isize)> = None;

    for idx in span_first..=edit_last {
        if idx > span_first {
            result.push('\n');
        }
        let out_row_start = span_start + result.len();
        let l = &lines[idx];
        let raw_line = &text[l.start..l.end];
        let cr = if l.raw_end > l.end { "\r" } else { "" };
        let caret_on_row = r.is_empty() && at >= l.start && at <= l.raw_end;

        if idx <= span_last && is_target_line(l) {
            let prefix_keep = &raw_line[..l.quote.len() + l.indent_str.len()];
            let (old_body_rel, item_body) = if l.is_item() {
                (l.body_byte, &raw_line[l.body_byte..])
            } else {
                let p_len = l.quote.len() + l.indent_str.len();
                (p_len, &raw_line[p_len..])
            };

            let (new_marker_for_col, new_full_marker) = match target_kind {
                ListItemKind::Ordered => {
                    let num = match opts.ol_style {
                        OrderedListStyle::Increment => {
                            let cur = order_num;
                            order_num += 1;
                            cur
                        }
                        OrderedListStyle::FixedOne => 1,
                    };
                    let m = format_ol_prefix(num, '.', opts.indent);
                    (m.clone(), m)
                }
                ListItemKind::Unordered => {
                    let m = format_ul_prefix_with(opts.ul_style, opts.indent);
                    (m.clone(), m)
                }
                ListItemKind::Task => {
                    let ul_m = format_ul_prefix_with(opts.ul_style, opts.indent);
                    if let Some(task) = l.task {
                        // 混合选区统一为任务列表时保留已有任务的勾选状态（`[x]` / `[ ]`）。
                        let full = format!("{ul_m}[{}] ", if task.checked { 'x' } else { ' ' });
                        (ul_m, full)
                    } else {
                        let full = format_task_prefix_with(false, opts.ul_style, opts.indent);
                        (ul_m, full)
                    }
                }
            };

            if l.is_item() {
                let new_content_col = indent_columns_cm_from(l.indent_cols, &new_marker_for_col);
                let delta = new_content_col as isize - l.content_col as isize;
                active_child_delta = Some((l.quote_depth, l.indent_cols, delta));
            } else {
                active_child_delta = None;
            }

            result.push_str(prefix_keep);
            result.push_str(&new_full_marker);
            let new_body_rel = (span_start + result.len()) - out_row_start;
            result.push_str(item_body);

            if caret_on_row {
                let rel_at = at.saturating_sub(l.start).min(raw_line.len());
                let body_off = rel_at.saturating_sub(old_body_rel);
                tracked_caret = Some(out_row_start + new_body_rel + body_off);
            }
            result.push_str(cr);
            continue;
        }

        // 非目标行：若是前驱刚转换父项的嵌套子项或续行，按父项内容列差值同步平移缩进。
        if !l.is_blank
            && !l.is_quote_blank
            && !l.in_literal
            && let Some((pqd, parent_ic, delta)) = active_child_delta
            && l.quote_depth == pqd
            && l.indent_cols > parent_ic
            && delta != 0
        {
            let new_indent = adjust_indent_by_delta(&l.indent_str, l.indent_cols, delta, None);
            let old_pre = l.quote.len() + l.indent_str.len();
            result.push_str(&l.quote);
            result.push_str(&new_indent);
            let new_pre = l.quote.len() + new_indent.len();
            result.push_str(&raw_line[old_pre..]);
            if caret_on_row {
                let rel = at.saturating_sub(l.start).min(raw_line.len());
                let mapped = if rel >= old_pre {
                    rel - old_pre + new_pre
                } else {
                    rel.min(new_pre)
                };
                tracked_caret = Some(out_row_start + mapped);
            }
            result.push_str(cr);
            continue;
        }

        if !l.is_blank
            && !l.is_quote_blank
            && let Some((pqd, parent_ic, _)) = active_child_delta
            && (l.quote_depth != pqd || l.indent_cols <= parent_ic)
        {
            active_child_delta = None;
        }

        result.push_str(raw_line);
        if caret_on_row {
            let rel = at.saturating_sub(l.start).min(raw_line.len());
            tracked_caret = Some(out_row_start + rel);
        }
        result.push_str(cr);
    }

    let caret = tracked_caret.unwrap_or(span_start + result.len());
    (
        EditPlan {
            range: span_start..span_end,
            replacement: result,
            selection: Selection::caret(caret),
            expand_owner: None,
        },
        false,
    )
}

/// 供 `enter.rs` 复用：按所属列表项前缀构造同级下一个列表项的行首前缀。
pub(crate) fn next_list_item_prefix(
    owner: &super::model::LinePrefix,
    indent_opts: IndentOptions,
    ol_style: OrderedListStyle,
) -> String {
    let marker = if owner.ordered {
        let next_num = match ol_style {
            OrderedListStyle::Increment => owner.number.unwrap_or(1).saturating_add(1),
            OrderedListStyle::FixedOne => 1,
        };
        super::model::format_ordered_marker(next_num, owner.delimiter, &owner.marker, indent_opts)
    } else {
        owner.marker.clone()
    };
    let task_suffix = if owner.task.is_some() && !owner.ordered {
        "[ ] "
    } else {
        ""
    };
    format!("{}{}{}{}", owner.quote, owner.indent, marker, task_suffix)
}
