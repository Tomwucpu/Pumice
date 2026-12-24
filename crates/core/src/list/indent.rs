//! 列表与引用的 `Tab` / `Shift+Tab` 缩进与反缩进规划器。
//!
//! - 保留 Typora 1.14.9 风格 `Tab`：单光标仅缩进当前项（原直接子列表留在原层成为兄弟），
//!   多行选区整体缩进子树，列表首项返回空编辑防止回退插空格误成代码块；
//! - `Shift+Tab` 抬升嵌套子树并重排有序编号；
//! - 修复一级列表项 `Shift+Tab`：空项委托可见空段退出，非空项自动补齐 `\n\n`（或引用 `>\n`）
//!   段落分隔、提升嵌套子项，并将下方剩余有序兄弟从 `1.` 重排。

use std::collections::BTreeMap;

use crate::document::Selection;
use crate::markdown::{OrderedListStyle, UnorderedListStyle};

use super::model::{
    DocLine, IndentOptions, IndentSize, ListDoc, ListEdit, ListItemKind, PrefixRewrite,
    adjust_indent_by_delta, apply_prefix_rewrites, compute_child_indent, format_ordered_marker,
    indent_columns_cm_from, parse_prefix,
};
use super::ops::{
    lift_and_renumber_split_tail, plan_empty_item_enter_edit, plan_empty_quote_enter_edit,
    split_tail_end_line,
};
use super::renumber::{collect_renumber_rewrites, pad_subtree_if_needed};

/// 列表缩进步长：等于该行标记的显示宽度（`- ` 为 2，`1. ` 为 3）。
pub fn indent_step(line: &str) -> usize {
    parse_prefix(line)
        .filter(|prefix| !prefix.marker.is_empty())
        .map_or(2, |prefix| prefix.marker.len().max(2))
}

/// 按给定缩进选项计算当前行反缩进时应移除的空格步长。
pub fn indent_step_with(line: &str, opts: IndentOptions) -> usize {
    match opts.size {
        IndentSize::Auto => indent_step(line),
        IndentSize::Tab => 2,
        _ => opts.size.effective_width(),
    }
}

/// Tab：在引用前缀之后插入缩进，返回插入位置与文本。
pub fn indent_line(line: &str, line_start: usize, step: usize) -> Option<(usize, String)> {
    let prefix = parse_prefix(line)?;
    if prefix.marker.is_empty() {
        return None;
    }
    Some((line_start + prefix.quote.len(), " ".repeat(step)))
}

/// Tab：按给定缩进选项在引用前缀之后插入制表符或空格缩进。
pub fn indent_line_with(
    line: &str,
    line_start: usize,
    opts: IndentOptions,
) -> Option<(usize, String)> {
    let prefix = parse_prefix(line)?;
    if prefix.marker.is_empty() {
        return None;
    }
    let inserted = if opts.size.is_tab() {
        "\t".to_owned()
    } else {
        let width = match opts.size {
            IndentSize::Auto => indent_step(line),
            _ => opts.size.effective_width(),
        };
        " ".repeat(width)
    };
    Some((line_start + prefix.quote.len(), inserted))
}

pub(crate) fn trim_indent_step(indent: &str, step: usize) -> usize {
    if indent.starts_with('\t') {
        1
    } else {
        indent
            .bytes()
            .take(step)
            .take_while(|b| *b == b' ')
            .count()
    }
}

/// Shift+Tab：删除引用前缀之后最多 `step` 个前导空白，返回删除起点与长度。
pub fn dedent_line(line: &str, line_start: usize, step: usize) -> Option<(usize, usize)> {
    let prefix = parse_prefix(line)?;
    if prefix.marker.is_empty() {
        return None;
    }
    let removed = trim_indent_step(&prefix.indent, step);
    (removed > 0).then_some((line_start + prefix.quote.len(), removed))
}

/// Shift+Tab：按给定缩进选项移除引用前缀之后的缩进（制表符删 1 字节，空格按步长移除）。
pub fn dedent_line_with(
    line: &str,
    line_start: usize,
    opts: IndentOptions,
) -> Option<(usize, usize)> {
    dedent_line(line, line_start, indent_step_with(line, opts))
}

/// 收集行区间 `[first..=last]` 内最外层的目标列表项索引（避免重复命中已涵盖的子项）。
fn collect_target_list_items(doc: &ListDoc<'_>, first: usize, last: usize) -> Vec<usize> {
    let mut targets = Vec::new();
    let mut covered_until: Option<usize> = None;
    for idx in first..=last {
        if let Some(end) = covered_until {
            if idx <= end {
                continue;
            }
            covered_until = None;
        }
        if !doc.lines[idx].in_literal && doc.lines[idx].is_item() {
            targets.push(idx);
            covered_until = Some(doc.subtree_end(idx));
        }
    }
    targets
}

/// 检测文本有效换行符（用于一级项 `Shift+Tab` 插入段落分隔）。
fn detect_nl(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// 规划文档级列表缩进（对齐 Typora 1.14.9 模块 `60` `moreIndent`）。
///
/// - 列表首项（无前驱兄弟）返回 `Some(空编辑)`，阻止调用方回退插入空格把首项变成代码块；
/// - 缩进宽度按 CommonMark 4 列制表位与 `parent.content_col <= cols <= parent.content_col + 3` 计算；
/// - 前驱子树末尾为同类子列表时合并并续接编号，为异类子列表时保留自身类型独立起号；
/// - 光标仅停在带子项的条目单行按 `Tab` 时，仅缩进当前项（及其非列表续行），原直接子列表留在原层级成为其兄弟；
/// - 框选包含子项时，被选中的子项连带其子树同步右移，保持父子关系；
/// - 外层后续有序兄弟自动顺延重排，若数字进位变宽同步补齐其子项缩进；
/// - 紧随列表的普通段落按 `Tab` 时缩进到上一列表项内容列成为子段落。
pub fn plan_list_indent(
    text: &str,
    sel: Selection,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
    _ul_style: UnorderedListStyle,
) -> Option<ListEdit> {
    let doc = ListDoc::parse(text);
    let lines = &doc.lines;
    if lines.is_empty() {
        return None;
    }
    let r = sel.range();
    let first = doc.line_at_offset(r.start);
    let mut last = doc.line_at_offset(r.end);
    if last > first && r.end == lines[last].start {
        last -= 1;
    }
    if lines[first].in_literal {
        return None;
    }

    let targets = collect_target_list_items(&doc, first, last);
    if targets.is_empty() {
        // 紧随列表之后的普通段落按 Tab：缩进至前驱列表项内容列，纳入子段落。
        let cur = &lines[first];
        if cur.is_blank || cur.is_quote_blank || cur.is_heading_or_rule || cur.in_literal {
            return None;
        }
        let qd = cur.quote_depth;
        let mut probe = first;
        let mut gap_seen = 0usize;
        let prev_item = loop {
            if probe == 0 {
                break None;
            }
            probe -= 1;
            let p = &lines[probe];
            if p.in_literal {
                break None;
            }
            if p.is_gap_for(qd) {
                gap_seen += 1;
                if gap_seen > 1 {
                    break None;
                }
                continue;
            }
            if p.quote_depth != qd {
                break None;
            }
            if p.is_item() {
                break Some(probe);
            }
            if p.indent_cols > 0 && doc.find_parent_item(probe).is_some() {
                break doc.find_parent_item(probe);
            }
            break None;
        }?;
        let p = &lines[prev_item];
        if cur.indent_cols >= p.content_col {
            return None;
        }
        let target_indent = if opts.size.is_tab() {
            compute_child_indent(p, opts).0
        } else {
            " ".repeat(p.content_col)
        };
        let mut rewrites = BTreeMap::new();
        for idx in first..=last {
            let l = &lines[idx];
            if l.is_blank || l.is_quote_blank || l.in_literal || l.quote_depth != qd {
                continue;
            }
            let old_prefix_len = l.quote.len() + l.indent_str.len();
            rewrites.insert(
                idx,
                PrefixRewrite {
                    old_prefix_len,
                    new_prefix: format!("{}{}", l.quote, target_indent),
                },
            );
        }
        return apply_prefix_rewrites(text, lines, sel, &rewrites);
    }

    let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
    let mut moved_any = false;
    let mut last_prev_sib: Option<(usize, String, usize, ListItemKind, char, Option<u64>)> = None;

    for &item_idx in &targets {
        let cur = &lines[item_idx];
        let qd = cur.quote_depth;
        let Some(prev_sib) = doc.find_prev_sibling(item_idx) else {
            continue;
        };
        let (target_indent, target_cols, next_ord_num, next_delim) =
            if let Some((prev_id, ref prev_ind, prev_cols, prev_kind, prev_delim, prev_num)) =
                last_prev_sib
                && prev_id == prev_sib
                && Some(prev_kind) == cur.kind
            {
                let num = if prev_kind == ListItemKind::Ordered {
                    match ol_style {
                        OrderedListStyle::Increment => prev_num.unwrap_or(1).saturating_add(1),
                        OrderedListStyle::FixedOne => 1,
                    }
                } else {
                    1
                };
                (prev_ind.clone(), prev_cols, num, prev_delim)
            } else if let Some((tail_ind, tail_cols, tail_kind, tail_delim, tail_last_num)) =
                doc.tail_direct_sublist(prev_sib)
                && Some(tail_kind) == cur.kind
            {
                let num = if tail_kind == ListItemKind::Ordered {
                    match ol_style {
                        OrderedListStyle::Increment => {
                            tail_last_num.unwrap_or(1).saturating_add(1)
                        }
                        OrderedListStyle::FixedOne => 1,
                    }
                } else {
                    1
                };
                (tail_ind, tail_cols, num, tail_delim)
            } else {
                let (ind, cols) = compute_child_indent(&lines[prev_sib], opts);
                (ind, cols, 1, cur.delimiter)
            };

        let delta_cols = target_cols.saturating_sub(cur.indent_cols);
        let added_tab_prefix = if opts.size.is_tab() && target_indent.contains('\t') {
            target_indent
                .strip_prefix(&cur.indent_str)
                .filter(|s| !s.is_empty())
                .or(Some("\t"))
        } else {
            None
        };
        let sub_end = doc.subtree_end(item_idx);

        let old_prefix_len = cur.quote.len() + cur.indent_str.len() + cur.marker.len();
        let new_marker = if cur.kind == Some(ListItemKind::Ordered) {
            format_ordered_marker(next_ord_num, next_delim, &cur.marker, opts)
        } else {
            cur.marker.clone()
        };
        let new_item_content_col = indent_columns_cm_from(target_cols, &new_marker);
        rewrites.insert(
            item_idx,
            PrefixRewrite {
                old_prefix_len,
                new_prefix: format!("{}{}{}", cur.quote, target_indent, new_marker),
            },
        );

        let mut k = item_idx + 1;
        let mut sibling_ord_num = next_ord_num.saturating_add(1);
        let mut can_continue_sibling_ord =
            cur.kind == Some(ListItemKind::Ordered) && ol_style == OrderedListStyle::Increment;

        while k <= sub_end {
            let child = &lines[k];
            if child.is_gap_for(qd) || child.in_literal {
                k += 1;
                continue;
            }
            if !child.is_item() {
                let shift_delta = (delta_cols as isize)
                    .max(new_item_content_col as isize - child.indent_cols as isize);
                let c_new_indent = adjust_indent_by_delta(
                    &child.indent_str,
                    child.indent_cols,
                    shift_delta,
                    added_tab_prefix,
                );
                rewrites.insert(
                    k,
                    PrefixRewrite {
                        old_prefix_len: child.quote.len() + child.indent_str.len(),
                        new_prefix: format!("{}{}", child.quote, c_new_indent),
                    },
                );
                k += 1;
                continue;
            }

            let c_end = doc.subtree_end(k);
            if k <= last {
                can_continue_sibling_ord = false;
                let shift_delta = (delta_cols as isize)
                    .max(new_item_content_col as isize - child.indent_cols as isize);
                for m in k..=c_end {
                    let desc = &lines[m];
                    if desc.is_gap_for(qd) || desc.in_literal {
                        continue;
                    }
                    let d_new_indent = adjust_indent_by_delta(
                        &desc.indent_str,
                        desc.indent_cols,
                        shift_delta,
                        added_tab_prefix,
                    );
                    rewrites.insert(
                        m,
                        PrefixRewrite {
                            old_prefix_len: desc.quote.len() + desc.indent_str.len(),
                            new_prefix: format!("{}{}", desc.quote, d_new_indent),
                        },
                    );
                }
            } else {
                let align_delta = target_cols as isize - child.indent_cols as isize;
                let renumber_child = can_continue_sibling_ord
                    && child.kind == Some(ListItemKind::Ordered)
                    && child.delimiter == next_delim;
                let child_new_marker = if renumber_child {
                    let m = format_ordered_marker(sibling_ord_num, next_delim, &child.marker, opts);
                    sibling_ord_num = sibling_ord_num.saturating_add(1);
                    Some(m)
                } else {
                    can_continue_sibling_ord = false;
                    None
                };

                let marker_to_use = child_new_marker
                    .as_deref()
                    .unwrap_or(child.marker.as_str());
                if align_delta != 0 || marker_to_use != child.marker {
                    let c_indent = if align_delta == 0 {
                        child.indent_str.clone()
                    } else {
                        target_indent.clone()
                    };
                    rewrites.insert(
                        k,
                        PrefixRewrite {
                            old_prefix_len: child.quote.len()
                                + child.indent_str.len()
                                + child.marker.len(),
                            new_prefix: format!("{}{}{}", child.quote, c_indent, marker_to_use),
                        },
                    );
                }
                let child_new_content_col =
                    indent_columns_cm_from(target_cols, marker_to_use);
                let min_desc_cols = lines[(k + 1)..=c_end]
                    .iter()
                    .filter(|l| !l.is_gap_for(qd) && !l.in_literal && l.quote_depth == qd)
                    .map(|l| l.indent_cols)
                    .min();
                let desc_delta = if let Some(min_d) = min_desc_cols {
                    let shifted_min = (min_d as isize + align_delta).max(0) as usize;
                    let extra_pad = child_new_content_col.saturating_sub(shifted_min) as isize;
                    align_delta + extra_pad
                } else {
                    align_delta
                };
                if desc_delta != 0 {
                    for m in (k + 1)..=c_end {
                        let desc = &lines[m];
                        if desc.is_gap_for(qd) || desc.in_literal || desc.quote_depth != qd {
                            continue;
                        }
                        let d_new_indent = adjust_indent_by_delta(
                            &desc.indent_str,
                            desc.indent_cols,
                            desc_delta,
                            None,
                        );
                        rewrites.insert(
                            m,
                            PrefixRewrite {
                                old_prefix_len: desc.quote.len() + desc.indent_str.len(),
                                new_prefix: format!("{}{}", desc.quote, d_new_indent),
                            },
                        );
                    }
                }
            }
            k = c_end + 1;
        }

        if cur.kind == Some(ListItemKind::Ordered) && ol_style == OrderedListStyle::Increment {
            let start_num = if lines[prev_sib].kind == Some(ListItemKind::Ordered)
                && lines[prev_sib].delimiter == cur.delimiter
            {
                lines[prev_sib].ordered_num.unwrap_or(1).saturating_add(1)
            } else {
                1
            };
            collect_renumber_rewrites(
                &doc,
                sub_end + 1,
                qd,
                cur.indent_cols,
                cur.delimiter,
                start_num,
                opts,
                ol_style,
                &targets,
                &mut rewrites,
            );
        }

        last_prev_sib = Some((
            item_idx,
            target_indent,
            target_cols,
            cur.kind.unwrap(),
            next_delim,
            Some(next_ord_num),
        ));
        moved_any = true;
    }

    if !moved_any {
        return Some(ListEdit {
            range: sel.head..sel.head,
            replacement: String::new(),
            selection: sel,
        });
    }

    apply_prefix_rewrites(text, lines, sel, &rewrites)
}

/// 定位一级列表项自身非列表续行的末行索引（停在首个嵌套子列表项或更浅行之前）。
fn own_continuation_end(doc: &ListDoc<'_>, item_idx: usize) -> usize {
    let cur = &doc.lines[item_idx];
    let qd = cur.quote_depth;
    let sub_end = doc.subtree_end(item_idx);
    let mut last_own = item_idx;
    let mut i = item_idx + 1;
    while i <= sub_end {
        let l = &doc.lines[i];
        if l.is_gap_for(qd) {
            let mut j = i;
            while j <= sub_end && doc.lines[j].is_gap_for(qd) {
                j += 1;
            }
            if j <= sub_end && !doc.lines[j].is_item() {
                last_own = j;
                i = j + 1;
                continue;
            }
            break;
        }
        if !l.is_item() {
            last_own = i;
            i += 1;
        } else {
            break;
        }
    }
    last_own
}

/// 将单个非空一级列表项（及其非列表续行）脱离为独立普通段落，
/// 自动补齐前后 `\n\n`（或引用层 `\n>\n`）分隔、提升下方嵌套子项并重排剩余有序兄弟。
fn outdent_single_level1_nonempty_item(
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
    let own_end = own_continuation_end(doc, item_idx);

    let (quote_first, quote_end) = doc.quote_block_bounds(item_idx, qd);
    let prev_nonblank = (quote_first..item_idx).rev().find(|&i| !lines[i].is_gap_for(qd));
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

    let range_start = if need_sep_before {
        lines[prev_nonblank.unwrap()].end
    } else {
        cur.start
    };

    // 若下方存在嵌套子项或有序列表，连带尾部一起纳入单次原子编辑以同步提升子项并从 1. 重排。
    let tail_end_line = next_nonblank.and_then(|n| split_tail_end_line(doc, n, qd));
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

/// 规划文档级列表反缩进（对齐 Typora 1.14.9 模块 `60` `lessIndent`，并修复一级项退出分隔）。
///
/// - 嵌套列表项连带自有子树左移至父项层级；原排在其后的同级兄弟自然成为子项并从 `1.` 起重排有序编号；
/// - 一级空列表项直接退出为可见空段（文末/块前/中段/引用内全对称）；
/// - 一级非空列表项剥离标记（含任务框）并补齐 `\n\n`（或 `>\n`）段落分隔，同步提升子项并从 `1.` 重排下方有序列表；
/// - 纯引用行剥离最内层一层 `>` 前缀（单行空引用同步维护可见空段不变量）；
/// - 普通段落/标题带前导 `\t` 或 1–2 空格时剥离一层。
pub fn plan_list_outdent(
    text: &str,
    sel: Selection,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
) -> Option<ListEdit> {
    let doc = ListDoc::parse(text);
    let lines = &doc.lines;
    if lines.is_empty() {
        return None;
    }
    let r = sel.range();
    let first = doc.line_at_offset(r.start);
    let mut last = doc.line_at_offset(r.end);
    if last > first && r.end == lines[last].start {
        last -= 1;
    }
    if lines[first].in_literal {
        return None;
    }

    let nl = detect_nl(text);
    let targets = collect_target_list_items(&doc, first, last);
    if !targets.is_empty() {
        // 单项一级列表反缩进：走精确的可见空段 / 独立段落拆段路径。
        if targets.len() == 1 && doc.find_parent_item(targets[0]).is_none() {
            let item_idx = targets[0];
            if first == last && lines[item_idx].is_empty_item(text) {
                return plan_empty_item_enter_edit(text, sel, opts, ol_style, nl);
            }
            return Some(outdent_single_level1_nonempty_item(
                &doc, item_idx, sel, opts, ol_style, nl,
            ));
        }

        // 多项全部为一级列表项时，按取消列表规则逐项拆为独立段落（补 `\n\n` 分隔并重排剩余有序兄弟）。
        if targets.iter().all(|&t| doc.find_parent_item(t).is_none()) {
            let kind = lines[targets[0]].kind.unwrap_or(ListItemKind::Unordered);
            if let Some(plan) = super::ops::plan_cancel_selected_level1_items(
                &doc, &targets, sel, kind, opts, ol_style, nl,
            ) {
                return Some(plan);
            }
        }

        let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
        for &item_idx in &targets {
            let cur = &lines[item_idx];
            let qd = cur.quote_depth;
            let sub_end = doc.subtree_end(item_idx);
            if let Some(parent_idx) = doc.find_parent_item(item_idx) {
                let parent = &lines[parent_idx];
                let delta_cols = cur.indent_cols.saturating_sub(parent.indent_cols);
                let new_num = if cur.kind == Some(ListItemKind::Ordered)
                    && ol_style == OrderedListStyle::Increment
                {
                    if parent.kind == Some(ListItemKind::Ordered)
                        && parent.delimiter == cur.delimiter
                    {
                        parent.ordered_num.unwrap_or(1).saturating_add(1)
                    } else {
                        1
                    }
                } else {
                    cur.ordered_num.unwrap_or(1)
                };
                let old_prefix_len = cur.quote.len() + cur.indent_str.len() + cur.marker.len();
                let new_marker = if cur.kind == Some(ListItemKind::Ordered) {
                    format_ordered_marker(new_num, cur.delimiter, &cur.marker, opts)
                } else {
                    cur.marker.clone()
                };
                let new_cur_content_col =
                    indent_columns_cm_from(parent.indent_cols, &new_marker);
                rewrites.insert(
                    item_idx,
                    PrefixRewrite {
                        old_prefix_len,
                        new_prefix: format!("{}{}{}", cur.quote, parent.indent_str, new_marker),
                    },
                );

                let min_own_child = lines[(item_idx + 1)..=sub_end]
                    .iter()
                    .filter(|l| !l.is_gap_for(qd) && !l.in_literal && l.quote_depth == qd)
                    .map(|l| l.indent_cols)
                    .min();
                let own_shift = match min_own_child {
                    Some(min_c) => delta_cols.min(min_c.saturating_sub(new_cur_content_col)),
                    None => delta_cols,
                };
                for k in (item_idx + 1)..=sub_end {
                    let child = &lines[k];
                    if child.is_gap_for(qd) || child.in_literal {
                        continue;
                    }
                    let c_new_indent = adjust_indent_by_delta(
                        &child.indent_str,
                        child.indent_cols,
                        -(own_shift as isize),
                        None,
                    );
                    if c_new_indent != child.indent_str {
                        rewrites.insert(
                            k,
                            PrefixRewrite {
                                old_prefix_len: child.quote.len() + child.indent_str.len(),
                                new_prefix: format!("{}{}", child.quote, c_new_indent),
                            },
                        );
                    }
                }

                // 原排在 cur 之后的同级兄弟自然成为 cur 的子列表（遇可见空段断开），有序列表从 1. 重排。
                let trailing_pad = new_cur_content_col.saturating_sub(cur.indent_cols);
                let mut child_num = 1u64;
                let mut j = sub_end + 1;
                let mut gap_run = 0usize;
                while j < lines.len() {
                    let sib = &lines[j];
                    if sib.in_literal {
                        break;
                    }
                    if sib.is_gap_for(qd) {
                        gap_run += 1;
                        if gap_run >= 3 {
                            break;
                        }
                        j += 1;
                        continue;
                    }
                    gap_run = 0;
                    if sib.quote_depth != qd || sib.indent_cols < cur.indent_cols {
                        break;
                    }
                    if sib.indent_cols > cur.indent_cols {
                        if trailing_pad > 0 {
                            let padded = format!("{}{}", " ".repeat(trailing_pad), sib.indent_str);
                            rewrites.insert(
                                j,
                                PrefixRewrite {
                                    old_prefix_len: sib.quote.len() + sib.indent_str.len(),
                                    new_prefix: format!("{}{}", sib.quote, padded),
                                },
                            );
                        }
                        j += 1;
                        continue;
                    }
                    if targets.contains(&j) {
                        break;
                    }
                    if ol_style == OrderedListStyle::Increment
                        && sib.kind == Some(ListItemKind::Ordered)
                    {
                        let s_old_len = sib.quote.len() + sib.indent_str.len() + sib.marker.len();
                        let s_new_marker =
                            format_ordered_marker(child_num, sib.delimiter, &sib.marker, opts);
                        let s_new_indent = if trailing_pad > 0 {
                            format!("{}{}", " ".repeat(trailing_pad), sib.indent_str)
                        } else {
                            sib.indent_str.clone()
                        };
                        let s_new_content_col = indent_columns_cm_from(
                            sib.indent_cols + trailing_pad,
                            &s_new_marker,
                        );
                        if s_new_marker != sib.marker || trailing_pad > 0 {
                            rewrites.insert(
                                j,
                                PrefixRewrite {
                                    old_prefix_len: s_old_len,
                                    new_prefix: format!(
                                        "{}{}{}",
                                        sib.quote, s_new_indent, s_new_marker
                                    ),
                                },
                            );
                        }
                        if s_new_content_col > sib.content_col + trailing_pad {
                            pad_subtree_if_needed(&doc, j, s_new_content_col, &mut rewrites);
                        }
                        child_num = child_num.saturating_add(1);
                    } else if trailing_pad > 0 {
                        let padded = format!("{}{}", " ".repeat(trailing_pad), sib.indent_str);
                        rewrites.insert(
                            j,
                            PrefixRewrite {
                                old_prefix_len: sib.quote.len() + sib.indent_str.len(),
                                new_prefix: format!("{}{}", sib.quote, padded),
                            },
                        );
                    }
                    j += 1;
                }

                // 若父级同为有序列表，顺延重排父级后续兄弟（松散列表感知，含 9. → 10. 子项保护）。
                if ol_style == OrderedListStyle::Increment
                    && cur.kind == Some(ListItemKind::Ordered)
                    && parent.kind == Some(ListItemKind::Ordered)
                    && parent.delimiter == cur.delimiter
                {
                    collect_renumber_rewrites(
                        &doc,
                        j,
                        parent.quote_depth,
                        parent.indent_cols,
                        cur.delimiter,
                        new_num.saturating_add(1),
                        opts,
                        ol_style,
                        &[],
                        &mut rewrites,
                    );
                }
            } else {
                // 混合嵌套与顶层多选兜底：剥离标记与任务框，子项同步左移并重排后续有序项。
                let old_prefix_len = cur.body_byte;
                rewrites.insert(
                    item_idx,
                    PrefixRewrite {
                        old_prefix_len,
                        new_prefix: cur.quote.clone(),
                    },
                );
                let shift_cols = cur.content_col.saturating_sub(cur.indent_cols);
                for k in (item_idx + 1)..=sub_end {
                    let child = &lines[k];
                    if child.is_gap_for(qd) || child.in_literal {
                        continue;
                    }
                    let c_new_indent = adjust_indent_by_delta(
                        &child.indent_str,
                        child.indent_cols,
                        -(shift_cols as isize),
                        None,
                    );
                    if c_new_indent != child.indent_str {
                        rewrites.insert(
                            k,
                            PrefixRewrite {
                                old_prefix_len: child.quote.len() + child.indent_str.len(),
                                new_prefix: format!("{}{}", child.quote, c_new_indent),
                            },
                        );
                    }
                }
                if cur.kind == Some(ListItemKind::Ordered) && ol_style == OrderedListStyle::Increment
                {
                    collect_renumber_rewrites(
                        &doc,
                        sub_end + 1,
                        qd,
                        cur.indent_cols,
                        cur.delimiter,
                        1,
                        opts,
                        ol_style,
                        &targets,
                        &mut rewrites,
                    );
                }
            }
        }
        return apply_prefix_rewrites(text, lines, sel, &rewrites);
    }

    // 引用行反缩进：单行空引用走可见空段退出，非空引用剥离最内层一层 `>` 前缀。
    if first == last && !lines[first].in_literal && lines[first].is_quote_blank {
        return plan_empty_quote_enter_edit(text, sel, nl);
    }

    let mut rewrites = BTreeMap::new();
    let any_quoted = (first..=last).any(|i| !lines[i].in_literal && !lines[i].quote.is_empty());
    if any_quoted {
        for idx in first..=last {
            let l = &lines[idx];
            if l.in_literal || l.quote.is_empty() {
                continue;
            }
            let orig = &text[l.start..l.end];
            if let Some(gt_rel) = orig[..l.quote.len()].rfind('>') {
                let mut strip_end = gt_rel + 1;
                if strip_end < l.quote.len() {
                    let ws = orig[strip_end..l.quote.len()]
                        .bytes()
                        .take_while(|b| matches!(b, b' ' | b'\t'))
                        .count();
                    strip_end += ws;
                }
                rewrites.insert(
                    idx,
                    PrefixRewrite {
                        old_prefix_len: strip_end,
                        new_prefix: orig[..gt_rel].to_owned(),
                    },
                );
            }
        }
        return apply_prefix_rewrites(text, lines, sel, &rewrites);
    }

    // 普通段落/标题前导空白反缩进（剥离 1 个 `\t` 或至多 2 个空格）。
    for idx in first..=last {
        let l = &lines[idx];
        if l.in_literal || l.is_blank {
            continue;
        }
        let orig = &text[l.start..l.end];
        let removed = if orig.starts_with('\t') {
            1
        } else {
            orig.bytes().take(2).take_while(|&b| b == b' ').count()
        };
        if removed > 0 {
            rewrites.insert(
                idx,
                PrefixRewrite {
                    old_prefix_len: removed,
                    new_prefix: String::new(),
                },
            );
        }
    }
    apply_prefix_rewrites(text, lines, sel, &rewrites)
}
