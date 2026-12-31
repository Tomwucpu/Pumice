//! 高层结构化列表与引用编辑操作：
//! 1. `plan_empty_item_enter`: 空列表/任务项（顶层/嵌套/引用内）按 `Enter` 退级或退出拆段；
//! 2. `plan_empty_quote_enter`: 空引用行按 `Enter` 逐层退出至可见空段；
//! 3. `plan_item_split_paragraph_after`: 列表内 `Ctrl+Enter` 原地拆出顶层/引用内可见空段；
//! 4. `plan_continuation_backspace`: 续行行首按 `Backspace` 一步消除换行与隐藏缩进并入上行；
//! 5. `plan_collapse_empty_paragraph_between_lists`: 两列表间唯一可见空段 `Backspace`/`Delete` 收拢合并与顺延重排；
//! 6. `plan_forward_delete_into_list_item`: 行尾 `Delete` 合并下一列表项并同步保护嵌套子项深度；
//! 7. `plan_list_format_toggle`: 松散列表感知的格式切换、子项缩进同步与取消列表拆段。

use std::collections::BTreeMap;
use std::ops::Range;

use crate::document::Selection;
use crate::edit_rules::{EditOptions, EditPlan, edit, effective_newline};
use crate::markdown::{BlockKind, Markdown, MathKind, OrderedListStyle};

use super::model::{
    DocLine, IndentOptions, ListDoc, ListEdit, ListFormatCtx, ListItemKind, ListStyle,
    OrderedLevel, PrefixRewrite, adjust_indent_by_delta, apply_prefix_rewrites, format_ol_prefix,
    format_ordered_marker, format_task_prefix_with, format_ul_prefix_with, indent_columns_cm,
    indent_columns_cm_from, is_pure_quote_blank_line, parse_prefix, strip_innermost_quote,
};
use super::renumber::collect_renumber_rewrites;
use super::visibility::{
    build_quote_empty_gap, is_quote_separator_visible_in_run,
    plan_insert_visible_quote_paragraph_after, plan_list_empty_subparagraph_gap,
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

/// 将单个非空一级列表项（及其非列表续行）脱离为独立普通段落，
/// 自动补齐前后 `\n\n`（或引用层 `\n>\n`）分隔、提升下方嵌套子项并重排剩余有序兄弟。
/// 供 `plan_upstream_item`（一级首项 `Backspace`）与 `plan_list_outdent`（一级项 `Shift+Tab`）共用。
pub(crate) fn outdent_single_level1_nonempty_item(
    doc: &ListDoc<'_>,
    item_idx: usize,
    sel: Selection,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
    nl: &str,
) -> ListEdit {
    let text = doc.text;
    let lines = &doc.lines;
    let cur = &lines[item_idx];
    let qd = cur.quote_depth;
    let own_end = doc.own_continuation_end(item_idx);

    let (quote_first, quote_end) = doc.quote_block_bounds(item_idx, qd);
    let prev_nonblank = (quote_first..item_idx)
        .rev()
        .find(|&i| !lines[i].is_gap_for(qd));
    let next_nonblank = (own_end + 1..quote_end).find(|&i| !lines[i].is_gap_for(qd));

    let gap_before = match prev_nonblank {
        Some(p) => item_idx.saturating_sub(p + 1),
        None => 0,
    };
    let gap_after = match next_nonblank {
        Some(n) => n.saturating_sub(own_end + 1),
        None => 0,
    };

    // 前后若紧邻同引用层非空内容（0 间隔行），补齐标准段落分隔（顶层 `\n\n`、引用层 `\n>\n`）。
    let para_sep = if qd == 0 {
        format!("{nl}{nl}")
    } else {
        format!("{nl}{}{nl}", cur.quote_sep())
    };
    let need_sep_before = prev_nonblank.is_some() && gap_before == 0;
    let need_sep_after = next_nonblank.is_some() && gap_after == 0;

    // 单个无前后粘连、无续行且无尾部重排的孤立一级项：走最小前缀删除区间，避免整行替换。
    let tail_end_line = next_nonblank.and_then(|n| split_tail_end_line(doc, n, qd));
    if !need_sep_before && !need_sep_after && own_end == item_idx && tail_end_line.is_none() {
        let strip_start = cur.start + cur.quote.len();
        let strip_end = cur.start + cur.body_byte;
        let map_off = |off: usize| -> usize {
            if off >= strip_end {
                off - (strip_end - strip_start)
            } else {
                off.min(strip_start)
            }
        };
        return ListEdit {
            range: strip_start..strip_end,
            replacement: String::new(),
            selection: Selection {
                anchor: map_off(sel.anchor),
                head: map_off(sel.head),
            },
        };
    }

    let range_start = if need_sep_before {
        lines[prev_nonblank.unwrap()].end
    } else {
        cur.start
    };

    // 若下方存在嵌套子项或有序列表，连带尾部一起纳入单次原子编辑以同步提升子项并从 1. 重排。
    let range_end = if let Some(te) = tail_end_line {
        lines[te].raw_end
    } else if need_sep_after {
        lines[next_nonblank.unwrap()].start
    } else {
        lines[own_end].raw_end
    };

    let mut out = String::with_capacity(range_end - range_start + 16);
    if need_sep_before {
        out.push_str(&para_sep);
    }

    let map_offset_in_line = |off: usize,
                              line: &DocLine,
                              old_prefix_len: usize,
                              new_prefix_len: usize,
                              out_line_start: usize,
                              mapped: &mut Option<usize>| {
        if mapped.is_some() || off < line.start || off > line.raw_end {
            return;
        }
        let rel = off - line.start;
        let new_rel = if rel >= old_prefix_len {
            rel - old_prefix_len + new_prefix_len
        } else {
            rel.min(new_prefix_len)
        };
        *mapped = Some(out_line_start + new_rel);
    };

    let mut new_anchor: Option<usize> = None;
    let mut new_head: Option<usize> = None;

    // 1. 输出当前脱离项及其自有非列表续行。
    for idx in item_idx..=own_end {
        if idx > item_idx {
            out.push_str(nl);
        }
        let l = &lines[idx];
        let out_line_start = range_start + out.len();
        let line_body_all = &text[l.start..l.end];
        if idx == item_idx {
            let old_prefix_len = l.body_byte;
            let new_prefix = &l.quote;
            map_offset_in_line(
                sel.anchor,
                l,
                old_prefix_len,
                new_prefix.len(),
                out_line_start,
                &mut new_anchor,
            );
            map_offset_in_line(
                sel.head,
                l,
                old_prefix_len,
                new_prefix.len(),
                out_line_start,
                &mut new_head,
            );
            out.push_str(new_prefix);
            out.push_str(&line_body_all[old_prefix_len..]);
        } else if l.is_gap_for(qd) {
            map_offset_in_line(sel.anchor, l, 0, 0, out_line_start, &mut new_anchor);
            map_offset_in_line(sel.head, l, 0, 0, out_line_start, &mut new_head);
            out.push_str(line_body_all);
        } else {
            let new_indent = adjust_indent_by_delta(
                &l.indent_str,
                l.indent_cols,
                -(cur.content_col as isize),
                None,
            );
            let old_prefix_len = l.quote.len() + l.indent_str.len();
            let new_prefix = format!("{}{}", l.quote, new_indent);
            map_offset_in_line(
                sel.anchor,
                l,
                old_prefix_len,
                new_prefix.len(),
                out_line_start,
                &mut new_anchor,
            );
            map_offset_in_line(
                sel.head,
                l,
                old_prefix_len,
                new_prefix.len(),
                out_line_start,
                &mut new_head,
            );
            out.push_str(&new_prefix);
            out.push_str(&line_body_all[old_prefix_len..]);
        }
    }

    // 2. 追加下方段落分隔与提升/重排后的尾部。
    if let Some(te) = tail_end_line {
        let next_idx = next_nonblank.unwrap();
        if need_sep_after {
            out.push_str(&para_sep);
        } else {
            out.push_str(&text[lines[own_end].end..lines[next_idx].start]);
        }
        let orig_tail = &text[lines[next_idx].start..lines[te].raw_end];
        let orig_delim = (cur.kind == Some(ListItemKind::Ordered)).then_some(cur.delimiter);
        let transformed_tail =
            lift_and_renumber_split_tail(orig_tail, qd, orig_delim, opts, ol_style);
        out.push_str(&transformed_tail);
        if range_end > lines[te].end && !out.ends_with('\r') && orig_tail.ends_with('\r') {
            out.push('\r');
        }
    } else if need_sep_after {
        out.push_str(&para_sep);
    } else if lines[own_end].raw_end > lines[own_end].end {
        out.push('\r');
    }

    let fallback_caret = range_start
        + if need_sep_before { para_sep.len() } else { 0 }
        + cur.quote.len();
    ListEdit {
        range: range_start..range_end,
        replacement: out,
        selection: Selection {
            anchor: new_anchor.unwrap_or(fallback_caret),
            head: new_head.unwrap_or(fallback_caret),
        },
    }
}

/// 将 `first_tail..=last_tail` 范围内属于 `item_idx` 孙子项与后续兄弟的缩进与有序编号规整为字符串。
/// - `sub_end`: 原 `item_idx` 的子树末行；
/// - `target_grand_col`: 若 `sub_end > own_end`，将孙子项最小缩进列对齐到此列宽（若为 `None` 则保持原样）；
/// - `renumber_level`: 若需重排 `sub_end + 1` 之后的有序兄弟，指定 `(OrderedLevel, start_num)`。
fn rewrite_tail_subtree_and_siblings(
    doc: &ListDoc<'_>,
    first_tail: usize,
    last_tail: usize,
    sub_end: usize,
    target_grand_col: Option<usize>,
    renumber_level: Option<(OrderedLevel, u64)>,
    qd: usize,
    style: ListStyle,
) -> String {
    let text = doc.text;
    let lines = &doc.lines;
    let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();

    if let Some(target_col) = target_grand_col
        && sub_end >= first_tail
    {
        let grand_end = sub_end.min(last_tail);
        let min_grand_cols = lines[first_tail..=grand_end]
            .iter()
            .filter(|l| !l.is_gap_for(qd) && !l.in_literal && l.quote_depth == qd)
            .map(|l| l.indent_cols)
            .min();
        if let Some(min_g) = min_grand_cols {
            let delta = target_col as isize - min_g as isize;
            if delta != 0 {
                for k in first_tail..=grand_end {
                    let desc = &lines[k];
                    if desc.is_gap_for(qd) || desc.in_literal || desc.quote_depth != qd {
                        continue;
                    }
                    let ni =
                        adjust_indent_by_delta(&desc.indent_str, desc.indent_cols, delta, None);
                    if ni != desc.indent_str {
                        rewrites.insert(
                            k,
                            PrefixRewrite {
                                old_prefix_len: desc.quote.len() + desc.indent_str.len(),
                                new_prefix: format!("{}{}", desc.quote, ni),
                            },
                        );
                    }
                }
            }
        }
    }

    if let Some((level, start_num)) = renumber_level {
        let sib_start = (sub_end + 1).max(first_tail);
        if sib_start <= last_tail {
            collect_renumber_rewrites(doc, sib_start, level, start_num, style, &[], &mut rewrites);
        }
    }

    let span_start = lines[first_tail].start;
    let span_end = lines[last_tail].raw_end;
    let mut rebuilt = text[span_start..span_end].to_owned();
    if let Some(edit) = apply_prefix_rewrites(text, lines, Selection::caret(0), &rewrites)
        && edit.range.start >= span_start
        && edit.range.end <= span_end
    {
        let rel_s = edit.range.start - span_start;
        let rel_e = edit.range.end - span_start;
        rebuilt.replace_range(rel_s..rel_e, &edit.replacement);
    }
    rebuilt
}

/// 1. 内部版：严格对标 Typora 1.14.18 `Node.upStream` 的统一解包原语。
///
/// 覆盖三种核心场景：
/// - 场景 A（空子段按 `Enter`）：将列表项内第 2+ 个空缩进子段落提升为同级新列表项并重排有序编号；
/// - 场景 B（嵌套空项按 `Enter` / 嵌套首子项按 `Backspace`）：将当前嵌套子项解包为父项子段落
///   （空子项呈可见无圆点缩进空行，非空保留正文并补段间分隔，保护自带孙子项缩进并重排剩余兄弟）；
/// - 场景 C（一级空项按 `Enter` / 一级首项按 `Backspace`）：解包出列表到顶层或外层引用可见段，
///   同步提升嵌套子项并重置下方有序列表。
pub(crate) fn plan_upstream_item_edit(
    text: &str,
    sel: Selection,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
    nl: &str,
) -> Option<ListEdit> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let r = sel.range();
    let idx = doc.line_at_offset(r.start);
    let cur = lines.get(idx)?;
    if cur.in_literal {
        return None;
    }

    // 场景 A：列表项内的空缩进子段落（如 `- p\n\n  |` 或 `- p\n\n  |\n\n  - c2`）→ 提升为同级新列表项。
    if cur.is_indented_blank {
        let owner_idx = doc.owning_item(idx)?;
        let owner = &lines[owner_idx];
        let qd = owner.quote_depth;
        let owner_pre = parse_prefix(&text[owner.start..owner.end])?;
        let next_prefix = next_list_item_prefix(&owner_pre, opts, ol_style);
        let (bound_first, bound_end) = doc.quote_block_bounds(owner_idx, qd);
        let prev_nonblank = (bound_first..idx)
            .rev()
            .find(|&i| !lines[i].is_gap_for(qd))
            .unwrap_or(owner_idx);
        let next_nonblank = (idx + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));

        let replace_start = lines[prev_nonblank].end;
        let mut replacement = format!("{nl}{next_prefix}");
        let caret = replace_start + replacement.len();

        let tail_end = next_nonblank.and_then(|n| split_tail_end_line(&doc, n, qd));
        let replace_end = if let Some(next_idx) = next_nonblank {
            replacement.push_str(nl);
            if let Some(te) = tail_end {
                let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
                // 若新提升的同级项为有序列表，重排其后同级有序兄弟；若其下方紧邻原属 owner 的更深子项且因进位缩进不足则补齐。
                if owner.kind == Some(ListItemKind::Ordered)
                    && ol_style == OrderedListStyle::Increment
                {
                    let next_num = owner.ordered_num.unwrap_or(1).saturating_add(1);
                    let new_marker =
                        format_ordered_marker(next_num, owner.delimiter, &owner.marker, opts);
                    let new_content_col = indent_columns_cm_from(owner.indent_cols, &new_marker);
                    // 若紧随其后的是更深嵌套项且缩进不足新内容列，补齐其缩进防止脱离。
                    let mut child_scan = next_idx;
                    let mut min_child_cols: Option<usize> = None;
                    let mut child_end = next_idx;
                    while child_scan <= te {
                        let l = &lines[child_scan];
                        if l.is_gap_for(qd) {
                            child_scan += 1;
                            continue;
                        }
                        if l.quote_depth == qd && l.indent_cols > owner.indent_cols {
                            min_child_cols =
                                Some(min_child_cols.map_or(l.indent_cols, |m| m.min(l.indent_cols)));
                            child_end = child_scan;
                            child_scan += 1;
                        } else {
                            break;
                        }
                    }
                    if let Some(min_c) = min_child_cols
                        && min_c < new_content_col
                    {
                        let pad = new_content_col - min_c;
                        for k in next_idx..=child_end {
                            let l = &lines[k];
                            if l.is_gap_for(qd) || l.in_literal || l.quote_depth != qd {
                                continue;
                            }
                            let ni = adjust_indent_by_delta(
                                &l.indent_str,
                                l.indent_cols,
                                pad as isize,
                                None,
                            );
                            rewrites.insert(
                                k,
                                PrefixRewrite {
                                    old_prefix_len: l.quote.len() + l.indent_str.len(),
                                    new_prefix: format!("{}{}", l.quote, ni),
                                },
                            );
                        }
                    }
                    collect_renumber_rewrites(
                        &doc,
                        next_idx,
                        OrderedLevel::new(qd, owner.indent_cols, owner.delimiter),
                        next_num.saturating_add(1),
                        ListStyle::new(opts, ol_style),
                        &[],
                        &mut rewrites,
                    );
                }
                let span_start = lines[next_idx].start;
                let span_end = lines[te].raw_end;
                let mut rebuilt = text[span_start..span_end].to_owned();
                if let Some(edit) =
                    apply_prefix_rewrites(text, lines, Selection::caret(0), &rewrites)
                    && edit.range.start >= span_start
                    && edit.range.end <= span_end
                {
                    rebuilt.replace_range(
                        (edit.range.start - span_start)..(edit.range.end - span_start),
                        &edit.replacement,
                    );
                }
                replacement.push_str(&rebuilt);
                span_end
            } else {
                lines[next_idx].start
            }
        } else if qd == 0 {
            text.len()
        } else {
            lines[bound_end - 1].end
        };

        return Some(ListEdit {
            range: replace_start..replace_end,
            replacement,
            selection: Selection::caret(caret),
        });
    }

    if !cur.is_item() {
        return None;
    }

    let qd = cur.quote_depth;
    let is_empty = cur.is_empty_item(text);
    let own_end = doc.own_continuation_end(idx);
    let sub_end = doc.subtree_end(idx);

    // 场景 B：嵌套列表项（存在父级列表项）→ 解包为父项下的子段落（严格复刻 Typora upStream）。
    if let Some(parent_idx) = doc.find_parent_item(idx) {
        let parent = &lines[parent_idx];
        let child_indent = doc.list_item_child_indent(parent_idx, opts);
        let style = ListStyle::new(opts, ol_style);
        let (bound_first, bound_end) = doc.quote_block_bounds(parent_idx, qd);

        // B1：空嵌套子项（无非列表续行）→ 父项下可见缩进空子段（保护孙子项并重排剩余有序兄弟）。
        if is_empty && own_end == idx {
            let mut base =
                plan_list_empty_subparagraph_gap(&doc, parent_idx, idx..idx + 1, &child_indent, nl);
            let next_nonblank = (idx + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));
            if let Some(next_idx) = next_nonblank
                && let Some(last_tail) = split_tail_end_line(&doc, next_idx, qd)
            {
                let target_grand_col = (sub_end > idx)
                    .then_some(cur.indent_cols.clamp(parent.content_col, parent.content_col + 3));
                let renumber_level = (cur.kind == Some(ListItemKind::Ordered)
                    && ol_style == OrderedListStyle::Increment)
                    .then_some((OrderedLevel::new(qd, cur.indent_cols, cur.delimiter), 1));
                let orig_tail = &text[lines[next_idx].start..lines[last_tail].raw_end];
                let rebuilt = rewrite_tail_subtree_and_siblings(
                    &doc,
                    next_idx,
                    last_tail,
                    sub_end,
                    target_grand_col,
                    renumber_level,
                    qd,
                    style,
                );
                if rebuilt != orig_tail {
                    base.replacement.push_str(&rebuilt);
                    base.range.end = lines[last_tail].raw_end;
                }
            }
            return Some(base);
        }

        // B2：非空嵌套子项（如嵌套首子项行首 Backspace）→ 转为父项下松散子段落。
        let prev_nonblank = (bound_first..idx)
            .rev()
            .find(|&i| !lines[i].is_gap_for(qd))
            .unwrap_or(parent_idx);
        let next_nonblank = (own_end + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));
        let gap_before = idx.saturating_sub(prev_nonblank + 1);
        let para_sep = if qd == 0 {
            format!("{nl}{nl}")
        } else {
            format!("{nl}{}{nl}", cur.quote_sep())
        };
        let need_sep_before = gap_before == 0;
        let range_start = if need_sep_before {
            lines[prev_nonblank].end
        } else {
            cur.start
        };
        let tail_end = next_nonblank.and_then(|n| split_tail_end_line(&doc, n, qd));
        let range_end = if let Some(te) = tail_end {
            lines[te].raw_end
        } else {
            lines[own_end].raw_end
        };

        let mut out = String::with_capacity(range_end - range_start + 16);
        if need_sep_before {
            out.push_str(&para_sep);
        }
        let body_caret = range_start + out.len() + child_indent.len();

        let cont_shift = parent.content_col as isize - cur.content_col as isize;
        for line_i in idx..=own_end {
            if line_i > idx {
                out.push_str(nl);
            }
            let l = &lines[line_i];
            let raw = &text[l.start..l.end];
            if line_i == idx {
                out.push_str(&child_indent);
                out.push_str(&raw[l.body_byte..]);
            } else if l.is_gap_for(qd) {
                out.push_str(raw);
            } else {
                let ni = adjust_indent_by_delta(&l.indent_str, l.indent_cols, cont_shift, None);
                out.push_str(&l.quote);
                out.push_str(&ni);
                out.push_str(&raw[l.quote.len() + l.indent_str.len()..]);
            }
        }

        if let Some(te) = tail_end {
            let next_idx = next_nonblank.unwrap();
            out.push_str(&text[lines[own_end].end..lines[next_idx].start]);
            let target_grand_col = (sub_end > own_end)
                .then_some(cur.indent_cols.clamp(parent.content_col, parent.content_col + 3));
            let renumber_level = (cur.kind == Some(ListItemKind::Ordered)
                && ol_style == OrderedListStyle::Increment)
                .then_some((OrderedLevel::new(qd, cur.indent_cols, cur.delimiter), 1));
            let rebuilt = rewrite_tail_subtree_and_siblings(
                &doc,
                next_idx,
                te,
                sub_end,
                target_grand_col,
                renumber_level,
                qd,
                style,
            );
            out.push_str(&rebuilt);
        } else if lines[own_end].raw_end > lines[own_end].end {
            out.push('\r');
        }

        return Some(ListEdit {
            range: range_start..range_end,
            replacement: out,
            selection: Selection::caret(body_caret),
        });
    }

    // 场景 C：一级列表项（顶层或引用内一级）→ 退出为顶层/引用内段落。
    if is_empty && own_end == idx {
        let orig_delim = (cur.kind == Some(ListItemKind::Ordered)).then_some(cur.delimiter);
        let base = if qd == 0 {
            plan_replace_lines_with_visible_empty_paragraph(&doc, idx, idx, nl)
        } else {
            let quote_prefix = cur.normalized_quote_prefix();
            plan_replace_lines_with_visible_quote_paragraph(&doc, idx, idx, &quote_prefix, nl)
        };
        return Some(combine_split_with_tail(
            &doc, base, qd, orig_delim, opts, ol_style,
        ));
    }
    Some(outdent_single_level1_nonempty_item(
        &doc, idx, sel, opts, ol_style, nl,
    ))
}

/// 1. 公开版：统一 `upStream`（空子段升同级项 / 嵌套项解包为父项子段 / 一级项退出列表）。
pub fn plan_upstream_item(
    text: &str,
    sel: Selection,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    plan_upstream_item_edit(text, sel, opts.indent, opts.ol_style, nl).map(to_edit_plan)
}

/// 1b. 内部版：空列表/任务项退出（供 `indent.rs` 一级空项 `Shift+Tab` 复用）。
pub(crate) fn plan_empty_item_enter_edit(
    text: &str,
    sel: Selection,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
    nl: &str,
) -> Option<ListEdit> {
    plan_upstream_item_edit(text, sel, opts, ol_style, nl)
}

/// 1c. 公开版：空列表/任务项按 `Enter`（委托至 `plan_upstream_item`）。
pub fn plan_empty_item_enter(
    text: &str,
    sel: Selection,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    plan_upstream_item(text, sel, opts, nl)
}

/// 1d. 列表项内新建子段落（对标 Typora `Ctrl+Enter` 及第 2+ 非空子段按 `Enter`）：
/// 拆分当前行后半段至同项新子段落，行尾时按可见空子段不变量补齐干净分隔空行，不跳出列表。
pub fn plan_list_subparagraph_enter(
    text: &str,
    sel: Selection,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let r = sel.range();
    let idx = doc.line_at_offset(r.start);
    let cur = lines.get(idx)?;
    if cur.in_literal {
        return None;
    }
    let owner_idx = doc.owning_item(idx)?;
    let owner = &lines[owner_idx];
    let qd = owner.quote_depth;
    let child_indent = doc.list_item_child_indent(owner_idx, opts.indent);
    let sep_line = if qd == 0 {
        String::new()
    } else {
        owner.quote_sep()
    };

    // 选区仅在同行且光标/选区末尾贴合行尾（后半段为空）→ 在当前行之后插入严格可见的缩进空子段。
    if r.end >= cur.end && doc.line_at_offset(r.end) == idx {
        let (_, bound_end) = doc.quote_block_bounds(owner_idx, qd);
        let next_nonblank = (idx + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));
        let replace_end = next_nonblank.map_or_else(
            || {
                if qd == 0 {
                    text.len()
                } else {
                    lines[bound_end - 1].end
                }
            },
            |n| lines[n].start,
        );
        let mut replacement = format!("{nl}{sep_line}{nl}{child_indent}");
        let caret = r.start + replacement.len();
        if next_nonblank.is_some() {
            replacement.push_str(nl);
            replacement.push_str(&sep_line);
            replacement.push_str(nl);
        }
        return Some(EditPlan {
            range: r.start..replace_end,
            replacement,
            selection: Selection::caret(caret),
            expand_owner: None,
        });
    }

    // 行首或行中拆分：后半段非空，天然可见，仅需在拆分点插入干净段落分隔 + 项内缩进前缀。
    let replacement = format!("{nl}{sep_line}{nl}{child_indent}");
    let caret = r.start + replacement.len();
    Some(EditPlan {
        range: r,
        replacement,
        selection: Selection::caret(caret),
        expand_owner: None,
    })
}

/// 1e. 非首列表项行首退格转为前驱兄弟项的子段落（对标 Typora `tryConvertListItemToUpperParagraph`）：
/// 空项与非空项均先变为前驱项子段落（空项呈可见无圆点缩进空行），同步校准自带孙子项并重排后续有序兄弟。
pub fn plan_convert_item_to_prev_subparagraph(
    text: &str,
    sel: Selection,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let idx = doc.line_at_offset(sel.range().start);
    let cur = lines.get(idx)?;
    if cur.in_literal || !cur.is_item() {
        return None;
    }
    let prev_sib = doc.find_prev_sibling(idx)?;
    let prev = &lines[prev_sib];
    let qd = cur.quote_depth;
    let prev_child_indent = doc.list_item_child_indent(prev_sib, opts.indent);
    let style = ListStyle::new(opts.indent, opts.ol_style);
    let own_end = doc.own_continuation_end(idx);
    let sub_end = doc.subtree_end(idx);
    let (bound_first, bound_end) = doc.quote_block_bounds(prev_sib, qd);

    // 计算孙子项校准目标列：仅当孙子项缩进超出前驱项合法范围 `[prev.content_col, prev.content_col + 3]` 时对齐。
    let grand_target_col = if sub_end > own_end {
        let min_g = lines[(own_end + 1)..=sub_end]
            .iter()
            .filter(|l| !l.is_gap_for(qd) && !l.in_literal && l.quote_depth == qd)
            .map(|l| l.indent_cols)
            .min();
        min_g.and_then(|mc| {
            if mc < prev.content_col || mc > prev.content_col + 3 {
                Some(prev.content_col)
            } else {
                None
            }
        })
    } else {
        None
    };

    let renumber_level = (cur.kind == Some(ListItemKind::Ordered)
        && opts.ol_style == OrderedListStyle::Increment)
        .then_some((
            OrderedLevel::new(qd, cur.indent_cols, cur.delimiter),
            cur.ordered_num.unwrap_or(1),
        ));

    // 情况 1：空非首项（如 `- a\n- |` 或 `1. a\n2. |\n3. c`）→ 转为前驱项可见缩进空子段。
    if cur.is_empty_item(text) && own_end == idx {
        let mut base = plan_list_empty_subparagraph_gap(
            &doc,
            prev_sib,
            idx..idx + 1,
            &prev_child_indent,
            nl,
        );
        let next_nonblank = (idx + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));
        if let Some(next_idx) = next_nonblank
            && let Some(last_tail) = split_tail_end_line(&doc, next_idx, qd)
        {
            let orig_tail = &text[lines[next_idx].start..lines[last_tail].raw_end];
            let rebuilt = rewrite_tail_subtree_and_siblings(
                &doc,
                next_idx,
                last_tail,
                sub_end,
                grand_target_col,
                renumber_level,
                qd,
                style,
            );
            if rebuilt != orig_tail {
                base.replacement.push_str(&rebuilt);
                base.range.end = lines[last_tail].raw_end;
            }
        }
        return Some(to_edit_plan(base));
    }

    // 情况 2：非空非首项（如 `1. A\n2. |B\n3. C`）→ 转为前驱项松散子段落（`1. A\n\n   |B\n2. C`）。
    let prev_nonblank = (bound_first..idx)
        .rev()
        .find(|&i| !lines[i].is_gap_for(qd))
        .unwrap_or(prev_sib);
    let next_nonblank = (own_end + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));
    let gap_before = idx.saturating_sub(prev_nonblank + 1);
    let para_sep = if qd == 0 {
        format!("{nl}{nl}")
    } else {
        format!("{nl}{}{nl}", cur.quote_sep())
    };
    let need_sep_before = gap_before == 0;
    let range_start = if need_sep_before {
        lines[prev_nonblank].end
    } else {
        cur.start
    };
    let tail_end = next_nonblank.and_then(|n| split_tail_end_line(&doc, n, qd));
    let range_end = if let Some(te) = tail_end {
        lines[te].raw_end
    } else {
        lines[own_end].raw_end
    };

    let mut out = String::with_capacity(range_end - range_start + 16);
    if need_sep_before {
        out.push_str(&para_sep);
    }
    let body_caret = range_start + out.len() + prev_child_indent.len();

    let cont_shift = prev.content_col as isize - cur.content_col as isize;
    for line_i in idx..=own_end {
        if line_i > idx {
            out.push_str(nl);
        }
        let l = &lines[line_i];
        let raw = &text[l.start..l.end];
        if line_i == idx {
            out.push_str(&prev_child_indent);
            out.push_str(&raw[l.body_byte..]);
        } else if l.is_gap_for(qd) {
            out.push_str(raw);
        } else {
            let ni = adjust_indent_by_delta(&l.indent_str, l.indent_cols, cont_shift, None);
            out.push_str(&l.quote);
            out.push_str(&ni);
            out.push_str(&raw[l.quote.len() + l.indent_str.len()..]);
        }
    }

    if let Some(te) = tail_end {
        let next_idx = next_nonblank.unwrap();
        out.push_str(&text[lines[own_end].end..lines[next_idx].start]);
        let rebuilt = rewrite_tail_subtree_and_siblings(
            &doc,
            next_idx,
            te,
            sub_end,
            grand_target_col,
            renumber_level,
            qd,
            style,
        );
        out.push_str(&rebuilt);
    } else if lines[own_end].raw_end > lines[own_end].end {
        out.push('\r');
    }

    Some(EditPlan {
        range: range_start..range_end,
        replacement: out,
        selection: Selection::caret(body_caret),
        expand_owner: None,
    })
}

/// 1f. 删除无子树的前驱空兄弟列表项（对标 Typora `v()`）：
/// 如 `- \n- |b` → `- |b`，`1. \n2. |b\n3. c` → `1. |b\n2. c`。
pub fn plan_delete_prev_empty_sibling(
    text: &str,
    sel: Selection,
    opts: EditOptions,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let idx = doc.line_at_offset(sel.range().start);
    let cur = lines.get(idx)?;
    if cur.in_literal || !cur.is_item() {
        return None;
    }
    let prev_sib = doc.find_prev_sibling(idx)?;
    let prev = &lines[prev_sib];
    if !prev.is_empty_item(text) || doc.subtree_end(prev_sib) != prev_sib {
        return None;
    }
    let del_start = prev.start;
    let del_end = cur.start;
    let qd = cur.quote_depth;

    if cur.kind == Some(ListItemKind::Ordered)
        && opts.ol_style == OrderedListStyle::Increment
        && let Some(tail_end) = split_tail_end_line(&doc, idx, qd)
    {
        let start_num = if prev.kind == Some(ListItemKind::Ordered) && prev.delimiter == cur.delimiter
        {
            prev.ordered_num.unwrap_or(1)
        } else {
            cur.ordered_num.unwrap_or(1)
        };
        let mut rewrites = BTreeMap::new();
        collect_renumber_rewrites(
            &doc,
            idx,
            OrderedLevel::new(qd, cur.indent_cols, cur.delimiter),
            start_num,
            ListStyle::new(opts.indent, opts.ol_style),
            &[],
            &mut rewrites,
        );
        let new_cur_body = if let Some(rw) = rewrites.get(&idx) {
            cur.body_byte - rw.old_prefix_len + rw.new_prefix.len()
        } else {
            cur.body_byte
        };
        let span_start = cur.start;
        let span_end = lines[tail_end].raw_end;
        let mut rebuilt = text[span_start..span_end].to_owned();
        if let Some(edit) = apply_prefix_rewrites(text, lines, Selection::caret(0), &rewrites)
            && edit.range.start >= span_start
            && edit.range.end <= span_end
        {
            rebuilt.replace_range(
                (edit.range.start - span_start)..(edit.range.end - span_start),
                &edit.replacement,
            );
        }
        return Some(EditPlan {
            range: del_start..span_end,
            replacement: rebuilt,
            selection: Selection::caret(del_start + new_cur_body),
            expand_owner: None,
        });
    }

    Some(EditPlan {
        range: del_start..del_end,
        replacement: String::new(),
        selection: Selection::caret(del_start + cur.body_byte),
        expand_owner: None,
    })
}

/// 1g. 空列表/任务项按 `Delete`（对标 Typora `k()`）：
/// 若下方存在后继块/兄弟项/子项，删除当前空项自身并跳至下一块正文起点（同步提升孙子项并重排有序）；
/// 若位于容器末尾无后继块，则走 `plan_upstream_item` 退化为段落/父项空子段。
pub fn plan_empty_item_delete(
    text: &str,
    sel: Selection,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let idx = doc.line_at_offset(sel.range().start);
    let cur = lines.get(idx)?;
    if cur.in_literal || !cur.is_empty_item(text) {
        return None;
    }
    let qd = cur.quote_depth;
    let (bound_first, bound_end) = doc.quote_block_bounds(idx, qd);
    let next_nonblank = (idx + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));
    let Some(next_idx) = next_nonblank else {
        return plan_upstream_item(text, sel, opts, nl);
    };

    let prev_nonblank = (bound_first..idx)
        .rev()
        .find(|&i| !lines[i].is_gap_for(qd));
    let next = &lines[next_idx];
    let sub_end = doc.subtree_end(idx);
    let style = ListStyle::new(opts.indent, opts.ol_style);

    // 若下一行是普通段落（非列表且非缩进续行）且上方有同层内容，删除当前空项后保留段落分隔。
    let next_is_detached_block = !next.is_item() && next.indent_cols == 0;
    if next_is_detached_block && let Some(prev_idx) = prev_nonblank {
        let para_sep = if qd == 0 {
            format!("{nl}{nl}")
        } else {
            format!("{nl}{}{nl}", cur.quote_sep())
        };
        let del_start = lines[prev_idx].end;
        let del_end = next.start;
        let caret = del_start + para_sep.len() + next.body_byte;
        return Some(EditPlan {
            range: del_start..del_end,
            replacement: para_sep,
            selection: Selection::caret(caret),
            expand_owner: None,
        });
    }

    let del_start = cur.start;
    let tail_end = split_tail_end_line(&doc, next_idx, qd);
    if let Some(te) = tail_end {
        let target_grand_col = (sub_end > idx).then_some(cur.indent_cols);
        let renumber_level = (cur.kind == Some(ListItemKind::Ordered)
            && opts.ol_style == OrderedListStyle::Increment)
            .then_some((
                OrderedLevel::new(qd, cur.indent_cols, cur.delimiter),
                cur.ordered_num.unwrap_or(1),
            ));
        let rebuilt = rewrite_tail_subtree_and_siblings(
            &doc,
            next_idx,
            te,
            sub_end,
            target_grand_col,
            renumber_level,
            qd,
            style,
        );
        let first_rebuilt_line = rebuilt.split('\n').next().unwrap_or("").trim_end_matches('\r');
        let next_body_byte = parse_prefix(first_rebuilt_line)
            .map_or(0, |p| p.body_start());
        return Some(EditPlan {
            range: del_start..lines[te].raw_end,
            replacement: rebuilt,
            selection: Selection::caret(del_start + next_body_byte),
            expand_owner: None,
        });
    }

    Some(EditPlan {
        range: del_start..next.start,
        replacement: String::new(),
        selection: Selection::caret(del_start + next.body_byte),
        expand_owner: None,
    })
}

/// 1h. 剥离引用块当前段落（含多行软折行续行）最内层一层 `>`（对标 Typora `T()`）：
/// 若前后紧邻同层引用内容，自动补齐外层段落分隔空行（`\n\n` 或外层 `\n>\n`），
/// 供引用首段首行 `Backspace` 与引用块 `Shift+Tab` 共用。
pub(crate) fn plan_quote_unwrap_paragraph_edit(
    text: &str,
    sel: Selection,
    nl: &str,
) -> Option<ListEdit> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let r = sel.range();
    let idx = doc.line_at_offset(r.start);
    let cur = lines.get(idx)?;
    if cur.in_literal || cur.quote_depth == 0 || cur.is_item() {
        return None;
    }
    if cur.is_quote_blank {
        return plan_empty_quote_enter_edit(text, sel, nl);
    }

    let qd = cur.quote_depth;
    let (q_first, q_end) = doc.quote_block_bounds(idx, qd);
    let is_same_para_line = |i: usize| -> bool {
        let l = &lines[i];
        !l.in_literal
            && !l.is_blank
            && !l.is_quote_blank
            && !l.is_indented_blank
            && !l.is_item()
            && l.quote_depth == qd
    };

    // 定位当前引用段落（含软折行续行）的起止行；选区跨越同段多行时合并覆盖。
    let mut para_first = idx;
    while para_first > q_first && is_same_para_line(para_first - 1) {
        para_first -= 1;
    }
    let end_idx = doc.line_at_offset(r.end.min(text.len())).min(q_end - 1);
    let mut para_last = end_idx.max(idx);
    while para_last + 1 < q_end && is_same_para_line(para_last + 1) {
        para_last += 1;
    }

    let prev_in_quote = (q_first..para_first)
        .rev()
        .find(|&i| !lines[i].is_gap_for(qd));
    let next_in_quote = (para_last + 1..q_end).find(|&i| !lines[i].is_gap_for(qd));

    let outer_qd = qd - 1;
    let outer_quote_prefix = strip_innermost_quote(&cur.quote);
    let outer_sep = if outer_qd == 0 {
        format!("{nl}{nl}")
    } else {
        format!("{nl}{}{nl}", outer_quote_prefix.trim_end())
    };

    let range_start = if let Some(prev_i) = prev_in_quote {
        lines[prev_i].end
    } else {
        lines[para_first].start
    };
    let range_end = if let Some(next_i) = next_in_quote {
        lines[next_i].start
    } else {
        lines[para_last].raw_end
    };

    let mut out = String::with_capacity(range_end - range_start + 8);
    if prev_in_quote.is_some() {
        out.push_str(&outer_sep);
    }

    let mut new_anchor: Option<usize> = None;
    let mut new_head: Option<usize> = None;

    for line_i in para_first..=para_last {
        if line_i > para_first {
            out.push_str(nl);
        }
        let l = &lines[line_i];
        let raw = &text[l.start..l.end];
        let out_line_start = range_start + out.len();
        let (old_pre, new_pre) = if l.quote_depth >= qd {
            if let Some(gt_rel) = raw[..l.quote.len()].rfind('>') {
                let mut strip_end = gt_rel + 1;
                if strip_end < l.quote.len() {
                    let ws = raw[strip_end..l.quote.len()]
                        .bytes()
                        .take_while(|b| matches!(b, b' ' | b'\t'))
                        .count();
                    strip_end += ws;
                }
                (strip_end, raw[..gt_rel].to_owned())
            } else {
                (0, String::new())
            }
        } else {
            (0, String::new())
        };

        let map_off = |off: usize, slot: &mut Option<usize>| {
            if slot.is_some() || off < l.start || off > l.raw_end {
                return;
            }
            let rel = off - l.start;
            let mapped = if rel >= old_pre {
                rel - old_pre + new_pre.len()
            } else {
                rel.min(new_pre.len())
            };
            *slot = Some(out_line_start + mapped);
        };
        map_off(sel.anchor, &mut new_anchor);
        map_off(sel.head, &mut new_head);

        out.push_str(&new_pre);
        out.push_str(&raw[old_pre..]);
    }

    if next_in_quote.is_some() {
        out.push_str(&outer_sep);
    } else if lines[para_last].raw_end > lines[para_last].end {
        out.push('\r');
    }

    let fallback = range_start
        + if prev_in_quote.is_some() {
            outer_sep.len()
        } else {
            0
        }
        + outer_quote_prefix.len();
    Some(ListEdit {
        range: range_start..range_end,
        replacement: out,
        selection: Selection {
            anchor: new_anchor.unwrap_or(fallback),
            head: new_head.unwrap_or(fallback),
        },
    })
}

/// 1h 公开版：剥离引用当前段一层 `>` 并补齐前后分隔空行。
pub fn plan_quote_unwrap_paragraph(text: &str, sel: Selection, nl: &str) -> Option<EditPlan> {
    plan_quote_unwrap_paragraph_edit(text, sel, nl).map(to_edit_plan)
}

/// 将容器前缀解析为各 `>` 分隔段对应的最小缩进列宽序列，例如：
/// - `"  "` -> `[2]`（0 层引用 + 2 列缩进）
/// - `"> "` -> `[0, 0]`（1 层引用）
/// - `">   "` -> `[0, 2]`（1 层引用 + 2 列列表缩进）
/// - `"  > "` -> `[2, 0]`（2 列列表缩进 + 1 层引用）
fn parse_container_prefix_requirements(prefix: &str) -> Vec<usize> {
    let mut reqs = Vec::new();
    let bytes = prefix.as_bytes();
    let mut i = 0;
    let mut col = 0usize;
    loop {
        let ws_start = i;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        let next_col = indent_columns_cm_from(col, &prefix[ws_start..i]);
        reqs.push(next_col - col);
        col = next_col;
        if i < bytes.len() && bytes[i] == b'>' {
            i += 1;
            col += 1;
            // `>` 后的单个空格属于引用标记本身，不计入后续列表缩进。
            if i < bytes.len() && bytes[i] == b' ' {
                i += 1;
                col += 1;
            }
            continue;
        }
        break;
    }
    reqs
}

/// 判断源码行 `line` 是否已满足容器前缀要求 `reqs`（由 `parse_container_prefix_requirements` 生成）。
fn line_satisfies_container_prefix(line: &str, reqs: &[usize]) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut col = 0usize;
    for (seg_idx, &min_indent) in reqs.iter().enumerate() {
        let ws_start = i;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        let next_col = indent_columns_cm_from(col, &line[ws_start..i]);
        if next_col - col < min_indent {
            return false;
        }
        col = next_col;
        if seg_idx + 1 < reqs.len() {
            if bytes.get(i) != Some(&b'>') {
                return false;
            }
            i += 1;
            col += 1;
            if bytes.get(i) == Some(&b' ') {
                i += 1;
                col += 1;
            }
        }
    }
    true
}

/// 剥离行首可能残缺的容器前缀（空格、Tab、`>`），返回剩余正文切片。
fn strip_partial_container_prefix(line: &str) -> &str {
    let trimmed_len = line
        .bytes()
        .take_while(|&b| matches!(b, b' ' | b'\t' | b'>'))
        .count();
    &line[trimmed_len..]
}

/// 计算包裹 `line_start` 的外层容器链（无序/有序列表、GFM 任务列表、引用块、GitHub Alerts 及嵌套组合）
/// 对应的规范续行前缀，以及最内层容器的结束字节偏移。
fn enclosing_container_continuation_prefix(
    text: &str,
    line_start: usize,
    md: &Markdown,
    opts: EditOptions,
) -> Option<(String, usize)> {
    let mut containers: Vec<&crate::Block> = md
        .blocks
        .iter()
        .filter(|b| {
            matches!(b.kind, BlockKind::Quote | BlockKind::ListItem { .. })
                && b.range.start < line_start
                && line_start < b.range.end
        })
        .collect();
    if containers.is_empty() {
        return None;
    }
    containers.sort_by_key(|b| (b.range.start, std::cmp::Reverse(b.range.end)));
    let inner_end = containers.last()?.range.end;

    // 常见情形（纯引用/Alert、纯列表/任务列表、引用/Alert 内嵌列表/任务列表）：无“列表内嵌引用”。
    let mut seen_item = false;
    let mut has_quote_inside_item = false;
    for c in &containers {
        match c.kind {
            BlockKind::ListItem { .. } => seen_item = true,
            BlockKind::Quote if seen_item => {
                has_quote_inside_item = true;
                break;
            }
            _ => {}
        }
    }

    if !has_quote_inside_item {
        let last = containers.last()?;
        let prefix = match last.kind {
            BlockKind::Quote => "> ".repeat(containers.len()),
            BlockKind::ListItem { .. } => {
                let owner_ls = text[..last.range.start].rfind('\n').map_or(0, |i| i + 1);
                let owner_le = text[last.range.start..]
                    .find('\n')
                    .map_or(text.len(), |i| last.range.start + i);
                let owner_line = text[owner_ls..owner_le].trim_end_matches('\r');
                let pre = parse_prefix(owner_line)?;
                if pre.marker.is_empty() {
                    return None;
                }
                pre.item_continuation_indent(opts.indent)
            }
            _ => return None,
        };
        return Some((prefix, inner_end));
    }

    // 复合嵌套情形（如 `- > a`、`- > - a`）：沿外到内容器链逐层拼接续行前缀。
    let mut prefix = String::new();
    for c in &containers {
        match c.kind {
            BlockKind::Quote => prefix.push_str("> "),
            BlockKind::ListItem { .. } => {
                let c_ls = text[..c.range.start].rfind('\n').map_or(0, |i| i + 1);
                let c_le = text[c.range.start..]
                    .find('\n')
                    .map_or(text.len(), |i| c.range.start + i);
                let c_line = text[c_ls..c_le].trim_end_matches('\r');
                let rel = c.range.start.saturating_sub(c_ls).min(c_line.len());
                let slice = &c_line[rel..];
                let pre = parse_prefix(slice)?;
                if pre.marker.is_empty() {
                    return None;
                }
                let indent_col = indent_columns_cm(&pre.indent);
                let width = indent_columns_cm_from(indent_col, &pre.marker);
                prefix.push_str(&" ".repeat(width.max(2)));
            }
            _ => {}
        }
    }
    (!prefix.is_empty()).then_some((prefix, inner_end))
}

/// Live 模式下删空容器（无序/有序列表、GFM 任务列表、引用块、GitHub Alerts 及嵌套组合）内的
/// 懒续行（或紧邻懒续行的前缀行）时，自动补齐当前行与紧随同段懒续行的容器前缀，
/// 合并为单次可撤销原子编辑，防止后续行掉出容器。
pub(crate) fn plan_lazy_continuation_empty_erase(
    text: &str,
    del_range: Range<usize>,
    md: &Markdown,
    opts: EditOptions,
) -> Option<EditPlan> {
    if del_range.is_empty() || del_range.end > text.len() {
        return None;
    }
    let line_start = text[..del_range.start].rfind('\n').map_or(0, |i| i + 1);
    if line_start == 0 {
        return None;
    }
    let line_raw_end = text[del_range.start..]
        .find('\n')
        .map_or(text.len(), |i| del_range.start + i);
    if del_range.end > line_raw_end {
        return None;
    }
    let line_no_cr = text[line_start..line_raw_end].trim_end_matches('\r');
    let line_end = line_start + line_no_cr.len();
    if del_range.end > line_end {
        return None;
    }

    // 跳过字面块、表格、公式块、分割线、标题与 Alert 标题行。
    let is_special = |pos: usize| -> bool {
        md.code_block_at(pos).is_some()
            || md.html_block_at(pos).is_some()
            || md.tables.iter().any(|t| t.start <= pos && pos < t.end)
            || md
                .math
                .iter()
                .any(|m| m.kind == MathKind::Display && m.range.start <= pos && pos < m.range.end)
            || md
                .front_matter
                .as_ref()
                .is_some_and(|f| f.start <= pos && pos < f.end)
            || md.blocks.iter().any(|b| {
                matches!(b.kind, BlockKind::Rule | BlockKind::Heading(_))
                    && b.range.start <= pos
                    && pos < b.range.end
            })
    };
    if is_special(line_start)
        || is_special(del_range.start)
        || md.alert_on_line(line_start, line_raw_end).is_some()
    {
        return None;
    }
    // 列表项首行（`- a` / `- [ ] a`）自身已带标记，不属于懒续行。
    if parse_prefix(line_no_cr).is_some_and(|p| !p.marker.is_empty()) {
        return None;
    }
    // 仅当删除前确有正文内容且删除后该行正文被清空时触发。
    if strip_partial_container_prefix(line_no_cr).is_empty() {
        return None;
    }
    let rem = format!(
        "{}{}",
        &text[line_start..del_range.start],
        &text[del_range.end..line_end]
    );
    if !strip_partial_container_prefix(&rem).is_empty() {
        return None;
    }

    let (req_prefix, inner_end) =
        enclosing_container_continuation_prefix(text, line_start, md, opts)?;
    let reqs = parse_container_prefix_requirements(&req_prefix);
    let cur_satisfied = line_satisfies_container_prefix(&rem, &reqs);

    // 向后扫描同段落内紧随的续行，直到空行、新块起点或最内层容器结束。
    let mut following: Vec<(usize, usize, usize, String, bool)> = Vec::new();
    let mut scan = if line_raw_end < text.len() {
        line_raw_end + 1
    } else {
        text.len()
    };
    let mut any_following_lazy = false;
    while scan < inner_end && scan < text.len() {
        let next_raw_end = text[scan..].find('\n').map_or(text.len(), |i| scan + i);
        let next_no_cr = text[scan..next_raw_end].trim_end_matches('\r');
        let next_end = scan + next_no_cr.len();
        if next_no_cr.trim().is_empty() || is_pure_quote_blank_line(next_no_cr) {
            break;
        }
        if md
            .blocks
            .iter()
            .any(|b| b.range.start >= scan && b.range.start < next_raw_end)
        {
            break;
        }
        let sat = line_satisfies_container_prefix(next_no_cr, &reqs);
        if !sat {
            any_following_lazy = true;
        }
        let normalized = if sat {
            next_no_cr.to_owned()
        } else {
            format!("{req_prefix}{}", strip_partial_container_prefix(next_no_cr))
        };
        following.push((scan, next_end, next_raw_end, normalized, !sat));
        scan = if next_raw_end < text.len() {
            next_raw_end + 1
        } else {
            text.len()
        };
    }

    if cur_satisfied && !any_following_lazy {
        return None;
    }

    let new_cur_line = if cur_satisfied {
        rem
    } else {
        req_prefix.clone()
    };
    let last_dirty_idx = following.iter().rposition(|(_, _, _, _, dirty)| *dirty);
    let mut replacement = new_cur_line.clone();
    let edit_end = if let Some(last_ix) = last_dirty_idx {
        // 保留当前行末尾与各中间行的原始换行符（`\n` / `\r\n`）。
        replacement.push_str(&text[line_end..following[0].0]);
        for (i, (_, orig_end, _, norm, _)) in following[..=last_ix].iter().enumerate() {
            replacement.push_str(norm);
            if i < last_ix {
                replacement.push_str(&text[*orig_end..following[i + 1].0]);
            }
        }
        following[last_ix].1
    } else {
        line_end
    };

    let caret = line_start + new_cur_line.len();
    Some(edit(line_start..edit_end, replacement, caret))
}

/// 1i. 结构感知非空选区删除（兼顾可选覆写文本 `insert_text`，供 Backspace / Delete / Cut / 键入覆写共用）：
/// - 跨列表项/跨引用删除时剥离尾行容器前缀与标记合并入首行，不残留孤立空壳前缀；
/// - 若选区删除了带嵌套后代的父项，自动提升/对齐选区后悬空的残余子项，杜绝产生 ≥4 空格缩进代码块；
/// - 自动重排受影响的同级有序列表编号，且保护 Alert 标题行与字面块/表格不受破坏。
pub fn plan_selection_erase(
    text: &str,
    sel: Selection,
    md: &Markdown,
    opts: EditOptions,
    insert_text: &str,
) -> Option<EditPlan> {
    let r = sel.range();
    if r.is_empty() {
        return None;
    }
    // 全选清空/替换直接走原子全文替换。
    if r.start == 0 && r.end == text.len() {
        return None;
    }
    // 字面块与表格交由各自专属处理器。
    let probe_end = r.end.saturating_sub(1);
    let in_special = |pos: usize| -> bool {
        md.code_block_at(pos).is_some()
            || md.html_block_at(pos).is_some()
            || md.tables.iter().any(|t| t.start <= pos && pos < t.end)
            || md
                .math
                .iter()
                .any(|m| m.kind == MathKind::Display && m.range.start <= pos && pos < m.range.end)
            || md
                .front_matter
                .as_ref()
                .is_some_and(|f| f.start <= pos && pos < f.end)
    };
    if in_special(r.start) || in_special(probe_end) {
        return None;
    }

    // 单行选区删切清空容器内懒续行时，自动补齐当前行与紧随懒续行前缀，防止后续行掉出容器。
    if insert_text.is_empty()
        && let Some(plan) = plan_lazy_continuation_empty_erase(text, r.clone(), md, opts.clone())
    {
        return Some(plan);
    }

    let doc = ListDoc::parse_around(text, r.clone());
    let lines = &doc.lines;
    if lines.is_empty() {
        return None;
    }
    let first_idx = doc.line_at_offset(r.start);
    let first = &lines[first_idx];
    let selected_last_idx = doc.line_at_offset(probe_end);
    let end_idx = doc.line_at_offset(r.end);
    let ends_at_line_boundary = selected_last_idx < end_idx;
    let deletes_whole_lines =
        r.start == first.start && ends_at_line_boundary && insert_text.is_empty();
    // 半开选区若已包含换行符，部分行删除要把下一行正文作为待合并的尾部。
    let last_idx = if ends_at_line_boundary && !deletes_whole_lines {
        if in_special(r.end) {
            return None;
        }
        end_idx
    } else {
        selected_last_idx
    };

    // 单行普通选区直接走常规替换；仅跨行选区或整行覆盖带子树/有序兄弟的列表项才进入结构感知路径。
    let last = &lines[last_idx];
    let involves_container = (first_idx..=last_idx).any(|i| {
        let l = &lines[i];
        l.is_item() || l.quote_depth > 0 || l.indent_cols > 0
    }) || lines
        .get(last_idx + 1)
        .is_some_and(|n| n.is_item() || n.indent_cols > 0);
    if !involves_container {
        return None;
    }
    if first_idx == last_idx {
        // 单行选区未涵盖行首标记或未触及整个列表项时，普通替换即足够。
        if !first.is_item() || r.start > first.start || r.end < first.end {
            return None;
        }
    }
    // Alert 标题行受保护：仅允许 Alert 正文内部跨段删除，不把正文误并入 `[!KIND]` 标题行。
    if md.alert_on_line(first.start, first.raw_end).is_some() && first_idx < last_idx {
        return None;
    }

    // 情况 A：整行选择（`r.start == first.start` 且 `r.end == lines[after_idx].start`，如删除完整列表项行）。
    if deletes_whole_lines {
        let after_idx = end_idx;
        let qd = lines[after_idx].quote_depth;
        let mut range_end = r.end;
        let mut replacement = String::new();
        let style = ListStyle::new(opts.indent, opts.ol_style);

        // 查找删区之前最近存活的祖先/同级项，用于对齐悬空子项与重排有序编号。
        let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
        if let Some(te) = split_tail_end_line(&doc, after_idx, qd) {
            let after_line = &lines[after_idx];
            if after_line.indent_cols > 0 {
                // 检查删区上方是否仍有能合法容纳 `after_line` 的父项。
                let surviving_parent = (0..first_idx).rev().find_map(|i| {
                    let l = &lines[i];
                    if l.is_gap_for(qd) || l.in_literal {
                        return None;
                    }
                    if l.quote_depth == qd && l.is_item() && l.indent_cols < after_line.indent_cols
                    {
                        Some(i)
                    } else {
                        None
                    }
                });
                let max_allowed =
                    surviving_parent.map_or(0, |p| lines[p].content_col + 3);
                if after_line.indent_cols > max_allowed {
                    let target_col =
                        surviving_parent.map_or(0, |p| lines[p].content_col);
                    let sub_end = doc.subtree_end(last_idx).min(te);
                    let lift_end = sub_end.max(after_idx);
                    let min_c = lines[after_idx..=lift_end]
                        .iter()
                        .filter(|l| !l.is_gap_for(qd) && !l.in_literal && l.quote_depth == qd)
                        .map(|l| l.indent_cols)
                        .min()
                        .unwrap_or(after_line.indent_cols);
                    let delta = target_col as isize - min_c as isize;
                    if delta != 0 {
                        for k in after_idx..=lift_end {
                            let l = &lines[k];
                            if l.is_gap_for(qd) || l.in_literal || l.quote_depth != qd {
                                continue;
                            }
                            let ni = adjust_indent_by_delta(
                                &l.indent_str,
                                l.indent_cols,
                                delta,
                                None,
                            );
                            rewrites.insert(
                                k,
                                PrefixRewrite {
                                    old_prefix_len: l.quote.len() + l.indent_str.len(),
                                    new_prefix: format!("{}{}", l.quote, ni),
                                },
                            );
                        }
                    }
                }
            }
            if after_line.kind == Some(ListItemKind::Ordered)
                && opts.ol_style == OrderedListStyle::Increment
            {
                let prev_sib = doc.find_prev_sibling(first_idx).filter(|&p| {
                    lines[p].indent_cols == after_line.indent_cols
                        && lines[p].kind == Some(ListItemKind::Ordered)
                        && lines[p].delimiter == after_line.delimiter
                });
                let start_num = prev_sib
                    .and_then(|p| lines[p].ordered_num)
                    .map_or(1, |n| n.saturating_add(1));
                collect_renumber_rewrites(
                    &doc,
                    after_idx,
                    OrderedLevel::new(qd, after_line.indent_cols, after_line.delimiter),
                    start_num,
                    style,
                    &[],
                    &mut rewrites,
                );
            }
            if !rewrites.is_empty() {
                let span_start = lines[after_idx].start;
                let span_end = lines[te].raw_end;
                let mut rebuilt = text[span_start..span_end].to_owned();
                if let Some(edit) =
                    apply_prefix_rewrites(text, lines, Selection::caret(0), &rewrites)
                    && edit.range.start >= span_start
                    && edit.range.end <= span_end
                {
                    rebuilt.replace_range(
                        (edit.range.start - span_start)..(edit.range.end - span_start),
                        &edit.replacement,
                    );
                }
                replacement = rebuilt;
                range_end = span_end;
            }
        }
        let caret_line = if replacement.is_empty() {
            &text[lines[after_idx].start..lines[after_idx].end]
        } else {
            replacement.split('\n').next().unwrap_or("").trim_end_matches('\r')
        };
        let body_off = parse_prefix(caret_line).map_or(0, |p| p.body_start());
        return Some(EditPlan {
            range: r.start..range_end,
            replacement,
            selection: Selection::caret(r.start + body_off),
            expand_owner: None,
        });
    }

    // 情况 B：一般跨行/跨项选区：保留首行选区前部分 + 容器感知多行覆写文本 + 剥离尾行容器前缀后的剩余部分。
    let head_prefix_kept = &text[first.start..r.start];
    let tail_start = if first_idx < last_idx && r.end <= last.start + last.body_byte {
        (last.start + last.body_byte).min(last.end)
    } else {
        r.end.min(last.end)
    };
    let tail_str = &text[tail_start..last.end];
    let effective_insert = if r.start > first.start
        && !insert_text.is_empty()
        && insert_text.contains(['\n', '\r'])
    {
        crate::edit_rules::prefix_multiline_for_container(text, md, r.start, insert_text, &opts)
    } else {
        insert_text.to_owned()
    };
    let merged_line = format!("{head_prefix_kept}{effective_insert}{tail_str}");
    let caret = first.start + head_prefix_kept.len() + effective_insert.len();

    let mut out = merged_line;
    let mut range_end = last.raw_end;

    // 检查尾行之后的悬空子项提升与有序列表重排。
    let qd = first.quote_depth;
    let style = ListStyle::new(opts.indent, opts.ol_style);
    let after_start = last_idx + 1;
    let next_nonblank = (after_start..lines.len()).find(|&i| !lines[i].is_gap_for(qd));
    if let Some(next_idx) = next_nonblank
        && let Some(te) = split_tail_end_line(&doc, next_idx, qd)
    {
        let last_sub_end = doc.subtree_end(last_idx);
        let merged_owner = if first.is_item() && r.start >= first.start + first.body_byte {
            Some(first_idx)
        } else if r.start > first.start {
            doc.owning_item(first_idx)
        } else {
            None
        };

        let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
        // 1. 若 `last` 带有嵌套子树（`last_sub_end > last_idx`），按合并后宿主 `merged_owner` 对齐/提升。
        if last_sub_end >= next_idx {
            let lift_end = last_sub_end.min(te);
            let min_c = lines[next_idx..=lift_end]
                .iter()
                .filter(|l| !l.is_gap_for(qd) && !l.in_literal && l.quote_depth == qd)
                .map(|l| l.indent_cols)
                .min();
            if let Some(mc) = min_c {
                let delta: isize = match merged_owner {
                    None => -(mc as isize),
                    Some(owner_i) => {
                        let owner = &lines[owner_i];
                        if last.indent_cols > owner.indent_cols {
                            let target = last
                                .indent_cols
                                .clamp(owner.content_col, owner.content_col + 3);
                            target as isize - mc as isize
                        } else if mc < owner.content_col || mc > owner.content_col + 3 {
                            owner.content_col as isize - mc as isize
                        } else {
                            0
                        }
                    }
                };
                if delta != 0 {
                    for k in next_idx..=lift_end {
                        let l = &lines[k];
                        if l.is_gap_for(qd) || l.in_literal || l.quote_depth != qd {
                            continue;
                        }
                        let ni = adjust_indent_by_delta(&l.indent_str, l.indent_cols, delta, None);
                        if ni != l.indent_str {
                            rewrites.insert(
                                k,
                                PrefixRewrite {
                                    old_prefix_len: l.quote.len() + l.indent_str.len(),
                                    new_prefix: format!("{}{}", l.quote, ni),
                                },
                            );
                        }
                    }
                }
            }
        }

        // 2. 若合并后宿主为有序列表项，顺延重排其后同级有序兄弟。
        if let Some(owner_i) = merged_owner
            && lines[owner_i].kind == Some(ListItemKind::Ordered)
            && opts.ol_style == OrderedListStyle::Increment
        {
            let owner = &lines[owner_i];
            let next_num = owner.ordered_num.unwrap_or(1).saturating_add(1);
            let renum_from = if last_sub_end >= next_idx && last.indent_cols > owner.indent_cols {
                (last_sub_end + 1).min(te + 1)
            } else {
                next_idx
            };
            if renum_from <= te {
                collect_renumber_rewrites(
                    &doc,
                    renum_from,
                    OrderedLevel::new(qd, owner.indent_cols, owner.delimiter),
                    next_num,
                    style,
                    &[],
                    &mut rewrites,
                );
            }
        } else if last.kind == Some(ListItemKind::Ordered)
            && opts.ol_style == OrderedListStyle::Increment
        {
            // 若选区起止位于不同列表层级（如首行是普通段，尾行是有序项），重排尾行之后剩余有序兄弟从 1. 起算。
            let renum_from = (last_sub_end + 1).max(next_idx);
            if renum_from <= te {
                collect_renumber_rewrites(
                    &doc,
                    renum_from,
                    OrderedLevel::new(last.quote_depth, last.indent_cols, last.delimiter),
                    1,
                    style,
                    &[],
                    &mut rewrites,
                );
            }
        }

        if !rewrites.is_empty() {
            let span_start = lines[next_idx].start;
            let span_end = lines[te].raw_end;
            let mut rebuilt = text[span_start..span_end].to_owned();
            if let Some(edit) = apply_prefix_rewrites(text, lines, Selection::caret(0), &rewrites)
                && edit.range.start >= span_start
                && edit.range.end <= span_end
            {
                rebuilt.replace_range(
                    (edit.range.start - span_start)..(edit.range.end - span_start),
                    &edit.replacement,
                );
            }
            out.push_str(&text[last.end..span_start]);
            out.push_str(&rebuilt);
            range_end = span_end;
        } else if last.raw_end > last.end {
            out.push('\r');
        }
    } else if last.raw_end > last.end {
        out.push('\r');
    }

    Some(EditPlan {
        range: first.start..range_end,
        replacement: out,
        selection: Selection::caret(caret),
        expand_owner: None,
    })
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
    for _ in 0..2 {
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
        // 严格匹配夹在两块之间的唯一可见空段（线性 k-1 模型：恰 2 行间隔且光标位于第 2 行可见空段）。
        if run_first > bound_first
            && run_end < bound_end
            && run_end - run_first == 2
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
    if forward && at == cur.end && !cur.is_blank && !cur.is_quote_blank && !cur.is_indented_blank {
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
        if run_end - run_first == 2 && run_end < bound_end {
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
) -> EditPlan {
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
            !l.is_blank && !l.is_quote_blank && !l.is_indented_blank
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
            return plan;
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
            return to_edit_plan(edit);
        }

        // 嵌套项或跨块选区逐行取消。保留已有分隔与字面块，并同步左移有效的子项。
        let span_start = lines[span_first].start;
        let span_end = lines[span_last].raw_end;
        let mut out = String::new();
        let mut mapped_anchor: Option<usize> = None;
        let mut mapped_head: Option<usize> = None;
        let mut active_shift: Option<(usize, isize)> = None;
        let mut previous_target_depth = None;

        let map_row_off = |off: usize,
                           l: &DocLine,
                           old_pre: usize,
                           new_pre: usize,
                           out_row_start: usize,
                           slot: &mut Option<usize>| {
            if slot.is_none() && off >= l.start && off <= l.raw_end {
                let rel = (off - l.start).min(l.end - l.start);
                let new_rel = if rel >= old_pre {
                    rel - old_pre + new_pre
                } else {
                    rel.min(new_pre)
                };
                *slot = Some(out_row_start + new_rel);
            }
        };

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
                map_row_off(
                    sel.anchor,
                    l,
                    old_body,
                    new_prefix.len(),
                    out_row_start,
                    &mut mapped_anchor,
                );
                map_row_off(
                    sel.head,
                    l,
                    old_body,
                    new_prefix.len(),
                    out_row_start,
                    &mut mapped_head,
                );
                let shift = l.content_col.saturating_sub(l.indent_cols) as isize;
                active_shift = Some((l.quote_depth, -shift));
                previous_target_depth = Some(l.quote_depth);
            } else {
                let out_row_start = span_start + out.len();
                if l.in_literal || l.is_blank || l.is_quote_blank {
                    out.push_str(raw_no_cr);
                    map_row_off(sel.anchor, l, 0, 0, out_row_start, &mut mapped_anchor);
                    map_row_off(sel.head, l, 0, 0, out_row_start, &mut mapped_head);
                    if l.in_literal {
                        active_shift = None;
                    }
                } else if let Some((pqd, delta)) = active_shift
                    && l.quote_depth == pqd
                    && delta != 0
                {
                    let ni = adjust_indent_by_delta(&l.indent_str, l.indent_cols, delta, None);
                    let old_pre = l.quote.len() + l.indent_str.len();
                    let new_pre = format!("{}{}", l.quote, ni);
                    out.push_str(&new_pre);
                    out.push_str(&raw_no_cr[old_pre..]);
                    map_row_off(
                        sel.anchor,
                        l,
                        old_pre,
                        new_pre.len(),
                        out_row_start,
                        &mut mapped_anchor,
                    );
                    map_row_off(
                        sel.head,
                        l,
                        old_pre,
                        new_pre.len(),
                        out_row_start,
                        &mut mapped_head,
                    );
                } else {
                    out.push_str(raw_no_cr);
                    map_row_off(sel.anchor, l, 0, 0, out_row_start, &mut mapped_anchor);
                    map_row_off(sel.head, l, 0, 0, out_row_start, &mut mapped_head);
                }
                previous_target_depth = None;
            }
        }
        if lines[span_last].raw_end > lines[span_last].end {
            out.push('\r');
        }
        let fallback = span_start + out.len();
        let next_sel = if r.is_empty() {
            Selection::caret(mapped_head.unwrap_or(fallback))
        } else {
            Selection {
                anchor: mapped_anchor.unwrap_or(span_start),
                head: mapped_head.unwrap_or(fallback),
            }
        };
        return EditPlan {
            range: span_start..span_end,
            replacement: out,
            selection: next_sel,
            expand_owner: None,
        };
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
    let mut mapped_anchor: Option<usize> = None;
    let mut mapped_head: Option<usize> = None;
    let mut active_child_delta: Option<(usize, usize, isize)> = None;

    let map_row_off_b = |off: usize,
                         l: &DocLine,
                         old_pre: usize,
                         new_pre: usize,
                         out_row_start: usize,
                         slot: &mut Option<usize>| {
        if slot.is_none() && off >= l.start && off <= l.raw_end {
            let rel = (off - l.start).min(l.end - l.start);
            let new_rel = if rel >= old_pre {
                rel - old_pre + new_pre
            } else {
                rel.min(new_pre)
            };
            *slot = Some(out_row_start + new_rel);
        }
    };

    for idx in span_first..=edit_last {
        if idx > span_first {
            result.push('\n');
        }
        let out_row_start = span_start + result.len();
        let l = &lines[idx];
        let raw_line = &text[l.start..l.end];
        let cr = if l.raw_end > l.end { "\r" } else { "" };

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

            map_row_off_b(
                sel.anchor,
                l,
                old_body_rel,
                new_body_rel,
                out_row_start,
                &mut mapped_anchor,
            );
            map_row_off_b(
                sel.head,
                l,
                old_body_rel,
                new_body_rel,
                out_row_start,
                &mut mapped_head,
            );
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
            map_row_off_b(
                sel.anchor,
                l,
                old_pre,
                new_pre,
                out_row_start,
                &mut mapped_anchor,
            );
            map_row_off_b(
                sel.head,
                l,
                old_pre,
                new_pre,
                out_row_start,
                &mut mapped_head,
            );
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
        map_row_off_b(sel.anchor, l, 0, 0, out_row_start, &mut mapped_anchor);
        map_row_off_b(sel.head, l, 0, 0, out_row_start, &mut mapped_head);
        result.push_str(cr);
    }

    let fallback = span_start + result.len();
    let next_sel = if r.is_empty() {
        Selection::caret(mapped_head.unwrap_or(fallback))
    } else {
        Selection {
            anchor: mapped_anchor.unwrap_or(span_start),
            head: mapped_head.unwrap_or(fallback),
        }
    };
    EditPlan {
        range: span_start..span_end,
        replacement: result,
        selection: next_sel,
        expand_owner: None,
    }
}

/// 在列表项内当前段落上方/下方插入同一列表项内的可见缩进空子段落（严格对标 Typora `getClosetBlock()`）。
pub(crate) fn plan_insert_list_subparagraph(
    text: &str,
    sel: Selection,
    before: bool,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let idx = doc.line_at_offset(sel.range().start.min(text.len()));
    let cur = lines.get(idx)?;
    if cur.in_literal {
        return None;
    }
    let owner_idx = doc.owning_item(idx)?;
    let owner = &lines[owner_idx];
    let qd = owner.quote_depth;
    let child_indent = doc.list_item_child_indent(owner_idx, opts.indent);
    let sep_line = if qd == 0 {
        String::new()
    } else {
        owner.quote_sep()
    };

    // 定位当前所在段落（同一列表项内非空、非子列表项、非空白分隔的连续行）。
    let is_same_subpara = |i: usize| -> bool {
        let l = &lines[i];
        !l.in_literal
            && !l.is_gap_for(qd)
            && !l.is_item()
            && l.quote_depth == qd
            && l.indent_cols >= owner.content_col
    };
    if !before {
        let mut para_last = idx;
        if idx == owner_idx || is_same_subpara(idx) {
            while para_last + 1 < lines.len() && is_same_subpara(para_last + 1) {
                para_last += 1;
            }
        }
        return Some(to_edit_plan(plan_list_empty_subparagraph_gap(
            &doc,
            owner_idx,
            (para_last + 1)..(para_last + 1),
            &child_indent,
            nl,
        )));
    }

    let mut para_first = idx;
    if is_same_subpara(idx) {
        while para_first > owner_idx + 1 && is_same_subpara(para_first - 1) {
            para_first -= 1;
        }
    }
    if para_first > owner_idx {
        // 第 2+ 个子段落之前：直接插入可见缩进空子段。
        return Some(to_edit_plan(plan_list_empty_subparagraph_gap(
            &doc,
            owner_idx,
            para_first..para_first,
            &child_indent,
            nl,
        )));
    }
    // 首段之前：CommonMark 中列表项以空行开头至多允许 1 个空行，因此将原首段内容下移到缩进续段，
    // 光标停留在首行列表项标记后的空段落内（保持在同一列表项内）。
    let body_start = owner.start + owner.body_byte;
    let body = &text[body_start..owner.end];
    if body.trim().is_empty() {
        // 本身已是空列表项：在下方补一个缩进空子段并把光标留在首行空段。
        let insert_at = owner.end;
        let replacement = format!("{nl}{sep_line}{nl}{child_indent}");
        return Some(EditPlan {
            range: insert_at..insert_at,
            replacement,
            selection: Selection::caret(body_start),
            expand_owner: None,
        });
    }
    let replacement = format!("{nl}{sep_line}{nl}{child_indent}{body}");
    Some(EditPlan {
        range: body_start..owner.end,
        replacement,
        selection: Selection::caret(body_start),
        expand_owner: None,
    })
}

/// 在引用块（非列表）内当前段落上方/下方插入同层级可见空引用段。
pub(crate) fn plan_insert_quote_paragraph(
    text: &str,
    sel: Selection,
    before: bool,
    nl: &str,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let idx = doc.line_at_offset(sel.range().start.min(text.len()));
    let cur = lines.get(idx)?;
    if cur.in_literal || cur.quote_depth == 0 || doc.owning_item(idx).is_some() {
        return None;
    }
    let qd = cur.quote_depth;
    let (q_first, q_end) = doc.quote_block_bounds(idx, qd);
    let is_same_para = |i: usize| -> bool {
        let l = &lines[i];
        !l.in_literal && !l.is_gap_for(qd) && !l.is_item() && l.quote_depth == qd
    };
    let quote_prefix = cur.normalized_quote_prefix();
    if before {
        let mut para_first = idx;
        if !cur.is_quote_blank {
            while para_first > q_first && is_same_para(para_first - 1) {
                para_first -= 1;
            }
        }
        return Some(to_edit_plan(super::visibility::plan_visible_empty_gap(
            &doc,
            idx,
            para_first..para_first,
            &quote_prefix,
            nl,
        )));
    }
    let mut para_last = idx;
    if !cur.is_quote_blank {
        while para_last + 1 < q_end && is_same_para(para_last + 1) {
            para_last += 1;
        }
    }
    Some(to_edit_plan(plan_insert_visible_quote_paragraph_after(
        &doc,
        para_last,
        &quote_prefix,
        nl,
    )))
}

/// 删除单个列表项（或项内第 2+ 个子段落），同步提升失去父级的嵌套子项并重排剩余有序兄弟。
/// 若删除的是唯一顶层项且无其余兄弟/外层引用，则返回 `None` 由调用方回退顶层块删除。
pub(crate) fn plan_delete_list_item(
    text: &str,
    sel: Selection,
    opts: EditOptions,
    nl: &str,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let idx = doc.line_at_offset(sel.range().start.min(text.len()));
    let cur = lines.get(idx)?;
    if cur.in_literal {
        return None;
    }
    let owner_idx = doc.owning_item(idx)?;
    let owner = &lines[owner_idx];
    let qd = owner.quote_depth;
    let (bound_first, bound_end) = doc.quote_block_bounds(owner_idx, qd);

    // 若光标位于项内第 2+ 个子段落（非项首行且非子项），仅删除该子段落并收拢空行。
    let is_subpara = idx > owner_idx
        && !cur.is_item()
        && !cur.is_gap_for(qd)
        && !doc.is_first_paragraph_in_item(owner_idx, idx);
    if is_subpara {
        let mut p_first = idx;
        while p_first > owner_idx + 1
            && !lines[p_first - 1].is_gap_for(qd)
            && !lines[p_first - 1].is_item()
            && !lines[p_first - 1].in_literal
            && lines[p_first - 1].indent_cols >= owner.content_col
        {
            p_first -= 1;
        }
        let mut p_last = idx;
        while p_last + 1 < bound_end
            && !lines[p_last + 1].is_gap_for(qd)
            && !lines[p_last + 1].is_item()
            && !lines[p_last + 1].in_literal
            && lines[p_last + 1].indent_cols >= owner.content_col
        {
            p_last += 1;
        }
        let prev_nonblank = (bound_first..p_first)
            .rev()
            .find(|&i| !lines[i].is_gap_for(qd));
        let next_nonblank = (p_last + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));
        let sep = if qd == 0 {
            format!("{nl}{nl}")
        } else {
            format!("{nl}{}{nl}", owner.quote_sep())
        };
        return match (prev_nonblank, next_nonblank) {
            (Some(prev_i), Some(next_i)) => Some(EditPlan {
                range: lines[prev_i].end..lines[next_i].start,
                replacement: sep.clone(),
                selection: Selection::caret(lines[prev_i].end + sep.len()),
                expand_owner: None,
            }),
            (Some(prev_i), None) => Some(EditPlan {
                range: lines[prev_i].end..lines[p_last].end,
                replacement: String::new(),
                selection: Selection::caret(lines[prev_i].end),
                expand_owner: None,
            }),
            _ => None,
        };
    }

    let own_end = doc.own_continuation_end(owner_idx);
    let sub_end = doc.subtree_end(owner_idx);
    let prev_nonblank = (bound_first..owner_idx)
        .rev()
        .find(|&i| !lines[i].is_gap_for(qd));
    let next_nonblank = (own_end + 1..bound_end).find(|&i| !lines[i].is_gap_for(qd));

    // 判断是否为所在列表中唯一的顶层项（无前驱兄弟、无后继兄弟且无嵌套子项）：交由顶层块删除清空。
    let prev_same_list = prev_nonblank.is_some_and(|p| {
        lines[p].quote_depth == qd && (lines[p].is_item() || lines[p].indent_cols > 0)
    });
    let next_same_list = next_nonblank.is_some_and(|n| {
        lines[n].quote_depth == qd && (lines[n].is_item() || lines[n].indent_cols > 0)
    });
    if qd == 0 && !prev_same_list && !next_same_list && sub_end == own_end {
        return None;
    }

    let style = ListStyle::new(opts.indent, opts.ol_style);
    if let Some(next_idx) = next_nonblank {
        let tail_end = split_tail_end_line(&doc, next_idx, qd);
        if let Some(te) = tail_end {
            let target_grand_col = (sub_end > own_end).then_some(owner.indent_cols);
            let renumber_level = (owner.kind == Some(ListItemKind::Ordered)
                && opts.ol_style == OrderedListStyle::Increment)
                .then_some((
                    OrderedLevel::new(qd, owner.indent_cols, owner.delimiter),
                    owner.ordered_num.unwrap_or(1),
                ));
            let rebuilt = rewrite_tail_subtree_and_siblings(
                &doc,
                next_idx,
                te,
                sub_end,
                target_grand_col,
                renumber_level,
                qd,
                style,
            );
            let del_start = lines[owner_idx].start;
            let first_line = rebuilt.split('\n').next().unwrap_or("").trim_end_matches('\r');
            let body_off = parse_prefix(first_line).map_or(0, |p| p.body_start());
            return Some(EditPlan {
                range: del_start..lines[te].raw_end,
                replacement: rebuilt,
                selection: Selection::caret(del_start + body_off),
                expand_owner: None,
            });
        }
        let del_start = if prev_nonblank.is_some() {
            lines[prev_nonblank.unwrap()].end
        } else {
            lines[owner_idx].start
        };
        let sep = if prev_nonblank.is_some() {
            if qd == 0 {
                format!("{nl}{nl}")
            } else {
                format!("{nl}{}{nl}", owner.quote_sep())
            }
        } else {
            String::new()
        };
        let next_body = lines[next_idx].body_byte;
        return Some(EditPlan {
            range: del_start..lines[next_idx].start,
            replacement: sep.clone(),
            selection: Selection::caret(del_start + sep.len() + next_body),
            expand_owner: None,
        });
    }

    if let Some(prev_i) = prev_nonblank {
        let mut del_start = lines[prev_i].end;
        // 紧邻上一行是列表项且无空行时直接删到上一行尾。
        if del_start > lines[owner_idx].start {
            del_start = lines[owner_idx].start;
        }
        return Some(EditPlan {
            range: del_start..lines[own_end].end,
            replacement: String::new(),
            selection: Selection::caret(del_start),
            expand_owner: None,
        });
    }

    // 引用内唯一列表项：保留引用前缀清空项内容。
    if qd > 0 {
        let q_prefix = owner.normalized_quote_prefix();
        return Some(EditPlan {
            range: lines[owner_idx].start..lines[own_end].end,
            replacement: q_prefix.clone(),
            selection: Selection::caret(lines[owner_idx].start + q_prefix.len()),
            expand_owner: None,
        });
    }
    None
}

/// 删除引用块（非列表）内的当前段落，保留其余引用段落；若为唯一段落则返回 `None` 由调用方删除整块。
pub(crate) fn plan_delete_quote_paragraph(
    text: &str,
    sel: Selection,
    nl: &str,
) -> Option<EditPlan> {
    let doc = ListDoc::parse_around(text, sel.range());
    let lines = &doc.lines;
    let idx = doc.line_at_offset(sel.range().start.min(text.len()));
    let cur = lines.get(idx)?;
    if cur.in_literal || cur.quote_depth == 0 || doc.owning_item(idx).is_some() {
        return None;
    }
    let qd = cur.quote_depth;
    let (q_first, q_end) = doc.quote_block_bounds(idx, qd);
    let is_same_para = |i: usize| -> bool {
        let l = &lines[i];
        !l.in_literal && !l.is_gap_for(qd) && !l.is_item() && l.quote_depth == qd
    };
    let (p_first, p_last) = if cur.is_quote_blank {
        (idx, idx)
    } else {
        let mut f = idx;
        while f > q_first && is_same_para(f - 1) {
            f -= 1;
        }
        let mut l = idx;
        while l + 1 < q_end && is_same_para(l + 1) {
            l += 1;
        }
        (f, l)
    };
    let prev_nonblank = (q_first..p_first)
        .rev()
        .find(|&i| !lines[i].is_gap_for(qd));
    let next_nonblank = (p_last + 1..q_end).find(|&i| !lines[i].is_gap_for(qd));
    if prev_nonblank.is_none() && next_nonblank.is_none() {
        return None;
    }
    let sep = format!("{nl}{}{nl}", cur.quote_sep());
    match (prev_nonblank, next_nonblank) {
        (Some(prev_i), Some(next_i)) => Some(EditPlan {
            range: lines[prev_i].end..lines[next_i].start,
            replacement: sep.clone(),
            selection: Selection::caret(lines[prev_i].end + sep.len() + lines[next_i].quote.len()),
            expand_owner: None,
        }),
        (Some(prev_i), None) => Some(EditPlan {
            range: lines[prev_i].end..lines[p_last].end,
            replacement: String::new(),
            selection: Selection::caret(lines[prev_i].end),
            expand_owner: None,
        }),
        (None, Some(next_i)) => {
            let start = lines[p_first].start;
            Some(EditPlan {
                range: start..lines[next_i].start,
                replacement: String::new(),
                selection: Selection::caret(start + lines[next_i].quote.len()),
                expand_owner: None,
            })
        }
        (None, None) => None,
    }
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
