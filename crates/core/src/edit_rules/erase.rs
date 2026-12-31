//! 退格与前向删除：成对定界符消除、字素边界剥离与块首标记退回。

use unicode_segmentation::UnicodeSegmentation;

use super::{
    EditOptions, EditPlan, apply_renumber_tail, count_blank_lines_after, count_blank_lines_before,
    edit, effective_newline, replace,
};
use super::wrapped_block::{
    plan_delete_wrapped_block, plan_erase_adjacent_wrapped_block, plan_inside_wrapped_block_erase,
    plan_wrapped_block_selection_edit, wrapped_block_at, wrapped_block_at_line_edge,
};
use crate::list::ops::{
    plan_collapse_empty_paragraph_between_lists, plan_continuation_backspace,
    plan_convert_item_to_prev_subparagraph, plan_delete_prev_empty_sibling, plan_empty_item_delete,
    plan_empty_quote_enter, plan_forward_delete_into_list_item,
    plan_lazy_continuation_empty_erase, plan_quote_unwrap_paragraph,
    plan_selection_erase as list_plan_selection_erase, plan_upstream_item,
};
use crate::list::{
    ListDoc, ListItemPosition, classify_list_item_position, is_pure_quote_blank_line,
    quote_depth_of,
};
use crate::{
    BlockKind, Markdown, OrderedListStyle, Selection, dedent_line_with, parse_prefix,
    word_boundary_in_str,
};

/// 公开入口：结构感知非空选区删除（兼顾可选覆写文本 `insert_text`，供 Backspace / Delete / Cut / 键入覆写统一调用）。
pub fn plan_selection_erase(
    text: &str,
    sel: Selection,
    md: &Markdown,
    opts: EditOptions,
    insert_text: &str,
) -> Option<EditPlan> {
    if let Some(plan) =
        crate::table::plan_cross_table_selection_edit(text, sel, md, opts.inline_math, insert_text)
    {
        return Some(plan);
    }
    if let Some(plan) = plan_wrapped_block_selection_edit(text, sel, md, &opts, insert_text) {
        return Some(plan);
    }
    list_plan_selection_erase(text, sel, md, opts, insert_text)
}

pub fn plan_erase(text: &str, sel: Selection, md: &Markdown, forward: bool) -> Option<EditPlan> {
    plan_erase_with(
        text,
        sel,
        md,
        forward,
        EditOptions {
            auto_pair_brackets: true,
            auto_pair_markdown: true,
            inline_math: true,
            ..EditOptions::default()
        },
    )
}

/// 按给定编辑选项规划退格/前向删除（成对符号消除受括号/Markdown/行内公式开关控制）。
pub fn plan_erase_with(
    text: &str,
    sel: Selection,
    md: &Markdown,
    forward: bool,
    opts: EditOptions,
) -> Option<EditPlan> {
    let r = sel.range();
    let at = r.start;
    if !r.is_empty() {
        if let Some(plan) = plan_selection_erase(text, sel, md, opts, "") {
            return Some(plan);
        }
        return Some(replace(r, ""));
    }
    let nl = effective_newline(text, opts.default_line_ending);
    let wrapped = wrapped_block_at(text, md, at);
    if let Some(plan) = wrapped
        .as_ref()
        .and_then(|block| plan_inside_wrapped_block_erase(text, at, md, block, forward, nl))
    {
        return Some(plan);
    }
    let in_verbatim = wrapped.is_some_and(|block| block.is_verbatim())
        || md.code_block_at(at).is_some_and(|block| !block.fenced);
    let on_rule = !in_verbatim
        && md
            .blocks
            .iter()
            .any(|b| b.kind == BlockKind::Rule && b.range.start <= at && at < b.range.end);
    let before = &text[..at];
    let after = &text[at..];
    // 解析器可能未将空定界符视为公式，仍需从中间一次移除整对。
    if !in_verbatim && let Some(range) = empty_display_math_pair(before, after) {
        return Some(replace(range, ""));
    }
    if !forward {
        // 代码块内部与水平分割线（如 `* * * *` / `***` / `___`）禁用 Markdown 成对符号自动消除，
        // 避免退格一次吞掉两个字符（编辑态 `****` 已被守护掩码，不是 Rule，仍正常成对消除）。
        if !in_verbatim && !on_rule && opts.effective_auto_pair_markdown() {
            for (left, right) in [
                ("**", "**"),
                ("~~", "~~"),
                ("==", "=="),
                ("`", "`"),
                ("*", "*"),
                ("_", "_"),
                ("^", "^"),
                ("~", "~"),
            ] {
                if before.ends_with(left) && after.starts_with(right) {
                    return Some(replace(at - left.len()..at + right.len(), ""));
                }
            }
            if opts.inline_math && before.ends_with('$') && after.starts_with('$') {
                return Some(replace(at - 1..at + 1, ""));
            }
        }
        if opts.auto_pair_brackets {
            for (left, right) in [
                ("(", ")"),
                ("[", "]"),
                ("{", "}"),
                ("\"", "\""),
                ("'", "'"),
                ("（", "）"),
                ("【", "】"),
                ("「", "」"),
                ("《", "》"),
                ("“", "”"),
                ("‘", "’"),
            ] {
                if before.ends_with(left) && after.starts_with(right) {
                    return Some(replace(at - left.len()..at + right.len(), ""));
                }
            }
        }
    }
    // 贴近折叠态 Emoji 边界时将其视为整体字素删除。
    if let Some(emoji) = md.emojis.iter().find(|e| {
        if forward {
            e.range.start == at
        } else {
            e.range.end == at
        }
    }) {
        return Some(replace(emoji.range.clone(), ""));
    }
    // 折叠边缘先删除内容中的一个完整字素，保留两端标记；
    // 若外层包含嵌套行内样式（如 `***abc***`），向内钻取到共享同侧边缘的真实正文容器。
    let boundary = md
        .inline_spans
        .iter()
        .filter(|s| {
            if forward {
                s.owner.start == at
            } else {
                s.owner.end == at
            }
        })
        .min_by_key(|s| s.owner.len());
    if let Some(outer) = boundary {
        let mut inner = outer;
        while let Some(nested) = md
            .inline_spans
            .iter()
            .filter(|s| {
                s.owner.start >= inner.content.start
                    && s.owner.end <= inner.content.end
                    && if forward {
                        s.owner.start == inner.content.start
                    } else {
                        s.owner.end == inner.content.end
                    }
            })
            .min_by_key(|s| s.owner.len())
        {
            inner = nested;
        }
        let content = &text[inner.content.clone()];
        let g = if forward {
            content.graphemes(true).next()
        } else {
            content.graphemes(true).next_back()
        };
        let n = g.map_or(0, str::len);
        if n == content.len() {
            let remove = if outer.content == inner.owner
                || (outer.content.start == inner.owner.start
                    && outer.content.end == inner.owner.end)
            {
                outer.owner.clone()
            } else {
                inner.owner.clone()
            };
            return Some(replace(remove, ""));
        }
        let erased = if forward {
            inner.content.start..inner.content.start + n
        } else {
            inner.content.end - n..inner.content.end
        };
        let mut p = edit(erased, "", if forward { at } else { at - n });
        p.expand_owner = Some(outer.owner.start..outer.owner.end - n);
        return Some(p);
    }
    if forward {
        if !in_verbatim {
            // 0. 跨两列表间的唯一可见空段前向删除：收拢合并为同一列表并顺延重排有序编号。
            if let Some(plan) =
                plan_collapse_empty_paragraph_between_lists(text, sel, true, opts.clone())
            {
                return Some(plan);
            }
            let start = before.rfind('\n').map_or(0, |i| i + 1);
            let line_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
            let line = text[start..line_raw_end].trim_end_matches('\r');
            let line_end = start + line.len();
            let after_nl = if after.starts_with("\r\n") {
                "\r\n"
            } else if after.starts_with('\n') {
                "\n"
            } else {
                ""
            };
            // 0.5 空列表/任务项按 `Delete`（对标 Typora `k()`）：删除当前空项自身并跳至下一块正文起点。
            if let Some(p) = parse_prefix(line)
                && !p.marker.is_empty()
                && p.is_empty_item(line)
                && at >= start + p.body_start()
                && at <= line_end
                && let Some(plan) = plan_empty_item_delete(
                    text,
                    sel,
                    opts.clone(),
                    effective_newline(text, opts.default_line_ending),
                )
            {
                return Some(plan);
            }
            // 1. 空段前向删除：在线性 k-1 模型下按单换行精确消除 1 个可见空段。
            if at == start && line.is_empty() {
                if !after_nl.is_empty() {
                    let nl_len = after_nl.len();
                    let mut nl_count = 0usize;
                    let mut scan = at;
                    while text[scan..].starts_with(after_nl) {
                        nl_count += 1;
                        scan += nl_len;
                    }
                    let (at_bof, blank_before) = count_blank_lines_before(text, at);
                    if scan < text.len() {
                        // 文首唯一空段（`\n\nb` 在 L0）：同时移除分隔换行，落到正文起点。
                        let del_end = if at_bof && blank_before == 0 && nl_count == 2 {
                            at + nl_len * 2
                        } else {
                            at + nl_len
                        };
                        // 若删除本空段后紧邻下一块为表格或包裹块，光标精准落入正文起点而非隐藏围栏。
                        if del_end == scan {
                            let next_raw_end = text[scan..]
                                .find('\n')
                                .map_or(text.len(), |i| scan + i);
                            let next_line_end =
                                scan + text[scan..next_raw_end].trim_end_matches('\r').len();
                            if let Some(block) = wrapped_block_at_line_edge(
                                text,
                                md,
                                &(scan..next_line_end),
                                true,
                            ) {
                                let caret = at + (block.body_range.start - scan);
                                return Some(edit(at..del_end, "", caret));
                            }
                        }
                        if del_end == scan
                            && let Some(tbl) = md.tables.iter().find(|t| {
                                t.start >= scan
                                    && text
                                        .get(scan..t.start)
                                        .is_some_and(|lead| lead.bytes().all(|b| b == b' ' || b == b'\t'))
                            })
                        {
                            let spans = crate::Table::raw_cell_spans_with(
                                &text[tbl.clone()],
                                opts.inline_math,
                            );
                            if let Some(first_rel) = spans.first().and_then(|r| r.first()) {
                                let caret = at + (tbl.start - scan) + first_rel.start;
                                return Some(edit(at..del_end, "", caret));
                            }
                        }
                        return Some(edit(at..del_end, "", at));
                    }
                    // 文末空行段：保留单个尾换行空文件不误删；2+ 换行或非文首单换行精确消除 1 行。
                    if at == 0 && nl_count <= 1 {
                        return Some(edit(at..at, "", at));
                    }
                    return Some(edit(at..at + nl_len, "", at));
                } else {
                    return None;
                }
            }
            // 2. 非空段行尾前向删除：跨空段消除 1 个空段，或跨分隔行与下一可合并块安全拼接。
            if at == line_end && !line.is_empty() && !after_nl.is_empty() {
                let nl_len = after_nl.len();
                let mut nl_count = 0usize;
                let mut scan = at;
                while text[scan..].starts_with(after_nl) {
                    nl_count += 1;
                    scan += nl_len;
                }
                if scan == text.len() {
                    // 文末空行段：单换行不删；双换行消去唯一空段；3+ 换行按单换行递减 1 个空段。
                    if nl_count == 1 {
                        return Some(edit(at..at, "", at));
                    }
                    if nl_count == 2 {
                        return Some(edit(at..text.len(), "", at));
                    }
                    return Some(edit(at..at + nl_len, "", at));
                }
                if nl_count >= 3 {
                    // 段间存在至少 1 个可见空段（k >= 2）：单次前向删除精确消去 1 个空段。
                    return Some(edit(at..at + nl_len, "", at));
                }
                // 跨单换行或段间隐藏分隔（2–3 换行）进入下一非空块：
                let next_start = scan;
                let next_raw_end = text[next_start..]
                    .find('\n')
                    .map_or(text.len(), |i| next_start + i);
                let next_line = text[next_start..next_raw_end].trim_end_matches('\r');
                let next_line_end = next_start + next_line.len();

                // Setext 标题正文行尾前向删除：绝不把隐藏下划线 `===`/`---` 拼到标题末尾。
                if nl_count == 1
                    && md.setext_underline(next_start)
                    && let Some(h) = md.headings.iter().find(|h| {
                        h.underline
                            .as_ref()
                            .is_some_and(|ul| ul.start == next_start)
                    })
                {
                    let ul = h.underline.as_ref().unwrap();
                    let ul_end = ul.end.min(text.len());
                    let mut after_nl_count = 0usize;
                    let mut after_scan = ul_end;
                    while text[after_scan..].starts_with(after_nl) {
                        after_nl_count += 1;
                        after_scan += nl_len;
                    }
                    if after_scan == text.len() {
                        return Some(edit(at..at, "", at));
                    }
                    if after_nl_count >= 3 {
                        return Some(edit(ul_end..ul_end + nl_len, "", at));
                    }
                    let after_raw_end = text[after_scan..]
                        .find('\n')
                        .map_or(text.len(), |i| after_scan + i);
                    let after_line_end = after_scan
                        + text[after_scan..after_raw_end]
                            .trim_end_matches('\r')
                            .len();
                    if let Some(plan) = plan_erase_adjacent_wrapped_block(
                        text,
                        md,
                        at,
                        &(after_scan..after_line_end),
                        true,
                        nl,
                    ) {
                        return Some(plan);
                    }
                    return Some(edit(at..at, "", at));
                }

                // 紧邻包裹块：空块一步移除，非空块保持保护不撕裂开围栏。
                if let Some(plan) = plan_erase_adjacent_wrapped_block(
                    text,
                    md,
                    at,
                    &(next_start..next_line_end),
                    true,
                    nl,
                ) {
                    return Some(plan);
                }

                // 缩进代码和表格也不能与相邻段落拼接。
                let next_is_atomic = md.code_block_at(next_start).is_some()
                    || md
                        .tables
                        .iter()
                        .any(|t| t.start <= next_start && next_start < t.end);
                if next_is_atomic {
                    return Some(edit(at..at, "", at));
                }

                // 下一块为水平分割线 `---`：直接删除分割线及其分隔换行。
                if md.blocks.iter().any(|b| {
                    b.kind == BlockKind::Rule
                        && b.range.start <= next_start
                        && next_start < b.range.end
                }) {
                    return Some(edit(at..next_line_end, "", at));
                }

                // 下一块为 Setext 标题：将标题正文并入前段并剥离下划线行，避免污染前段样式。
                if let Some(h) = md.headings.iter().find(|h| {
                    h.underline.is_some() && h.range.start <= next_start && next_start < h.range.end
                }) && let Some(ul) = h.underline.as_ref()
                    && ul.start > next_raw_end
                {
                    let ul_end = ul.end.min(text.len());
                    return Some(edit(at..ul_end, next_line, at));
                }

                // 下一行为同引用层纯缩进列表空续行（如 `- a|\n  ` 或 `- a\n  |\n  `）：一步消除整行空续行，避免把缩进空格误拼到当前行尾。
                if nl_count == 1
                    && crate::blocks::is_indented_list_blank_line(next_line)
                    && quote_depth_of(next_line) == quote_depth_of(line)
                    && (md.item_depth_on_line(start, line) > 0
                        || parse_prefix(line).is_some_and(|p| !p.marker.is_empty())
                        || crate::blocks::is_indented_list_blank_line(line))
                {
                    return Some(edit(at..next_line_end, "", at));
                }

                // 下一块为列表项：剥离标记与复选框、同步保护/提升嵌套子项并重排剩余有序兄弟。
                let next_prefix = parse_prefix(next_line);
                if let Some(ref np) = next_prefix
                    && !np.marker.is_empty()
                    && let Some(plan) =
                        plan_forward_delete_into_list_item(text, at, next_start, opts.clone())
                {
                    return Some(plan);
                }

                // 引用块非空行尾跨隐藏引用分隔行 `>` 前向删除（如 `> p1|\n>\n> p2` → `> p1|p2`），
                // 保持 Alert 首行（`> [!NOTE]`）不被破坏。
                let cur_qd = quote_depth_of(line);
                if cur_qd > 0
                    && nl_count == 1
                    && md.alert_on_line(start, line_raw_end).is_none()
                    && is_pure_quote_blank_line(next_line)
                    && quote_depth_of(next_line) == cur_qd
                    && next_raw_end < text.len()
                {
                    let next2_start = next_raw_end + 1;
                    let next2_raw_end = text[next2_start..]
                        .find('\n')
                        .map_or(text.len(), |i| next2_start + i);
                    let next2_line = text[next2_start..next2_raw_end].trim_end_matches('\r');
                    let next2_end = next2_start + next2_line.len();
                    if is_pure_quote_blank_line(next2_line) && quote_depth_of(next2_line) == cur_qd
                    {
                        // 段间存在可见空引用段（`> p1|\n>\n> \n>\n> p2`）：仅消除 1 个可见空引用段。
                        return Some(edit(at..next2_end, "", at));
                    }
                    if quote_depth_of(next2_line) == cur_qd
                        && md.alert_on_line(next2_start, next2_raw_end).is_none()
                    {
                        if let Some(plan) = plan_erase_adjacent_wrapped_block(
                            text,
                            md,
                            at,
                            &(next2_start..next2_end),
                            true,
                            nl,
                        ) {
                            return Some(plan);
                        }
                        if md.tables.iter().any(|t| {
                            t.start <= next2_start && next2_start < t.end
                        }) {
                            return Some(edit(at..at, "", at));
                        }
                        if let Some(n2p) = parse_prefix(next2_line) {
                            if !n2p.marker.is_empty() {
                                if let Some(plan) = plan_forward_delete_into_list_item(
                                    text,
                                    at,
                                    next2_start,
                                    opts.clone(),
                                ) {
                                    return Some(plan);
                                }
                            } else {
                                let merge_to = (next2_start + n2p.content).min(next2_end);
                                return Some(edit(at..merge_to, "", at));
                            }
                        }
                    }
                }

                // 下一块为普通段落 / ATX 标题 / 引用：先剥离其隐藏块首前缀再合并。
                let mut merge_from = md.live_content_start(next_start, next_line);
                if let Some(ref np) = next_prefix {
                    merge_from = merge_from.max(next_start + np.content);
                }
                return Some(edit(at..merge_from.min(next_line_end), "", at));
            }
        }
    }
    if !forward {
        // 字面块正文内禁用容器前缀剥离和段落合并，只按字素或换行删除。
        if !in_verbatim {
            // 0. 两列表间唯一可见空段退格：收拢合并为同一列表并顺延重排有序编号。
            if let Some(plan) =
                plan_collapse_empty_paragraph_between_lists(text, sel, false, opts.clone())
            {
                return Some(plan);
            }
            let start = before.rfind('\n').map_or(0, |i| i + 1);
            let line = text[start..].split('\n').next().unwrap_or("");
            let line_no_cr = line.trim_end_matches('\r');
            let parsed_prefix = parse_prefix(line_no_cr);
            // 软换行刚产生的纯空白列表续行（顶层 `"- a\n  "` 或引用内 `"> - a\n>   "`）：
            // 按一次 Backspace 直接撤回前导换行与整段续行缩进，回到上一行行尾。
            let is_empty_soft_cont = if let Some(ref p) = parsed_prefix {
                p.marker.is_empty()
                    && !p.has_content
                    && !p.indent.is_empty()
                    && at == start + p.content
            } else {
                !line_no_cr.is_empty()
                    && line_no_cr.bytes().all(|b| b == b' ' || b == b'\t')
                    && at == start + line_no_cr.len()
            };
            if is_empty_soft_cont && start > 0 {
                let doc = ListDoc::parse_around(text, at..at);
                let idx = doc.line_at_offset(at);
                // 优先处理列表项内的松散可见空子段（如 `- p\n\n  |`、`- p\n\n  |\n\n  - c2`、`> - p\n>\n>   |`）：
                // 一步清除空子段及前后多余分隔行，回到上一行行尾（对标 Typora 两步退格的第 2 步）。
                if let Some(cur) = doc.lines.get(idx)
                    && cur.is_indented_blank
                    && idx > 0
                    && let Some(owner_idx) = doc.owning_item(idx)
                {
                    let qd = doc.lines[owner_idx].quote_depth;
                    if doc.lines[idx - 1].is_gap_for(qd) {
                        let nl = effective_newline(text, opts.default_line_ending);
                        let (bound_first, bound_end) = doc.quote_block_bounds(owner_idx, qd);
                        let prev_nonblank = (bound_first..idx)
                            .rev()
                            .find(|&i| !doc.lines[i].is_gap_for(qd))
                            .unwrap_or(owner_idx);
                        let next_nonblank =
                            (idx + 1..bound_end).find(|&i| !doc.lines[i].is_gap_for(qd));
                        let del_start = doc.lines[prev_nonblank].end;
                        if let Some(next_idx) = next_nonblank {
                            let next_line = &doc.lines[next_idx];
                            let sep = if next_line.is_item() {
                                nl.to_owned()
                            } else if qd == 0 {
                                format!("{nl}{nl}")
                            } else {
                                format!("{nl}{}{nl}", doc.lines[owner_idx].quote_sep())
                            };
                            return Some(edit(del_start..next_line.start, sep, del_start));
                        }
                        let del_end = if qd == 0 {
                            text.len()
                        } else {
                            doc.lines[bound_end - 1].end
                        };
                        return Some(edit(del_start..del_end, "", del_start));
                    }
                }
                let before_line = &text[..start];
                let cut_start = if before_line.ends_with("\r\n") {
                    start - 2
                } else if before_line.ends_with('\n') {
                    start - 1
                } else {
                    start
                };
                let cur_qd = parsed_prefix.as_ref().map_or(0, |p| p.quote_depth());
                // 向上跳过连续同引用层纯缩进空续行，支持 2/3/4+ 次 Shift+Enter 后每次 Backspace 精确退一步。
                let mut scan_end = cut_start;
                let mut belongs_to_list = false;
                loop {
                    let prev_start = before_line[..scan_end]
                        .rfind('\n')
                        .map_or(0, |i| i + 1);
                    let prev_line = before_line[prev_start..scan_end].trim_end_matches('\r');
                    let prev_qd = parse_prefix(prev_line).map_or(0, |p| p.quote_depth());
                    if prev_qd != cur_qd {
                        break;
                    }
                    if crate::blocks::is_indented_list_blank_line(prev_line) {
                        if prev_start == 0 {
                            break;
                        }
                        scan_end = if before_line[..prev_start].ends_with("\r\n") {
                            prev_start - 2
                        } else if before_line[..prev_start].ends_with('\n') {
                            prev_start - 1
                        } else {
                            break;
                        };
                        continue;
                    }
                    if md.item_depth_on_line(prev_start, prev_line) > 0
                        || parse_prefix(prev_line).is_some_and(|p| !p.marker.is_empty())
                    {
                        belongs_to_list = true;
                    }
                    break;
                }
                if belongs_to_list {
                    return Some(edit(cut_start..at, "", cut_start));
                }
            }
            // 列表续行行首退格（含非首项第 1 次退格转续行后的第 2 次退格）：
            // 一步删除前导换行（及松散续段分隔行）与隐藏缩进并入上一行行尾，消除视觉无变化的空步。
            if parsed_prefix
                .as_ref()
                .is_none_or(|p| p.marker.is_empty())
                && let Some(hide) = md.list_indent_hide_range(start, line)
                && at == hide.end
                && let Some(plan) = plan_continuation_backspace(text, md, at, hide.end)
            {
                return Some(plan);
            }
            if let Some(p) = parsed_prefix {
                let nl = effective_newline(text, opts.default_line_ending);
                // 列表项正文起点退格（任务项跳过 `- ` 无序中间态，直接复用统一列表项级联）：
                // 3a (`v()`) 前驱无子树空兄弟优先删除 →
                // 3b (`V()`/`upStream`) 首项解包 → 3c (`tryConvertListItemToUpperParagraph`) 非首项转前驱子段。
                if !p.marker.is_empty() && at == start + p.body_start() {
                    if let Some(ListItemPosition::NonFirst {
                        prev_is_empty_leaf: true,
                        ..
                    }) = classify_list_item_position(text, start, opts.indent)
                        && let Some(plan) = plan_delete_prev_empty_sibling(text, sel, opts.clone())
                    {
                        return Some(plan);
                    }
                }
                let content_at = if !p.marker.is_empty() {
                    start + p.body_start()
                } else {
                    start + p.content
                };
                if at == content_at {
                    // 水平分割线（如 `* * * *` / `- - - -`）内部不按列表标记整段吞删前两个字符；
                    // 仅对严格落在 Rule 内部的位置生效，避免影响 `1. - - -` / `- * * *` 等真实前置列表标记。
                    if !p.marker.is_empty()
                        && md.blocks.iter().any(|b| {
                            b.kind == BlockKind::Rule && b.range.start < at && at < b.range.end
                        })
                    {
                        return None;
                    }
                    let line_end = start + line_no_cr.len();
                    if !p.marker.is_empty() {
                        match classify_list_item_position(text, start, opts.indent) {
                            Some(ListItemPosition::NonFirst { .. }) => {
                                if let Some(plan) = plan_convert_item_to_prev_subparagraph(
                                    text,
                                    sel,
                                    opts.clone(),
                                    nl,
                                ) {
                                    return Some(plan);
                                }
                            }
                            Some(ListItemPosition::TopFirst | ListItemPosition::NestedFirst) => {
                                if let Some(plan) =
                                    plan_upstream_item(text, sel, opts.clone(), nl)
                                {
                                    return Some(plan);
                                }
                            }
                            None => {}
                        }
                        if let Some((pos, n)) = dedent_line_with(line_no_cr, start, opts.indent) {
                            return Some(edit(pos..pos + n, "", at - n));
                        }
                        let prefix_len =
                            p.marker.len() + p.task.map_or(0, |t| t.byte_len);
                        let mut plan = replace(at - prefix_len..at, "");
                        if p.ordered && opts.ol_style == OrderedListStyle::Increment {
                            apply_renumber_tail(
                                text,
                                line_end,
                                &p,
                                p.number.unwrap_or(1),
                                &mut plan,
                            );
                        }
                        return Some(plan);
                    }
                    if let Some((pos, n)) = dedent_line_with(line_no_cr, start, opts.indent) {
                        return Some(edit(pos..pos + n, "", at - n));
                    }
                    // 纯空引用行退格：若紧跟同层引用段/隐藏引用分隔行则回退到上一引用行尾；否则安全退出至可见空段。
                    if !p.has_content && !p.quote.is_empty() {
                        if start > 0 {
                            let before_line = &text[..start];
                            let prev_end = if before_line.ends_with("\r\n") {
                                start - 2
                            } else if before_line.ends_with('\n') {
                                start - 1
                            } else {
                                start
                            };
                            let prev_start = before_line[..prev_end]
                                .rfind('\n')
                                .map_or(0, |i| i + 1);
                            let prev_line =
                                before_line[prev_start..prev_end].trim_end_matches('\r');
                            if quote_depth_of(prev_line) == p.quote_depth() {
                                if is_pure_quote_blank_line(prev_line) && prev_start > 0 {
                                    let prev2_end = if before_line[..prev_start].ends_with("\r\n") {
                                        prev_start - 2
                                    } else if before_line[..prev_start].ends_with('\n') {
                                        prev_start - 1
                                    } else {
                                        prev_start
                                    };
                                    let prev2_start = before_line[..prev2_end]
                                        .rfind('\n')
                                        .map_or(0, |i| i + 1);
                                    let prev2_line = before_line[prev2_start..prev2_end]
                                        .trim_end_matches('\r');
                                    if quote_depth_of(prev2_line) == p.quote_depth()
                                        && is_pure_quote_blank_line(prev2_line)
                                    {
                                        // 上方仍有可见空引用段：按单行递减消除当前空引用段，光标回退到上一可见空引用段。
                                        return Some(edit(prev_end..line_end, "", prev_end));
                                    }
                                    if quote_depth_of(prev2_line) >= p.quote_depth()
                                        && !is_pure_quote_blank_line(prev2_line)
                                    {
                                        // 上方仅余 1 行分隔 `>` + 非空引用段：若为包裹块则删空块或落入块末正文。
                                        if let Some(block) = wrapped_block_at_line_edge(
                                            text,
                                            md,
                                            &(prev2_start..prev2_end),
                                            false,
                                        ) {
                                            if block.empty {
                                                return Some(plan_delete_wrapped_block(
                                                    text, md, &block, nl, true,
                                                ));
                                            }
                                            let has_next_in_quote =
                                                text.get(line_end..).is_some_and(|rest| {
                                                    let after_nl = rest
                                                        .strip_prefix("\r\n")
                                                        .or_else(|| rest.strip_prefix('\n'))
                                                        .unwrap_or("");
                                                    let next_l = after_nl
                                                        .split('\n')
                                                        .next()
                                                        .unwrap_or("")
                                                        .trim_end_matches('\r');
                                                    !next_l.is_empty()
                                                        && quote_depth_of(next_l) >= p.quote_depth()
                                                });
                                            let del_start = if has_next_in_quote {
                                                prev_end
                                            } else {
                                                prev2_end
                                            };
                                            return Some(edit(
                                                del_start..line_end,
                                                "",
                                                block.body_range.end,
                                            ));
                                        }
                                        // 若后方仍有同层引用内容，保留 1 行分隔并回退到上段末尾。
                                        let has_next_in_quote =
                                            text.get(line_end..).is_some_and(|rest| {
                                                let after_nl = rest
                                                    .strip_prefix("\r\n")
                                                    .or_else(|| rest.strip_prefix('\n'))
                                                    .unwrap_or("");
                                                let next_l = after_nl
                                                    .split('\n')
                                                    .next()
                                                    .unwrap_or("")
                                                    .trim_end_matches('\r');
                                                !next_l.is_empty()
                                                    && quote_depth_of(next_l) >= p.quote_depth()
                                            });
                                        if has_next_in_quote {
                                            return Some(edit(prev_end..line_end, "", prev2_end));
                                        }
                                        return Some(edit(prev2_end..line_end, "", prev2_end));
                                    }
                                } else if !is_pure_quote_blank_line(prev_line) {
                                    if let Some(block) = wrapped_block_at_line_edge(
                                        text,
                                        md,
                                        &(prev_start..prev_end),
                                        false,
                                    ) {
                                        if block.empty {
                                            return Some(plan_delete_wrapped_block(
                                                text, md, &block, nl, true,
                                            ));
                                        }
                                        return Some(edit(
                                            prev_end..line_end,
                                            "",
                                            block.body_range.end,
                                        ));
                                    }
                                    return Some(edit(prev_end..line_end, "", prev_end));
                                }
                            }
                        }
                        if let Some(plan) = plan_empty_quote_enter(text, sel, nl) {
                            return Some(plan);
                        }
                    }
                    // 非空引用行正文起点退格（严格对齐 Typora 1.14.18）：
                    // - 若同层引用上方紧邻引用内包裹块（ListDoc 会将围栏行标为 in_literal 导致 quote_depth 归零），
                    //   先保护该引用内包裹块，避免误判为首段解除 `>`；
                    // - 仅引用块首段首行解除最内层一层 `>`（`T()`，自动补齐前后段间分隔）；
                    // - 第 2+ 段首行与软换行续行首均留在引用内，合并回上一段/上一行末尾（保护 Alert 首行）。
                    if p.has_content && !p.quote.is_empty() {
                        let qd = p.quote_depth();
                        if start > 0 {
                            let mut scan = start;
                            let mut gap = 0usize;
                            while scan > 0 && gap <= 1 {
                                let prev_end = if text[..scan].ends_with("\r\n") {
                                    scan - 2
                                } else if text[..scan].ends_with('\n') {
                                    scan - 1
                                } else {
                                    break;
                                };
                                let prev_start =
                                    text[..prev_end].rfind('\n').map_or(0, |i| i + 1);
                                let prev_raw = text[prev_start..prev_end].trim_end_matches('\r');
                                if is_pure_quote_blank_line(prev_raw)
                                    && quote_depth_of(prev_raw) == qd
                                {
                                    gap += 1;
                                    scan = prev_start;
                                    continue;
                                }
                                if quote_depth_of(prev_raw) == qd
                                    && let Some(plan) = plan_erase_adjacent_wrapped_block(
                                        text,
                                        md,
                                        at,
                                        &(prev_start..prev_end),
                                        false,
                                        nl,
                                    )
                                {
                                    return Some(plan);
                                }
                                break;
                            }
                        }
                        let doc = ListDoc::parse_around(text, at..at);
                        let idx = doc.line_at_offset(at);
                        if doc.is_first_paragraph_in_quote(idx, qd) {
                            if let Some(plan) = plan_quote_unwrap_paragraph(text, sel, nl) {
                                return Some(plan);
                            }
                        } else {
                            let (q_first, _) = doc.quote_block_bounds(idx, qd);
                            let mut gap_count = 0usize;
                            let mut scan = idx;
                            let mut prev_nonblank = None;
                            while scan > q_first {
                                scan -= 1;
                                if doc.lines[scan].is_gap_for(qd) {
                                    gap_count += 1;
                                    continue;
                                }
                                prev_nonblank = Some(scan);
                                break;
                            }
                            if gap_count >= 2 && idx >= 1 {
                                // 上方存在至少 1 个可见空引用段（线性 k-1）：单次退格消除 1 个空引用段，留在引用内。
                                let del_start = doc.lines[idx - 1].start;
                                return Some(edit(del_start..start, "", del_start + p.quote.len()));
                            }
                            if let Some(prev_i) = prev_nonblank {
                                let prev_line = &doc.lines[prev_i];
                                // 同引用层内紧邻包裹块下方（含 `> |# 标题`、`> |普通段`）：空块一步删除，非空块安全落入块末。
                                if gap_count <= 1
                                    && prev_line.end > prev_line.start
                                    && let Some(plan) = plan_erase_adjacent_wrapped_block(
                                        text,
                                        md,
                                        at,
                                        &(prev_line.start..prev_line.end),
                                        false,
                                        nl,
                                    )
                                {
                                    return Some(plan);
                                }
                                // 同引用层内紧邻表格下方的普通段落行首退格：将整段（含软折行）合并追加到表格最后一格末尾。
                                if gap_count <= 1
                                    && prev_line.end > prev_line.start
                                    && md.heading_prefix_range(start, line_no_cr).is_none()
                                    && let Some(tbl) = md.tables.iter().find(|t| {
                                        t.start <= prev_line.end - 1 && prev_line.end - 1 < t.end
                                    })
                                    && let Some(plan) = try_merge_paragraph_into_prev_table(
                                        text,
                                        md,
                                        tbl,
                                        at,
                                        qd,
                                        opts.inline_math,
                                    )
                                {
                                    return Some(plan);
                                }
                                let prev_is_alert =
                                    md.alert_on_line(prev_line.start, prev_line.raw_end).is_some();
                                let prev_is_atomic = prev_line.end > prev_line.start
                                    && (md.code_block_at(prev_line.end - 1).is_some_and(|b| b.fenced)
                                        || md.html_block_at(prev_line.end - 1).is_some()
                                        || md.tables.iter().any(|t| {
                                            t.start <= prev_line.end - 1 && prev_line.end - 1 < t.end
                                        })
                                        || md.math.iter().any(|m| {
                                            m.kind == crate::MathKind::Display
                                                && m.range.start <= prev_line.end - 1
                                                && prev_line.end - 1 < m.range.end
                                        })
                                        || md.blocks.iter().any(|b| {
                                            b.kind == BlockKind::Rule
                                                && b.range.start <= prev_line.start
                                                && prev_line.start < b.range.end
                                        }));
                                if !prev_is_alert && !prev_is_atomic && prev_line.end < at {
                                    return Some(edit(prev_line.end..at, "", prev_line.end));
                                }
                            }
                        }
                    }
                    if let Some(i) = p.quote.rfind('>') {
                        return Some(replace(start + i..at, ""));
                    }
                }
            }
            if let Some(prefix) = md.heading_prefix_range(start, line)
                && at == prefix.end
            {
                return Some(replace(prefix, ""));
            }
            // Setext 标题首行行首退格：剥离下方 `===` / `---` 下划线行转为普通段落。
            if at == start
                && let Some(h) = md.headings.iter().find(|h| {
                    h.underline
                        .as_ref()
                        .is_some_and(|ul| h.range.start <= at && at < ul.start)
                })
                && let Some(ul) = h.underline.as_ref()
            {
                let ul_line_start = text[..ul.start].rfind('\n').map_or(ul.start, |i| i + 1);
                let cut_start = if ul_line_start >= 2
                    && text[..ul_line_start].ends_with("\r\n")
                {
                    ul_line_start - 2
                } else if ul_line_start >= 1 && text[..ul_line_start].ends_with('\n') {
                    ul_line_start - 1
                } else {
                    ul_line_start
                };
                let cut_end = ul.end.min(text.len());
                if cut_start < cut_end && cut_start >= at {
                    return Some(edit(cut_start..cut_end, "", at));
                }
            }
            // 线性 k-1 空段退格（含水平分割线清理、上方原子块保护与单换行逐个递减）。
            if at == start && line_no_cr.is_empty() {
                let before_nl = if before.ends_with("\r\n") {
                    "\r\n"
                } else if before.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                let after_nl = if after.starts_with("\r\n") {
                    "\r\n"
                } else if after.starts_with('\n') {
                    "\n"
                } else {
                    ""
                };
                if !before_nl.is_empty() {
                    let nl_len = before_nl.len();
                    let (at_bof, blank_before) = count_blank_lines_before(text, at);
                    let (at_eof, blank_after) = count_blank_lines_after(text, at);
                    if at_bof {
                        if at_eof && blank_before == 1 && blank_after == 1 {
                            return Some(edit(0..text.len(), "", 0));
                        }
                        if blank_before >= 1 {
                            return Some(edit(at - nl_len..at, "", at - nl_len));
                        }
                    } else if blank_before >= 2 {
                        // 上方仍有可见空段：按单换行递减 1 个空段，光标回到上一可见空段。
                        return Some(edit(at - nl_len..at, "", at - nl_len));
                    } else if blank_before == 1 {
                        // 紧贴上一非空块后的首个可见空段（`prev_block\n\n|` 或 `prev_block\n\n|\nb`）。
                        let prev_block_end = at - nl_len * 2;
                        let prev_line_start = before[..prev_block_end]
                            .rfind('\n')
                            .map_or(0, |i| i + 1);
                        if md.blocks.iter().any(|b| {
                            b.kind == BlockKind::Rule
                                && b.range.start <= prev_line_start
                                && prev_line_start < b.range.end
                        }) {
                            let del_end = if !after_nl.is_empty() && after == after_nl {
                                at + after_nl.len()
                            } else {
                                at
                            };
                            return Some(edit(prev_line_start..del_end, "", prev_line_start));
                        }
                        let (del_start, del_end) = if at_eof {
                            let end = if !after_nl.is_empty() && after == after_nl {
                                at + after_nl.len()
                            } else {
                                at
                            };
                            (at - nl_len * 2, end)
                        } else {
                            // 后方还有块：仅移除本空段 1 个换行，保留前后块之间的 1 行分隔空行。
                            (at - nl_len, at)
                        };
                        // 上方紧邻围栏代码块 / 表格 / 块级公式 / HTML 块 / Setext 标题：
                        // 删除当前空段后，将光标精准落入上方块末可编辑位置（绝不落在隐藏围栏/下划线行）。
                        if prev_block_end > 0 {
                            let prev_probe = prev_block_end - 1;
                            if let Some(block) = wrapped_block_at_line_edge(
                                text,
                                md,
                                &(prev_line_start..prev_block_end),
                                false,
                            ) {
                                if block.empty {
                                    return Some(plan_delete_wrapped_block(
                                        text, md, &block, nl, true,
                                    ));
                                }
                                return Some(edit(del_start..del_end, "", block.body_range.end));
                            }
                            if let Some(tbl) = md
                                .tables
                                .iter()
                                .find(|t| t.start <= prev_probe && prev_probe < t.end)
                            {
                                let spans = crate::Table::raw_cell_spans_with(
                                    &text[tbl.clone()],
                                    opts.inline_math,
                                );
                                let caret = spans
                                    .last()
                                    .and_then(|row| row.last())
                                    .map_or(prev_block_end, |rel| tbl.start + rel.end);
                                return Some(edit(del_start..del_end, "", caret));
                            }
                            if md.setext_underline(prev_line_start)
                                && let Some(h) = md.headings.iter().find(|h| {
                                    h.underline
                                        .as_ref()
                                        .is_some_and(|ul| ul.start == prev_line_start)
                                })
                            {
                                let ul_start = h.underline.as_ref().unwrap().start;
                                let title_end = text[..ul_start]
                                    .strip_suffix("\r\n")
                                    .or_else(|| text[..ul_start].strip_suffix('\n'))
                                    .map_or(ul_start, str::len);
                                return Some(edit(del_start..del_end, "", title_end));
                            }
                        }
                        return Some(edit(del_start..del_end, "", prev_block_end));
                    }
                }
            }
            // 非空块首行行首退格：处理块间分隔换行与上方空段/原子块/分割线/Setext 标题。
            if at == start {
                let before_nl = if before.ends_with("\r\n") {
                    "\r\n"
                } else if before.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                if !before_nl.is_empty() {
                    let nl_len = before_nl.len();
                    let mut nl_count = 0usize;
                    let mut scan = at;
                    while scan >= nl_len && before[..scan].ends_with(before_nl) {
                        nl_count += 1;
                        scan -= nl_len;
                    }
                    if (nl_count == 1 || nl_count == 2) && scan > 0 {
                        let prev_line_start = before[..scan].rfind('\n').map_or(0, |i| i + 1);
                        // 紧邻上方包裹块（含 `# 标题文字` 在 `expand_simple_block` 下光标位于 `|#` 的场景）：
                        // 空块一步移除，非空块安全落入块末正文，绝不把当前行拼到闭合包裹符之后。
                        if let Some(plan) = plan_erase_adjacent_wrapped_block(
                            text,
                            md,
                            at,
                            &(prev_line_start..scan),
                            false,
                            nl,
                        ) {
                            return Some(plan);
                        }
                    }
                    if nl_count == 1
                        && scan > 0
                        && let Some(tbl) = md
                            .tables
                            .iter()
                            .find(|t| t.start <= scan - 1 && scan - 1 < t.end)
                        && let Some(plan) = try_merge_paragraph_into_prev_table(
                            text,
                            md,
                            tbl,
                            at,
                            0,
                            opts.inline_math,
                        )
                    {
                        return Some(plan);
                    }
                    if nl_count == 2 {
                        // 上方紧邻水平分割线 `---`：退格删除分割线而非把 `---` 拼到正文前。
                        let prev_line_start = before[..scan].rfind('\n').map_or(0, |i| i + 1);
                        if scan > 0 {
                            let prev_probe = scan - 1;
                            if md.blocks.iter().any(|b| {
                                b.kind == BlockKind::Rule
                                    && b.range.start <= prev_line_start
                                    && prev_line_start < b.range.end
                            }) {
                                return Some(edit(prev_line_start..at, "", prev_line_start));
                            }
                            if let Some(tbl) = md
                                .tables
                                .iter()
                                .find(|t| t.start <= prev_probe && prev_probe < t.end)
                            {
                                // 表后同容器普通非空段落行首退格：将整段（含软折行）合并追加至表格最后一格末尾。
                                if let Some(plan) = try_merge_paragraph_into_prev_table(
                                    text,
                                    md,
                                    tbl,
                                    at,
                                    0,
                                    opts.inline_math,
                                ) {
                                    return Some(plan);
                                }
                                let spans = crate::Table::raw_cell_spans_with(
                                    &text[tbl.clone()],
                                    opts.inline_math,
                                );
                                let caret = spans
                                    .last()
                                    .and_then(|row| row.last())
                                    .map_or(scan, |rel| tbl.start + rel.end);
                                return Some(edit(at..at, "", caret));
                            }

                            // 上方紧邻 Setext 标题：将当前段落首行并入标题正文行尾，保留下划线行。
                            if md.setext_underline(prev_line_start)
                                && let Some(h) = md.headings.iter().find(|h| {
                                    h.underline
                                        .as_ref()
                                        .is_some_and(|ul| ul.start == prev_line_start)
                                })
                            {
                                let ul = h.underline.as_ref().unwrap();
                                let title_end = text[..ul.start]
                                    .strip_suffix("\r\n")
                                    .or_else(|| text[..ul.start].strip_suffix('\n'))
                                    .map_or(ul.start, str::len);
                                let underline_with_nl = &text[title_end..ul.end];
                                let cur_line_end = start + line_no_cr.len();
                                let replacement = format!("{line_no_cr}{underline_with_nl}");
                                return Some(edit(title_end..cur_line_end, replacement, title_end));
                            }
                            // 0 个可见空段（2 换行）：合并到上一段末尾。
                            return Some(replace(scan..at, ""));
                        }
                        // 文档头部 2 换行（1 个可见空段）：移除全部 2 换行。
                        return Some(replace(at - nl_len * 2..at, ""));
                    }
                    if nl_count >= 3 {
                        // 上方存在至少 1 个可见空段（线性 k-1）：单次退格精确消除 1 个空段（1 个换行）。
                        return Some(replace(at - nl_len..at, ""));
                    }
                }
            }
        }
    }
    // 在正文内部删去最后一个字素时，两个标记要一起消失。
    if let Some(span) = md
        .inline_spans
        .iter()
        .filter(|s| {
            if forward {
                s.content.start == at
            } else {
                s.content.end == at
            }
        })
        .min_by_key(|s| s.content.len())
        && text[span.content.clone()].graphemes(true).count() == 1
    {
        if let Some(plan) =
            plan_lazy_continuation_empty_erase(text, span.owner.clone(), md, opts.clone())
        {
            return Some(plan);
        }
        return Some(replace(span.owner.clone(), ""));
    }
    let n = if forward {
        after.graphemes(true).next()?
    } else {
        before.graphemes(true).next_back()?
    }
    .len();
    let del_range = if forward { at..at + n } else { at - n..at };
    // 删空容器内懒续行（列表/任务列表/引用/Alert）时自动补齐当前行及紧随懒续行前缀，防掉出容器。
    if !in_verbatim
        && let Some(plan) =
            plan_lazy_continuation_empty_erase(text, del_range.clone(), md, opts.clone())
    {
        return Some(plan);
    }
    // 删空段首 `\` 硬换行后的唯一正文行时，同步回收孤立 `\` 还原为干净的软换行空行（避免残留字面 `\`）。
    if !forward && !in_verbatim && at >= n {
        let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let line_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        if at - n >= line_start
            && text[line_start..at - n].trim().is_empty()
            && text[at..line_raw_end].trim_end_matches('\r').trim().is_empty()
            && let Some(before_line) = text[..line_start]
                .strip_suffix("\r\n")
                .or_else(|| text[..line_start].strip_suffix('\n'))
        {
            let prev_start = before_line.rfind('\n').map_or(0, |i| i + 1);
            if &before_line[prev_start..] == "\\" {
                let (at_bof, blank_before) = count_blank_lines_before(text, prev_start);
                if blank_before >= 1 && blank_before % 2 == usize::from(!at_bof) {
                    let nl = &text[prev_start + 1..line_start];
                    return Some(edit(prev_start..at, nl, prev_start + nl.len()));
                }
            }
        }
    }
    Some(replace(del_range, ""))
}

pub fn plan_backspace(text: &str, sel: Selection, md: &Markdown) -> Option<EditPlan> {
    plan_erase(text, sel, md, false)
}

pub fn plan_delete(text: &str, sel: Selection, md: &Markdown) -> Option<EditPlan> {
    plan_erase(text, sel, md, true)
}

/// 将与上方表格处于同一容器（相同引用层数与最内层列表项）的普通段落合并追加至该表格末格末尾。
fn try_merge_paragraph_into_prev_table(
    text: &str,
    md: &Markdown,
    tbl: &std::ops::Range<usize>,
    para_start: usize,
    para_qd: usize,
    inline_math: bool,
) -> Option<EditPlan> {
    let tbl_line_start = text[..tbl.start].rfind('\n').map_or(0, |i| i + 1);
    let tbl_first_prefix = &text[tbl_line_start..tbl.start];
    let tbl_qd = quote_depth_of(tbl_first_prefix);
    if tbl_qd != para_qd {
        return None;
    }
    let enclosing_list_item = |pos: usize| {
        md.blocks
            .iter()
            .filter(|b| {
                matches!(b.kind, BlockKind::ListItem { .. })
                    && b.range.start <= pos
                    && pos < b.range.end
            })
            .min_by_key(|b| b.range.len())
            .map(|b| b.range.start)
    };
    if enclosing_list_item(tbl.start) != enclosing_list_item(para_start) {
        return None;
    }
    let para = md.blocks.iter().find(|b| {
        b.kind == BlockKind::Paragraph && b.range.start <= para_start && para_start < b.range.end
    })?;
    let para_raw_end = para.range.end.min(text.len());
    let para_body_end =
        para_start + text[para_start..para_raw_end].trim_end_matches(['\r', '\n']).len();
    let raw_para = &text[para_start..para_body_end];
    let para_text = if para_qd > 0 {
        std::borrow::Cow::Owned(collect_quoted_paragraph_text(raw_para, para_qd))
    } else {
        std::borrow::Cow::Borrowed(raw_para)
    };
    let (next_tbl, caret) = crate::Table::append_to_last_cell_in_source(
        &text[tbl.clone()],
        tbl.start,
        para_text.as_ref(),
        inline_math,
    )?;
    let trimmed = next_tbl.trim_end_matches(['\r', '\n']);
    Some(edit(tbl.start..para_body_end, trimmed, caret))
}

/// 从引用块内段落切片（首行已跳过 `>` 前缀）提取纯正文，剥离续行至多 `quote_depth` 层 `>` 前缀。
fn collect_quoted_paragraph_text(slice: &str, quote_depth: usize) -> String {
    let mut lines = slice.split('\n');
    let mut out = String::with_capacity(slice.len());
    if let Some(first) = lines.next() {
        out.push_str(first.trim_end_matches('\r'));
    }
    for cont in lines {
        out.push('\n');
        let line = cont.trim_end_matches('\r');
        let bytes = line.as_bytes();
        let mut i = 0;
        for _ in 0..quote_depth {
            let mut spaces = 0;
            let mut j = i;
            while j < bytes.len() && bytes[j] == b' ' && spaces < 3 {
                j += 1;
                spaces += 1;
            }
            if bytes.get(j) != Some(&b'>') {
                break;
            }
            j += 1;
            if matches!(bytes.get(j), Some(b' ' | b'\t')) {
                j += 1;
            }
            i = j;
        }
        out.push_str(&line[i..]);
    }
    out
}

fn empty_display_math_pair(before: &str, after: &str) -> Option<std::ops::Range<usize>> {
    [("\\[", "\\]"), ("$$", "$$")]
        .into_iter()
        .find(|(left, right)| before.ends_with(left) && after.starts_with(right))
        .map(|(left, right)| before.len() - left.len()..before.len() + right.len())
}

/// 按词删除（`Ctrl+Backspace` / `Ctrl+Delete`），实时模式下自动钳制在 `live_content_start` 内不误删隐藏前缀。
pub fn plan_erase_word_with(
    text: &str,
    sel: Selection,
    md: &Markdown,
    forward: bool,
    opts: EditOptions,
) -> Option<EditPlan> {
    let r = sel.range();
    if !r.is_empty() {
        if let Some(plan) = plan_selection_erase(text, sel, md, opts, "") {
            return Some(plan);
        }
        return Some(replace(r, ""));
    }
    let at = r.start;
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[line_start..line_raw_end].trim_end_matches('\r');
    let mut line_end = line_start + line.len();
    let block = wrapped_block_at(text, md, at);
    let in_verbatim = block.as_ref().is_some_and(|b| b.is_verbatim())
        || md.code_block_at(at).is_some_and(|b| !b.fenced);
    // 单行包裹块的正文边缘不一定在物理行首或行尾。
    let min_col = if let Some(block) = block {
        if at < block.body_range.start || at > block.body_range.end {
            return plan_erase_with(text, sel, md, forward, opts);
        }
        line_end = line_end.min(block.body_range.end);
        block.line_body_start(text, md, line_start).max(block.body_range.start)
    } else if in_verbatim {
        line_start
    } else {
        if let Some(range) = empty_display_math_pair(&text[..at], &text[at..]) {
            return Some(replace(range, ""));
        }
        md.live_content_start(line_start, line)
    };

    if !forward {
        if at <= min_col {
            return plan_erase_with(text, sel, md, false, opts);
        }
        let target = word_boundary_in_str(text, at, false).max(min_col);
        if target < at {
            if !in_verbatim
                && let Some(plan) =
                    plan_lazy_continuation_empty_erase(text, target..at, md, opts.clone())
            {
                return Some(plan);
            }
            return Some(replace(target..at, ""));
        }
        plan_erase_with(text, sel, md, false, opts)
    } else {
        if at >= line_end {
            return plan_erase_with(text, sel, md, true, opts);
        }
        let target = word_boundary_in_str(text, at, true).min(line_end);
        if target > at {
            if !in_verbatim
                && let Some(plan) =
                    plan_lazy_continuation_empty_erase(text, at..target, md, opts.clone())
            {
                return Some(plan);
            }
            return Some(replace(at..target, ""));
        }
        plan_erase_with(text, sel, md, true, opts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MarkdownOptions;

    fn apply_erase(text: &str, caret: usize, forward: bool) -> (String, usize) {
        let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
        let plan = plan_erase(text, Selection::caret(caret), &md, forward)
            .expect("应生成有效的删除编辑计划");
        let mut out = text.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    }

    #[test]
    fn backspace_leaves_literal_list_markers_inside_wrapped_source() {
        for (open, close) in [("$$", "$$"), ("---", "---"), ("<div>", "</div>")] {
            let text = format!("{open}\n- a\n{close}\n\n后文 *强调*");
            let caret = text.find("- ").unwrap() + 2;
            let (edited, next) = apply_erase(&text, caret, false);
            assert_eq!(edited, format!("{open}\n-a\n{close}\n\n后文 *强调*"));
            assert_eq!(next, caret - 1);
            let reparsed = Markdown::parse_live(&edited, MarkdownOptions::all(), Some(next));
            assert!(reparsed.pending_fences.is_empty());
            assert_eq!(reparsed.inline_spans.len(), 1);
            assert_eq!(&edited[reparsed.inline_spans[0].content.clone()], "强调");
        }
    }

    #[test]
    fn erase_removes_empty_display_math_delimiters_together() {
        for text in [r"\[\]", "$$$$"] {
            for forward in [false, true] {
                assert_eq!(apply_erase(text, 2, forward), (String::new(), 0));

                let md = Markdown::parse_live(text, MarkdownOptions::all(), Some(2));
                let plan = plan_erase_word_with(
                    text,
                    Selection::caret(2),
                    &md,
                    forward,
                    EditOptions::default(),
                )
                .expect("按词删除应一次移除空公式的成对定界符");
                assert_eq!(plan.range, 0..text.len());
                assert!(plan.replacement.is_empty());
                assert_eq!(plan.selection, Selection::caret(0));
            }
        }
    }

    #[test]
    fn repeated_list_soft_breaks_step_back_cleanly_and_forward_delete_collapses_blank_cont() {
        // 1. 4 次连续 Shift+Enter 后的每次 Backspace 精确退回 1 行，直到回到列表项行尾。
        let mut text = "- a\n  \n  \n  \n  ".to_owned();
        let mut caret = text.len();
        for expected in ["- a\n  \n  \n  ", "- a\n  \n  ", "- a\n  ", "- a"] {
            (text, caret) = apply_erase(&text, caret, false);
            assert_eq!(text, expected);
            assert_eq!(caret, expected.len());
        }

        // 2. 列表项行尾前向 Delete 一步消除紧随其后的纯缩进空续行，不残留多余空格。
        let fwd = "- a\n  \n  b";
        let (out_fwd, caret_fwd) = apply_erase(fwd, 3, true);
        assert_eq!(out_fwd, "- a\n  b");
        assert_eq!(caret_fwd, 3);

        // 3. 嵌套在空列表项同行的空代码块按 Backspace / Delete 整块删除并干净回到 `- `。
        let nested_code = "- ```rust\n  \n  ```";
        let caret_in_code = "- ```rust\n  ".len();
        let (out_bs, caret_bs) = apply_erase(nested_code, caret_in_code, false);
        assert_eq!(out_bs, "- ");
        assert_eq!(caret_bs, 2);

        let (out_del, caret_del) = apply_erase(nested_code, caret_in_code, true);
        assert_eq!(out_del, "- ");
        assert_eq!(caret_del, 2);
    }

    #[test]
    fn visible_code_is_not_erased_as_an_empty_fence() {
        for (open, body, close, visible_start) in [
            ("- ```rust", "  > ", "  ```", 2),
            ("- ```rust", "    ", "  ```", 2),
            ("> ```rust", "> >", "> ```", 2),
            ("  ```rust", ">", "  ```", 0),
        ] {
            let text = format!("{open}\n{body}\n{close}");
            let markdown = Markdown::parse(&text);
            let code = &markdown.code_blocks[0];
            assert!(!markdown.is_single_empty_code_body(code, &text[code.content.clone()]));
            for (caret, forward) in [(open.len() + 1 + visible_start, false), (open.len() + 1 + body.len(), true)] {
                if let Some(plan) = plan_erase(&text, Selection::caret(caret), &markdown, forward) {
                    assert!(!plan.range.contains(&code.open_line.start), "{text:?}");
                }
            }
        }
    }

    #[test]
    fn nested_list_and_quote_code_block_erases_blank_lines_in_single_press() {
        // 1. L1 列表代码块空行：一次 Backspace 直接删除 `\n  `，不再需要连按 3 次。
        let l1 = "- ```java\n  asdsa\n  \n  ```";
        let caret = "- ```java\n  asdsa\n  ".len();
        let (out, next) = apply_erase(l1, caret, false);
        assert_eq!(out, "- ```java\n  asdsa\n  ```");
        assert_eq!(next, "- ```java\n  asdsa".len());

        // 2. L2 嵌套列表代码块空行（4 空格隐藏前缀）：同样一次 Backspace 删除。
        let l2 = "- p\n  - ```java\n    asdsa\n    \n    ```";
        let caret2 = "- p\n  - ```java\n    asdsa\n    ".len();
        let (out2, next2) = apply_erase(l2, caret2, false);
        assert_eq!(out2, "- p\n  - ```java\n    asdsa\n    ```");
        assert_eq!(next2, "- p\n  - ```java\n    asdsa".len());

        // 3. 第 2 行可见行首退格：一次 Backspace 合并到上一行尾且不残留隐藏缩进空格。
        let merge = "- ```java\n  asdsa\n  foo\n  ```";
        let (out_m, next_m) = apply_erase(merge, "- ```java\n  asdsa\n  ".len(), false);
        assert_eq!(out_m, "- ```java\n  asdsafoo\n  ```");
        assert_eq!(next_m, "- ```java\n  asdsa".len());

        // 4. 用户主动输入的代码缩进（隐藏 2 空格 + 用户 4 空格）仍正常逐格退格，不会误删整行。
        let user_indented = "- ```java\n  asdsa\n      \n  ```";
        let caret_u = "- ```java\n  asdsa\n      ".len();
        let (out_u, next_u) = apply_erase(user_indented, caret_u, false);
        assert_eq!(out_u, "- ```java\n  asdsa\n     \n  ```");
        assert_eq!(next_u, caret_u - 1);

        // 5. 行尾按前向 Delete：一步删除 `\n` 与下一行隐藏容器前缀。
        let (out_del_blank, next_del_blank) = apply_erase(l1, "- ```java\n  asdsa".len(), true);
        assert_eq!(out_del_blank, "- ```java\n  asdsa\n  ```");
        assert_eq!(next_del_blank, "- ```java\n  asdsa".len());

        let (out_del_merge, next_del_merge) = apply_erase(merge, "- ```java\n  asdsa".len(), true);
        assert_eq!(out_del_merge, "- ```java\n  asdsafoo\n  ```");
        assert_eq!(next_del_merge, "- ```java\n  asdsa".len());

        // 6. 引用内列表代码块（`>   ` 前缀）：退格与前向 Delete 均一步完成。
        let quoted = "> - ```java\n>   asdsa\n>   \n>   ```";
        let (out_q, next_q) = apply_erase(quoted, "> - ```java\n>   asdsa\n>   ".len(), false);
        assert_eq!(out_q, "> - ```java\n>   asdsa\n>   ```");
        assert_eq!(next_q, "> - ```java\n>   asdsa".len());

        // 7. Ctrl+Backspace 在嵌套代码块第 2 行可见行首：一步回退上一行尾而非吞掉隐藏空格。
        let md_l1 = Markdown::parse_with(l1, MarkdownOptions::default());
        let word_plan = plan_erase_word_with(
            l1,
            Selection::caret(caret),
            &md_l1,
            false,
            EditOptions::default(),
        )
        .expect("Ctrl+Backspace 应命中嵌套代码块行首删行规则");
        let mut out_w = l1.to_owned();
        out_w.replace_range(word_plan.range, &word_plan.replacement);
        assert_eq!(out_w, "- ```java\n  asdsa\n  ```");
        assert_eq!(word_plan.selection.head, "- ```java\n  asdsa".len());
    }

    #[test]
    fn backspace_last_char_after_leading_hard_break_cleans_orphan_backslash() {
        for nl in ["\n", "\r\n"] {
            let src = format!("abc{nl}{nl}\\{nl}x");
            let md = Markdown::parse(&src);
            let plan = plan_erase(&src, Selection::caret(src.len()), &md, false).unwrap();
            let mut out = src.clone();
            out.replace_range(plan.range, &plan.replacement);
            assert_eq!(out, format!("abc{nl}{nl}{nl}"));
            assert_eq!(plan.selection.head, out.len());
        }
        // 非空段落后的手动 `\` 硬换行删除 `x` 时不误删 `\`。
        let manual = "abc\n\\\nx";
        let md = Markdown::parse(manual);
        let plan = plan_erase(manual, Selection::caret(manual.len()), &md, false).unwrap();
        let mut out = manual.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        assert_eq!(out, "abc\n\\\n");
    }

    #[test]
    fn backspace_inside_rule_never_swallows_two_chars_while_preserving_empty_bold_and_real_lists() {
        // 1. `* * * *` / `- - - -` 在偏移 2（假列表前缀后）退格仅回退单个字符（返回 None 走默认字素删除）。
        for rule in ["* * * *", "- - - -", "> * * * *"] {
            let at = rule.len() - 5;
            let md = Markdown::parse_live(rule, crate::MarkdownOptions::all(), None);
            assert!(
                plan_erase(rule, Selection::caret(at), &md, false).is_none(),
                "`{rule}` 在偏移 {at} 退格不应整段吞删前缀"
            );
        }

        // 2. 分割线内部 `* ** *`（偏移 3）、`***`（偏移 1）与 `___`（偏移 1）仅删除单个字符，不触发成对自动消除。
        for (rule, at) in [("* ** *", 3), ("***", 1), ("___", 1)] {
            let md = Markdown::parse_live(rule, crate::MarkdownOptions::all(), None);
            let plan = plan_erase(rule, Selection::caret(at), &md, false);
            assert!(
                plan.as_ref().is_none_or(|p| p.range == (at - 1..at)
                    && p.replacement.is_empty()
                    && p.selection == Selection::caret(at - 1)),
                "`{rule}` 在偏移 {at} 退格应仅删单个符号: plan={plan:?}"
            );
        }

        // 3. 真实前置列表标记 `1. - - -` 在偏移 3 退格仍正常剥离 `1. `。
        let ol_rule = "1. - - -";
        let md_ol = Markdown::parse_live(ol_rule, crate::MarkdownOptions::all(), None);
        let plan_ol = plan_erase(ol_rule, Selection::caret(3), &md_ol, false)
            .expect("真实有序列表标记后应保留退格剥离");
        assert_eq!(plan_ol.range, 0..3);
        assert_eq!(plan_ol.replacement, "");

        // 4. 编辑态空加粗 `****`（偏移 2）被守护掩码，不是 Rule，仍正常成对消除。
        let empty_bold = "****";
        let md_bold = Markdown::parse_live(empty_bold, crate::MarkdownOptions::all(), Some(0));
        let plan_bold = plan_erase(empty_bold, Selection::caret(2), &md_bold, false)
            .expect("编辑态空加粗应保持成对退格消除");
        assert_eq!(plan_bold.range, 0..4);
        assert_eq!(plan_bold.replacement, "");
    }

    #[test]
    fn lazy_continuation_empty_erase_normalizes_prefix_across_all_containers_and_inputs() {
        let md_opts = MarkdownOptions::all();
        let apply = |src: &str, plan: EditPlan| -> (String, Selection) {
            let mut out = src.to_owned();
            out.replace_range(plan.range, &plan.replacement);
            (out, plan.selection)
        };

        // 1. 无序列表 8 行懒续行：Backspace 删空第 2 行，单次原子编辑补齐当前行与剩余懒续行 `"  "`。
        let ul = "- a\na\na\na\na\na\na\na";
        let md_ul = Markdown::parse_with(ul, md_opts);
        let p_ul = plan_erase_with(ul, Selection::caret(5), &md_ul, false, EditOptions::default())
            .expect("无序列表懒续行删空应生成原子前缀补齐计划");
        let (out_ul, sel_ul) = apply(ul, p_ul);
        assert_eq!(out_ul, "- a\n  \n  a\n  a\n  a\n  a\n  a\n  a");
        assert_eq!(sel_ul, Selection::caret("- a\n  ".len()));

        // 2. 有序列表懒续行：Delete 删空第 2 行，补齐 `"   "`（3 空格）。
        let ol = "1. a\na\na";
        let md_ol = Markdown::parse_with(ol, md_opts);
        let p_ol = plan_erase_with(ol, Selection::caret(5), &md_ol, true, EditOptions::default())
            .expect("有序列表懒续行前向 Delete 应补齐 3 空格");
        let (out_ol, sel_ol) = apply(ol, p_ol);
        assert_eq!(out_ol, "1. a\n   \n   a");
        assert_eq!(sel_ol, Selection::caret("1. a\n   ".len()));

        // 3. GFM 任务列表懒续行：补齐 2 空格（绝非 6 空格，防止后续行被 CommonMark 误判为缩进代码块）。
        let task = "- [ ] a\na\na";
        let md_task = Markdown::parse_with(task, md_opts);
        let p_task = plan_erase_word_with(
            task,
            Selection::caret(9),
            &md_task,
            false,
            EditOptions::default(),
        )
        .expect("GFM 任务列表懒续行词删应补齐 2 空格");
        let (out_task, sel_task) = apply(task, p_task);
        assert_eq!(out_task, "- [ ] a\n  \n  a");
        assert_eq!(sel_task, Selection::caret("- [ ] a\n  ".len()));
        let reparsed_task = Markdown::parse_with(&out_task, md_opts);
        assert!(
            reparsed_task.code_blocks.is_empty(),
            "任务列表补齐 2 空格后不得产生缩进代码块: {:?}",
            reparsed_task.code_blocks
        );
        assert_eq!(reparsed_task.items.len(), 1);

        // 4. 引用块懒续行：选区删除/剪切（plan_selection_erase）单步补齐 `"> "`。
        let quote = "> a\na\na\na";
        let md_q = Markdown::parse_with(quote, md_opts);
        let p_q = plan_selection_erase(
            quote,
            Selection { anchor: 4, head: 5 },
            &md_q,
            EditOptions::default(),
            "",
        )
        .expect("引用块懒续行选区删切应补齐 > ");
        let (out_q, sel_q) = apply(quote, p_q);
        assert_eq!(out_q, "> a\n> \n> a\n> a");
        assert_eq!(sel_q, Selection::caret("> a\n> ".len()));

        // 5. GitHub Alert 懒续行：删空第 3 行后仍保持单个 Alert，不退化为普通引用块。
        let alert = "> [!NOTE]\n> a\na\na\na";
        let md_a = Markdown::parse_with(alert, md_opts);
        let p_a = plan_erase_with(alert, Selection::caret(15), &md_a, false, EditOptions::default())
            .expect("Alert 懒续行删空应补齐 > ");
        let (out_a, sel_a) = apply(alert, p_a);
        assert_eq!(out_a, "> [!NOTE]\n> a\n> \n> a\n> a");
        assert_eq!(sel_a, Selection::caret("> [!NOTE]\n> a\n> ".len()));
        let reparsed_a = Markdown::parse_with(&out_a, md_opts);
        assert_eq!(reparsed_a.alerts.len(), 1);
        assert_eq!(reparsed_a.quotes.len(), 1);

        // 6. 嵌套组合容器：双层引用、Alert 内任务列表、列表内引用、混合前缀+懒续行。
        let nested_q = "> > a\n> a\n> a";
        let md_nq = Markdown::parse_with(nested_q, md_opts);
        let (out_nq, _) = apply(
            nested_q,
            plan_erase_with(nested_q, Selection::caret(9), &md_nq, false, EditOptions::default())
                .expect("双层引用懒续行应补齐 > > "),
        );
        assert_eq!(out_nq, "> > a\n> > \n> > a");

        let alert_task = "> [!TIP]\n> - [ ] a\n> a\n> a";
        let md_at = Markdown::parse_with(alert_task, md_opts);
        let (out_at, _) = apply(
            alert_task,
            plan_erase_with(alert_task, Selection::caret(22), &md_at, false, EditOptions::default())
                .expect("Alert 内任务列表懒续行应补齐 >   "),
        );
        assert_eq!(out_at, "> [!TIP]\n> - [ ] a\n>   \n>   a");

        let list_quote = "- > a\n  a\n  a";
        let md_lq = Markdown::parse_with(list_quote, md_opts);
        let (out_lq, _) = apply(
            list_quote,
            plan_erase_with(list_quote, Selection::caret(9), &md_lq, false, EditOptions::default())
                .expect("列表内引用懒续行应补齐   > "),
        );
        assert_eq!(out_lq, "- > a\n  > \n  > a");

        let mixed = "> a\n> a\na\na";
        let md_mix = Markdown::parse_with(mixed, md_opts);
        let (out_mix, _) = apply(
            mixed,
            plan_erase_with(mixed, Selection::caret(7), &md_mix, false, EditOptions::default())
                .expect("前驱带 > 但后续存在懒续行时应一并补齐后续行"),
        );
        assert_eq!(out_mix, "> a\n> \n> a\n> a");

        // 7. 边界守卫：未删空正文、选区覆写非空文本、后续兄弟项不被误改。
        let partial = "- a\nab\na";
        let md_part = Markdown::parse_with(partial, md_opts);
        let (out_part, _) = apply(
            partial,
            plan_erase_with(partial, Selection::caret(6), &md_part, false, EditOptions::default())
                .unwrap(),
        );
        assert_eq!(out_part, "- a\na\na");

        let overwrite = "> a\na\na";
        let md_ow = Markdown::parse_with(overwrite, md_opts);
        assert!(
            plan_selection_erase(
                overwrite,
                Selection { anchor: 4, head: 5 },
                &md_ow,
                EditOptions::default(),
                "b",
            )
            .is_none(),
            "选区键入非空字符覆写时不应触发懒续行前缀重写"
        );

        let with_sibling = "- a\na\na\n- b";
        let md_sib = Markdown::parse_with(with_sibling, md_opts);
        let (out_sib, _) = apply(
            with_sibling,
            plan_erase_with(
                with_sibling,
                Selection::caret(5),
                &md_sib,
                false,
                EditOptions::default(),
            )
            .expect("同段懒续行补齐应在下一兄弟列表项前停止"),
        );
        assert_eq!(out_sib, "- a\n  \n  a\n- b");
    }

    #[test]
    fn table_adjacent_paragraph_backspace_and_preceding_delete_match_typora() {
        let md_opts = MarkdownOptions::all();
        let edit_opts = EditOptions {
            inline_math: true,
            ..EditOptions::default()
        };
        let apply = |src: &str, plan: EditPlan| -> (String, usize) {
            let mut out = src.to_owned();
            out.replace_range(plan.range, &plan.replacement);
            (out, plan.selection.head)
        };

        // 1. 表后常规空行分隔的多行含 `|` 段落行首 Backspace → 整段并入末格，光标位于 `2|hello`。
        let std_doc = "| A | B |\n| --- | --- |\n| 1 | 2 |\n\nhello|x\nworld\n\nnext";
        let md_std = Markdown::parse_with(std_doc, md_opts);
        let at_hello = std_doc.find("hello").unwrap();
        let p_std = plan_erase_with(std_doc, Selection::caret(at_hello), &md_std, false, edit_opts.clone())
            .expect("表后段落行首退格应并入末格");
        let (out_std, caret_std) = apply(std_doc, p_std);
        assert_eq!(
            out_std,
            "| A | B |\n| --- | --- |\n| 1 | 2hello\\|x<br>world |\n\nnext"
        );
        assert_eq!(&out_std[caret_std - 1..caret_std + 5], "2hello");

        // 2. 无空行紧邻最简表格的段落行首 Backspace → 并入末格。
        let tight_doc = "a | b\n- | -\n1 | 2\n紧邻段落";
        let md_tight = Markdown::parse_with(tight_doc, md_opts);
        let at_tight = tight_doc.find("紧邻段落").unwrap();
        let p_tight = plan_erase_with(
            tight_doc,
            Selection::caret(at_tight),
            &md_tight,
            false,
            edit_opts.clone(),
        )
        .expect("无空行紧邻表格段落行首退格应并入末格");
        let (out_tight, caret_tight) = apply(tight_doc, p_tight);
        assert_eq!(out_tight, "a | b\n- | -\n1 | 2紧邻段落");
        assert_eq!(&out_tight[..caret_tight], "a | b\n- | -\n1 | 2");

        // 3. 引用块内表后段落（含软折行）行首 Backspace → 并入引用内表格末格。
        let q_doc = "> | A | B |\n> | --- | --- |\n> | 1 | 2 |\n>\n> line1\n> line2\n>\n> tail";
        let md_q = Markdown::parse_with(q_doc, md_opts);
        let at_q = q_doc.find("line1").unwrap();
        let p_q = plan_erase_with(q_doc, Selection::caret(at_q), &md_q, false, edit_opts.clone())
            .expect("引用内表后段落退格应并入末格");
        let (out_q, caret_q) = apply(q_doc, p_q);
        assert_eq!(
            out_q,
            "> | A | B |\n> | --- | --- |\n> | 1 | 2line1<br>line2 |\n>\n> tail"
        );
        assert_eq!(&out_q[caret_q - 1..caret_q + 5], "2line1");

        // 4. 表后欠列末行并入最后一列。
        let short_doc = "| A | B | C |\n| --- | --- | --- |\n| 1 |\n\nmerged";
        let md_short = Markdown::parse_with(short_doc, md_opts);
        let at_short = short_doc.find("merged").unwrap();
        let p_short = plan_erase_with(
            short_doc,
            Selection::caret(at_short),
            &md_short,
            false,
            edit_opts.clone(),
        )
        .unwrap();
        let (out_short, caret_short) = apply(short_doc, p_short);
        assert_eq!(
            crate::Table::parse(&out_short).unwrap().rows[1],
            vec!["1", "", "merged"]
        );
        assert_eq!(&out_short[caret_short..caret_short + 6], "merged");

        // 5. 表后标题/列表项先按既有规则降级/解包，再按一次 Backspace 才并入末格。
        let heading_after = "| A | B |\n| --- | --- |\n| 1 | 2 |\n\n# 标题";
        let md_h = Markdown::parse_with(heading_after, md_opts);
        let at_h = heading_after.find("标题").unwrap();
        let p_h1 = plan_erase_with(heading_after, Selection::caret(at_h), &md_h, false, edit_opts.clone())
            .unwrap();
        let (out_h1, c_h1) = apply(heading_after, p_h1);
        assert_eq!(out_h1, "| A | B |\n| --- | --- |\n| 1 | 2 |\n\n标题");
        let md_h2 = Markdown::parse_with(&out_h1, md_opts);
        let p_h2 =
            plan_erase_with(&out_h1, Selection::caret(c_h1), &md_h2, false, edit_opts.clone())
                .unwrap();
        let (out_h2, _) = apply(&out_h1, p_h2);
        assert_eq!(out_h2, "| A | B |\n| --- | --- |\n| 1 | 2标题 |");

        // 6. 表前空段按 Delete → 删除空段且光标精准落入 `(0, 0)` 正文起点；非空段行尾 Delete 无操作。
        let empty_before = "\n\n| A | B |\n| --- | --- |\n| 1 | 2 |";
        let md_eb = Markdown::parse_with(empty_before, md_opts);
        let p_eb = plan_erase_with(empty_before, Selection::caret(0), &md_eb, true, edit_opts.clone())
            .unwrap();
        let (out_eb, c_eb) = apply(empty_before, p_eb);
        assert_eq!(out_eb, "| A | B |\n| --- | --- |\n| 1 | 2 |");
        assert_eq!(c_eb, out_eb.find('A').unwrap());

        let mid_empty = "prev\n\n\n| A | B |\n| --- | --- |\n| 1 | 2 |";
        let md_me = Markdown::parse_with(mid_empty, md_opts);
        let p_me = plan_erase_with(mid_empty, Selection::caret(6), &md_me, true, edit_opts.clone())
            .unwrap();
        let (out_me, c_me) = apply(mid_empty, p_me);
        assert_eq!(out_me, "prev\n\n| A | B |\n| --- | --- |\n| 1 | 2 |");
        assert_eq!(c_me, out_me.find('A').unwrap());

        let non_empty_before = "prev\n\n| A | B |\n| --- | --- |\n| 1 | 2 |";
        let md_neb = Markdown::parse_with(non_empty_before, md_opts);
        let p_neb = plan_erase_with(
            non_empty_before,
            Selection::caret(4),
            &md_neb,
            true,
            edit_opts.clone(),
        )
        .unwrap();
        let (out_neb, c_neb) = apply(non_empty_before, p_neb);
        assert_eq!(out_neb, non_empty_before);
        assert_eq!(c_neb, 4);

        // 7. 跨表格边界选区经 `plan_selection_erase` 删除与覆写均保护表格结构。
        let cross_doc = "pre text\n\n| A | B |\n| --- | --- |\n| 1 | 2 |";
        let md_cross = Markdown::parse_with(cross_doc, md_opts);
        let s = cross_doc.find("text").unwrap();
        let e = cross_doc.find('A').unwrap() + 1;
        let p_cross = plan_selection_erase(
            cross_doc,
            Selection { anchor: s, head: e },
            &md_cross,
            edit_opts.clone(),
            "Z",
        )
        .unwrap();
        let (out_cross, c_cross) = apply(cross_doc, p_cross);
        assert_eq!(out_cross, "pre Z\n\n|  | B |\n| --- | --- |\n| 1 | 2 |");
        assert_eq!(c_cross, s + 1);

        // 8. 回归：不同容器边界绝不跨容器并入嵌套表格（顶层段落不并入引用/列表内表格，外层引用不并入深层引用表格）。
        let top_after_quote_tbl = "> | A | B |\n> | --- | --- |\n> | 1 | 2 |\n\n顶层段落";
        let md_taq = Markdown::parse_with(top_after_quote_tbl, md_opts);
        let at_taq = top_after_quote_tbl.find("顶层段落").unwrap();
        let p_taq = plan_erase_with(
            top_after_quote_tbl,
            Selection::caret(at_taq),
            &md_taq,
            false,
            edit_opts.clone(),
        )
        .unwrap();
        let (out_taq, _) = apply(top_after_quote_tbl, p_taq);
        assert_eq!(out_taq, top_after_quote_tbl, "顶层段落不应跨容器并入引用内表格");

        let top_after_list_tbl = "- | A | B |\n  | --- | --- |\n  | 1 | 2 |\n\n顶层段落";
        let md_tal = Markdown::parse_with(top_after_list_tbl, md_opts);
        let at_tal = top_after_list_tbl.find("顶层段落").unwrap();
        let p_tal = plan_erase_with(
            top_after_list_tbl,
            Selection::caret(at_tal),
            &md_tal,
            false,
            edit_opts.clone(),
        )
        .unwrap();
        let (out_tal, _) = apply(top_after_list_tbl, p_tal);
        assert_eq!(out_tal, top_after_list_tbl, "顶层段落不应跨容器并入列表内表格");
    }
}
