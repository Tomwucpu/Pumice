//! 松散列表感知的有序列表编号重排引擎。
//!
//! 统一支持：
//! - 跨 1~2 行隐藏分隔空行（及引用内隐藏 `>` 分隔行）重排松散列表；
//! - 遇到可见空段（3 行及以上连续空行/引用分隔行）自动截断，避免越界改写独立列表；
//! - 编号位数进位变宽（如 `9.` → `10.`）时自动补齐其子树缩进，防止子项脱离父级。

use std::collections::BTreeMap;

use crate::markdown::OrderedListStyle;

use super::model::{
    DocLine, IndentOptions, LinePrefix, ListDoc, ListItemKind, PrefixRewrite, Span,
    format_ordered_marker, indent_columns_cm, indent_columns_cm_from, parse_prefix,
};

/// 判断有序列表项 `cand` 是否与参考层级 `(quote_depth, indent_cols, delimiter)` 同级同款。
#[inline]
fn is_same_ordered_level(
    cand: &DocLine,
    quote_depth: usize,
    indent_cols: usize,
    delimiter: char,
) -> bool {
    !cand.in_literal
        && cand.kind == Some(ListItemKind::Ordered)
        && cand.quote_depth == quote_depth
        && cand.indent_cols == indent_cols
        && cand.delimiter == delimiter
}

/// 判断非空行是否属于当前有序层级的嵌套子树（同引用层且缩进严格更深）。
#[inline]
fn is_subtree_under_level(cand: &DocLine, quote_depth: usize, indent_cols: usize) -> bool {
    !cand.in_literal
        && !cand.is_blank
        && !cand.is_quote_blank
        && cand.quote_depth == quote_depth
        && cand.indent_cols > indent_cols
}

/// 当有序列表项因编号进位（如 `9. → 10.`）导致正文列右移时，
/// 检查其子树最小缩进列；若小于新的 `new_content_col`，按差值补齐整棵子树缩进，防止子项脱离父级。
pub(crate) fn pad_subtree_if_needed(
    doc: &ListDoc<'_>,
    item_idx: usize,
    new_content_col: usize,
    rewrites: &mut BTreeMap<usize, PrefixRewrite>,
) {
    let sub_end = doc.subtree_end(item_idx);
    if sub_end <= item_idx {
        return;
    }
    let parent = &doc.lines[item_idx];
    let qd = parent.quote_depth;
    let min_child_cols = doc.lines[(item_idx + 1)..=sub_end]
        .iter()
        .filter(|l| !l.is_gap_for(qd) && !l.in_literal && l.quote_depth == qd)
        .map(|l| l.indent_cols)
        .min();
    let Some(min_cols) = min_child_cols else {
        return;
    };
    if min_cols >= new_content_col {
        return;
    }
    let pad = new_content_col - min_cols;
    let pad_str = " ".repeat(pad);
    for k in (item_idx + 1)..=sub_end {
        let child = &doc.lines[k];
        if child.is_gap_for(qd) || child.in_literal || child.quote_depth != qd {
            continue;
        }
        if let Some(existing) = rewrites.get_mut(&k) {
            let q_len = child.quote.len();
            if existing.new_prefix.len() >= q_len {
                existing.new_prefix.insert_str(q_len, &pad_str);
            }
        } else {
            rewrites.insert(
                k,
                PrefixRewrite {
                    old_prefix_len: child.quote.len(),
                    new_prefix: format!("{}{}", child.quote, pad_str),
                },
            );
        }
    }
}

/// 将行区间 `first_line..=last_line` 内与参考层级同级的有序列表项从 `start_number` 起重排，
/// 同步补偿编号进位变宽带来的子树缩进。
fn renumber_span_in_doc(
    doc: &ListDoc<'_>,
    first_line: usize,
    last_line: usize,
    quote_depth: usize,
    indent_cols: usize,
    delimiter: char,
    start_number: u64,
    opts: Option<IndentOptions>,
) -> Option<(Span, String)> {
    let lines = &doc.lines;
    if first_line > last_line || last_line >= lines.len() {
        return None;
    }
    let start = lines[first_line].start;
    let end = lines[last_line].raw_end;
    let mut rebuilt = String::with_capacity(end - start + 16);
    let mut number = start_number;
    let mut changed = false;
    let mut active_subtree_pad = 0usize;

    for idx in first_line..=last_line {
        if idx > first_line {
            rebuilt.push('\n');
        }
        let line = &lines[idx];
        let raw_line = &doc.text[line.start..line.raw_end];
        if !is_same_ordered_level(line, quote_depth, indent_cols, delimiter) {
            if active_subtree_pad > 0
                && !line.is_gap_for(quote_depth)
                && !line.in_literal
                && line.quote_depth == quote_depth
            {
                let q_len = line.quote.len();
                rebuilt.push_str(&raw_line[..q_len]);
                for _ in 0..active_subtree_pad {
                    rebuilt.push(' ');
                }
                rebuilt.push_str(&raw_line[q_len..]);
                changed = true;
            } else {
                rebuilt.push_str(raw_line);
            }
            continue;
        }

        active_subtree_pad = 0;
        let current = line.ordered_num.unwrap_or(1);
        let new_marker = if let Some(indent_opts) = opts {
            format_ordered_marker(number, delimiter, &line.marker, indent_opts)
        } else {
            let digits = line.marker.trim_end().len().saturating_sub(1);
            format!("{number}{}", &line.marker[digits..])
        };
        if current != number || new_marker != line.marker {
            changed = true;
        }
        let prefix_start = line.quote.len() + line.indent_str.len();
        let old_marker_end = prefix_start + line.marker.len();
        rebuilt.push_str(&raw_line[..prefix_start]);
        rebuilt.push_str(&new_marker);
        rebuilt.push_str(&raw_line[old_marker_end..]);

        let new_content_col = indent_columns_cm_from(indent_cols, &new_marker);
        if new_content_col > line.content_col {
            // 前瞻当前项子树最小缩进列，若不足新正文列则按差值补齐。
            let sub_end = doc.subtree_end(idx).min(last_line);
            let min_child = lines[(idx + 1)..=sub_end]
                .iter()
                .filter(|l| !l.is_gap_for(quote_depth) && !l.in_literal && l.quote_depth == quote_depth)
                .map(|l| l.indent_cols)
                .min();
            if let Some(min_c) = min_child
                && min_c < new_content_col
            {
                active_subtree_pad = new_content_col - min_c;
            }
        }
        number = number.saturating_add(1);
    }

    changed.then_some((start..end, rebuilt))
}

/// 扫描从 `start_idx` 向后延续的同级有序列表末行索引（松散列表感知，遇可见空段断开）。
fn scan_ordered_tail_end(
    doc: &ListDoc<'_>,
    start_idx: usize,
    quote_depth: usize,
    indent_cols: usize,
    delimiter: char,
) -> Option<usize> {
    let lines = &doc.lines;
    if start_idx >= lines.len() {
        return None;
    }
    let mut scan = start_idx;
    let mut gap_run = 0usize;
    let mut last_valid: Option<usize> = None;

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
        if is_same_ordered_level(cur, quote_depth, indent_cols, delimiter)
            || is_subtree_under_level(cur, quote_depth, indent_cols)
        {
            gap_run = 0;
            last_valid = Some(scan);
            scan += 1;
        } else {
            break;
        }
    }
    last_valid
}

/// 在 `rewrites` 中追加从 `start_idx` 开始的同级有序列表重排改写（支持 `Increment` / `FixedOne`）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_renumber_rewrites(
    doc: &ListDoc<'_>,
    start_idx: usize,
    quote_depth: usize,
    indent_cols: usize,
    delimiter: char,
    start_num: u64,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
    skip_indices: &[usize],
    rewrites: &mut BTreeMap<usize, PrefixRewrite>,
) {
    if ol_style != OrderedListStyle::Increment {
        return;
    }
    let lines = &doc.lines;
    let mut next_n = start_num;
    let mut j = start_idx;
    let mut gap_run = 0usize;

    while j < lines.len() {
        let sib = &lines[j];
        if sib.in_literal {
            break;
        }
        if sib.is_gap_for(quote_depth) {
            gap_run += 1;
            if gap_run >= 3 {
                break;
            }
            j += 1;
            continue;
        }
        gap_run = 0;
        if sib.quote_depth != quote_depth || sib.indent_cols < indent_cols {
            break;
        }
        if sib.indent_cols > indent_cols {
            j += 1;
            continue;
        }
        if sib.kind != Some(ListItemKind::Ordered) || sib.delimiter != delimiter {
            break;
        }
        if skip_indices.contains(&j) {
            j = doc.subtree_end(j) + 1;
            continue;
        }
        let s_old_len = sib.quote.len() + sib.indent_str.len() + sib.marker.len();
        let s_new_marker = format_ordered_marker(next_n, sib.delimiter, &sib.marker, opts);
        if s_new_marker != sib.marker {
            let s_new_content_col = indent_columns_cm_from(sib.indent_cols, &s_new_marker);
            rewrites.insert(
                j,
                PrefixRewrite {
                    old_prefix_len: s_old_len,
                    new_prefix: format!("{}{}{}", sib.quote, sib.indent_str, s_new_marker),
                },
            );
            if s_new_content_col > sib.content_col {
                pad_subtree_if_needed(doc, j, s_new_content_col, rewrites);
            }
        }
        next_n = next_n.saturating_add(1);
        j += 1;
    }
}

/// 从 `line_end` 之后的下一行起重排同级有序列表（松散列表感知），首项编号为 `start_number`。
pub fn renumber_following(
    text: &str,
    line_end: usize,
    first: &LinePrefix,
    start_number: u64,
) -> Option<(Span, String)> {
    if !first.ordered {
        return None;
    }
    let doc = ListDoc::parse(text);
    let cur_line = doc.line_at_offset(line_end.min(text.len()));
    let next_line = cur_line + 1;
    if next_line >= doc.lines.len() {
        return None;
    }
    let quote_depth = first.quote_depth();
    let indent_cols = indent_columns_cm(&first.indent);

    // 跳过紧随当前行的 1~2 行隐藏松散分隔空行，定位首个非空后继行。
    let mut first_target = next_line;
    let mut gap_run = 0usize;
    while first_target < doc.lines.len() && doc.lines[first_target].is_gap_for(quote_depth) {
        gap_run += 1;
        if gap_run >= 3 {
            return None;
        }
        first_target += 1;
    }
    if first_target >= doc.lines.len() {
        return None;
    }
    let head = &doc.lines[first_target];
    if !is_same_ordered_level(head, quote_depth, indent_cols, first.delimiter)
        && !is_subtree_under_level(head, quote_depth, indent_cols)
    {
        return None;
    }
    let last_line = scan_ordered_tail_end(doc_ref(&doc), first_target, quote_depth, indent_cols, first.delimiter)?;
    renumber_span_in_doc(
        &doc,
        first_target,
        last_line,
        quote_depth,
        indent_cols,
        first.delimiter,
        start_number,
        None,
    )
}

#[inline]
fn doc_ref<'a>(doc: &'a ListDoc<'a>) -> &'a ListDoc<'a> {
    doc
}

/// 把 `caret` 所在的同级有序列表项重新编号，返回被替换的整段区间与新文本。
///
/// 支持松散列表（跨 1~2 行隐藏分隔空行），在可见空段（`\n\n\n\n`）或不同层级/块处停止。
pub fn renumber(text: &str, caret: usize) -> Option<(Span, String)> {
    let doc = ListDoc::parse(text);
    let line_idx = doc.line_at_offset(caret.min(text.len()));
    let line_str = &text[doc.lines[line_idx].start..doc.lines[line_idx].end];
    let first = parse_prefix(line_str)?;
    if !first.ordered {
        return None;
    }
    let quote_depth = first.quote_depth();
    let indent_cols = indent_columns_cm(&first.indent);

    // 向上回溯同级有序兄弟起点（跨子树与 1~2 行隐藏分隔行，遇可见空段停止）。
    let mut first_line = line_idx;
    let mut scan = line_idx;
    let mut gap_run = 0usize;
    while scan > 0 {
        scan -= 1;
        let prev = &doc.lines[scan];
        if prev.in_literal {
            break;
        }
        if prev.is_gap_for(quote_depth) {
            gap_run += 1;
            if gap_run >= 3 {
                break;
            }
            continue;
        }
        gap_run = 0;
        if is_same_ordered_level(prev, quote_depth, indent_cols, first.delimiter) {
            first_line = scan;
            continue;
        }
        if is_subtree_under_level(prev, quote_depth, indent_cols) {
            continue;
        }
        break;
    }

    let last_line = scan_ordered_tail_end(&doc, line_idx, quote_depth, indent_cols, first.delimiter)?;
    let start_number = doc.lines[first_line].ordered_num?;
    renumber_span_in_doc(
        &doc,
        first_line,
        last_line,
        quote_depth,
        indent_cols,
        first.delimiter,
        start_number,
        None,
    )
}
