//! 退格与前向删除：成对定界符消除、字素边界剥离与块首标记退回。

use unicode_segmentation::UnicodeSegmentation;

use super::{
    EditOptions, EditPlan, apply_renumber_tail, count_blank_lines_before, edit, effective_newline,
    replace,
};
use crate::list::ops::{
    plan_collapse_empty_paragraph_between_lists, plan_continuation_backspace, plan_empty_item_enter,
    plan_empty_quote_enter, plan_forward_delete_into_list_item,
};
use crate::list::{
    ListItemPosition, classify_list_item_position, is_pure_quote_blank_line, quote_depth_of,
};
use crate::{
    BlockKind, Markdown, OrderedListStyle, Selection, dedent_line_with, parse_prefix,
    word_boundary_in_str,
};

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
        return Some(replace(r, ""));
    }
    if let Some(body) = md.front_matter_body() {
        let content = &text[body.clone()];
        let end = body.start
            + content
                .strip_suffix("\r\n")
                .or_else(|| content.strip_suffix('\n'))
                .unwrap_or(content)
                .len();
        if (!forward && at == body.start) || (forward && at == end) {
            // 空块整体删除；非空块边缘保护隐藏围栏。
            return Some(if end == body.start {
                edit(md.front_matter.clone()?, "", 0)
            } else {
                edit(at..at, "", at)
            });
        }
    }
    let in_code_block = md
        .code_block_at(at)
        .or_else(|| at.checked_sub(1).and_then(|p| md.code_block_at(p)))
        .is_some_and(|b| {
            if b.content.is_empty() {
                b.fenced && b.close_line.is_some() && at == b.content.start
            } else {
                b.content.start <= at && at <= b.editable_content_end(text)
            }
        });
    let on_rule = !in_code_block
        && md
            .blocks
            .iter()
            .any(|b| b.kind == BlockKind::Rule && b.range.start <= at && at < b.range.end);
    let before = &text[..at];
    let after = &text[at..];
    if !forward {
        // 代码块内部与水平分割线（如 `* * * *` / `***` / `___`）禁用 Markdown 成对符号自动消除，
        // 避免退格一次吞掉两个字符（编辑态 `****` 已被守护掩码，不是 Rule，仍正常成对消除）。
        if !in_code_block && !on_rule && opts.effective_auto_pair_markdown() {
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
        if let Some(code) = md.code_blocks.iter().find(|b| {
            b.fenced
                && b.close_line.is_some()
                && at >= b.content.start
                && at <= b.content.end
        }) {
            let content_end = code.editable_content_end(text);
            if at == content_end {
                if md.is_single_empty_code_body(code, &text[code.content.clone()]) {
                    return Some(replace(code.range.clone(), ""));
                }
                return Some(edit(at..at, "", at));
            }
            // 嵌套围栏代码块行尾按前向 Delete：一步删除换行及下一行隐藏容器前缀，防止把隐藏缩进拼入当前行。
            let cur_ls = before.rfind('\n').map_or(0, |i| i + 1);
            let cur_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
            let cur_le = cur_ls + text[cur_ls..cur_raw_end].trim_end_matches('\r').len();
            if at == cur_le && cur_raw_end < content_end {
                let next_ls = cur_raw_end + 1;
                if next_ls <= content_end {
                    let next_raw_end = text[next_ls..]
                        .find('\n')
                        .map_or(text.len(), |i| next_ls + i);
                    let next_le =
                        next_ls + text[next_ls..next_raw_end].trim_end_matches('\r').len();
                    let next_content_start = md.code_line_content_start(code, next_ls, next_le);
                    if next_content_start > next_ls {
                        return Some(edit(at..next_content_start, "", at));
                    }
                }
            }
        }
        let in_verbatim = in_code_block
            || md.front_matter.as_ref().is_some_and(|b| b.contains(&at))
            || md.html_block_at(at).is_some()
            || md
                .math
                .iter()
                .any(|m| m.kind == crate::MathKind::Display && m.range.start <= at && at <= m.range.end);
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
            // 1. 空段前向删除：与 Backspace 对称，按 `\n\n` 精确消除 1 个可见空段。
            if at == start && line.is_empty() {
                if !after_nl.is_empty() {
                    let nl_len = after_nl.len();
                    let mut nl_count = 0usize;
                    let mut scan = at;
                    while text[scan..].starts_with(after_nl) {
                        nl_count += 1;
                        scan += nl_len;
                    }
                    if nl_count == 3 && scan < text.len() {
                        return Some(edit(at..at + nl_len * 3, "", at));
                    }
                    if nl_count >= 2 {
                        return Some(edit(at..at + nl_len * 2, "", at));
                    }
                    if after == after_nl {
                        let before_nl = if before.ends_with("\r\n") {
                            "\r\n"
                        } else if before.ends_with('\n') {
                            "\n"
                        } else {
                            ""
                        };
                        if !before_nl.is_empty()
                            && before.ends_with(&before_nl.repeat(2))
                        {
                            let cut_start = at - before_nl.len() * 2;
                            return Some(edit(cut_start..at + nl_len, "", cut_start));
                        }
                        return Some(edit(at..at, "", at));
                    }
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
                    // 文末空行段：单换行不删；2–3 换行消去文末唯一空段；4+ 换行仅消去 1 个空段。
                    if nl_count == 1 {
                        return Some(edit(at..at, "", at));
                    }
                    if nl_count <= 3 {
                        return Some(edit(at..text.len(), "", at));
                    }
                    return Some(edit(at..at + nl_len * 2, "", at));
                }
                if nl_count >= 4 {
                    // 段间存在至少 1 个可见空段：仅消去 1 个空段（`\n\n`），保留剩余段间分隔。
                    return Some(edit(at..at + nl_len * 2, "", at));
                }
                // 跨单换行或段间隐藏分隔（2–3 换行）进入下一非空块：
                let next_start = scan;
                let next_raw_end = text[next_start..]
                    .find('\n')
                    .map_or(text.len(), |i| next_start + i);
                let next_line = text[next_start..next_raw_end].trim_end_matches('\r');
                let next_line_end = next_start + next_line.len();

                // 保护不可合并的原子块（代码块 / 表格 / 块级公式 / HTML 块 / FrontMatter）。
                let next_is_atomic = md.code_block_at(next_start).is_some()
                    || md.html_block_at(next_start).is_some()
                    || md
                        .tables
                        .iter()
                        .any(|t| t.start <= next_start && next_start < t.end)
                    || md
                        .math
                        .iter()
                        .any(|m| m.kind == crate::MathKind::Display && m.range.start <= next_start && next_start < m.range.end)
                    || md
                        .front_matter
                        .as_ref()
                        .is_some_and(|f| f.start <= next_start && next_start < f.end);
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
        let cur_ls = before.rfind('\n').map_or(0, |i| i + 1);
        let cur_line_no_cr = text[cur_ls..]
            .split('\n')
            .next()
            .unwrap_or("")
            .trim_end_matches('\r');
        let cur_le = cur_ls + cur_line_no_cr.len();
        if let Some(code) = md.code_blocks.iter().find(|b| {
            b.fenced
                && b.close_line.is_some()
                && at >= b.content.start
                && at <= b.content.end
        }) {
            let content_start = md.code_line_content_start(code, cur_ls, cur_le);
            if at == code.content.start || (cur_ls == code.content.start && at <= content_start) {
                if md.is_single_empty_code_body(code, &text[code.content.clone()]) {
                    return Some(replace(code.range.clone(), ""));
                }
                return Some(edit(at..at, "", at));
            }
            // 嵌套围栏代码块第 2+ 行可见行首按 Backspace：一步同时删除前导换行与本行隐藏容器前缀，
            // 避免列表/引用隐藏缩进空格导致删除单个空行或合并上一行需要按多次 Backspace。
            if cur_ls > code.content.start && at <= content_start && content_start > cur_ls {
                let before_line = &text[..cur_ls];
                let cut_start = if before_line.ends_with("\r\n") {
                    cur_ls - 2
                } else if before_line.ends_with('\n') {
                    cur_ls - 1
                } else {
                    cur_ls
                };
                return Some(edit(cut_start..content_start, "", cut_start));
            }
        }
        // 代码块正文内禁用列表/引用/标题前缀剥离及 `\n\n` 双换行合并，退格严格只删单个字素或换行符。
        if !in_code_block {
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
                // 任务列表项正文起点退格：第 1 步剥离复选框（`[ ] ` / `[x] ` / 裸 `[ ]`）退化为普通无序项。
                if let Some(task) = p.task
                    && at == start + p.body_start()
                {
                    return Some(replace(at - task.byte_len..at, ""));
                }
                if at == start + p.content {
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
                        let is_empty_item = p.is_empty_item(line_no_cr);
                        match classify_list_item_position(text, start, opts.indent) {
                            Some(ListItemPosition::NonFirst {
                                prev_content_indent,
                            }) => {
                                if is_empty_item && start > 0 {
                                    // 空非首项：直接删除整行（含紧邻单个隐藏空行或引用分隔行）回到上一项行尾并重排后续编号。
                                    let before_line = &text[..start];
                                    let mut cut_start = if before_line.ends_with("\r\n\r\n") {
                                        start - 4
                                    } else if before_line.ends_with("\n\n") {
                                        start - 2
                                    } else if before_line.ends_with("\r\n") {
                                        start - 2
                                    } else if before_line.ends_with('\n') {
                                        start - 1
                                    } else {
                                        start
                                    };
                                    if !p.quote.is_empty() && cut_start > 0 {
                                        let prev_ls = before_line[..cut_start]
                                            .rfind('\n')
                                            .map_or(0, |i| i + 1);
                                        let prev_l = before_line[prev_ls..cut_start]
                                            .trim_end_matches('\r');
                                        if is_pure_quote_blank_line(prev_l)
                                            && quote_depth_of(prev_l) == p.quote_depth()
                                            && prev_ls > 0
                                        {
                                            let sep_cut = if before_line[..prev_ls].ends_with("\r\n")
                                            {
                                                prev_ls - 2
                                            } else if before_line[..prev_ls].ends_with('\n') {
                                                prev_ls - 1
                                            } else {
                                                prev_ls
                                            };
                                            cut_start = sep_cut;
                                        }
                                    }
                                    let mut plan = edit(cut_start..line_end, "", cut_start);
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
                                let replace_from = start + p.quote.len();
                                let new_caret = replace_from + prev_content_indent.len();
                                let mut plan =
                                    edit(replace_from..at, prev_content_indent, new_caret);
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
                            Some(ListItemPosition::NestedFirst) => {
                                if let Some(outdented) =
                                    crate::plan_list_outdent(text, sel, opts.indent, opts.ol_style)
                                {
                                    return Some(EditPlan {
                                        range: outdented.range,
                                        replacement: outdented.replacement,
                                        selection: outdented.selection,
                                        expand_owner: None,
                                    });
                                }
                            }
                            _ => {}
                        }
                        // 顶层/引用内一级空列表项：统一退出至可见空段，防止光标落入隐藏分隔空行。
                        if is_empty_item
                            && let Some(plan) = plan_empty_item_enter(
                                text,
                                sel,
                                opts.clone(),
                                effective_newline(text, opts.default_line_ending),
                            )
                        {
                            return Some(plan);
                        }
                        if let Some((pos, n)) = dedent_line_with(line_no_cr, start, opts.indent) {
                            return Some(edit(pos..pos + n, "", at - n));
                        }
                        let mut plan = replace(at - p.marker.len()..at, "");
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
                                    if quote_depth_of(prev2_line) >= p.quote_depth()
                                        && !is_pure_quote_blank_line(prev2_line)
                                    {
                                        return Some(edit(prev2_end..line_end, "", prev2_end));
                                    }
                                } else if !is_pure_quote_blank_line(prev_line) {
                                    return Some(edit(prev_end..line_end, "", prev_end));
                                }
                            }
                        }
                        if let Some(plan) = plan_empty_quote_enter(
                            text,
                            sel,
                            effective_newline(text, opts.default_line_ending),
                        ) {
                            return Some(plan);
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
            // Typora 1.14.9 `\n\n` 空段退格（含水平分割线清理与对称双换行逐个递减）。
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
                    let double_before =
                        before.len() >= nl_len * 2 && before.ends_with(&before_nl.repeat(2));

                    if double_before {
                        // 若上一非空块是水平分割线 `---`，退格直接删除分割线及其分隔换行。
                        let prev_block_end = before.len() - nl_len * 2;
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
                        let del_end = if !after_nl.is_empty() && after == after_nl {
                            at + after_nl.len()
                        } else {
                            at
                        };
                        let del_start = at - nl_len * 2;
                        // 上方紧邻围栏代码块 / 表格 / 块级公式 / HTML 块 / Setext 标题：
                        // 删除当前空段后，将光标精准落入上方块末可编辑位置（绝不落在隐藏围栏/下划线行）。
                        if prev_block_end > 0 {
                            let prev_probe = prev_block_end - 1;
                            if let Some(cb) = md.code_block_at(prev_probe).filter(|b| b.fenced) {
                                let caret = cb.editable_content_end(text);
                                return Some(edit(del_start..del_end, "", caret));
                            }
                            if let Some(m) = md.math.iter().find(|m| {
                                m.kind == crate::MathKind::Display
                                    && m.range.start <= prev_probe
                                    && prev_probe < m.range.end
                            }) {
                                let caret = text
                                    .get(m.content.clone())
                                    .map_or(m.content.start, |s| {
                                        m.content.start
                                            + s.strip_suffix("\r\n")
                                                .or_else(|| s.strip_suffix('\n'))
                                                .unwrap_or(s)
                                                .len()
                                    });
                                return Some(edit(del_start..del_end, "", caret));
                            }
                            if let Some(tbl) = md
                                .tables
                                .iter()
                                .find(|t| t.start <= prev_probe && prev_probe < t.end)
                            {
                                let spans = crate::Table::raw_cell_spans(&text[tbl.clone()]);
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
                        // 标准 `\n\n` 空段：单次退格精确移除 1 个可见空段，无论段间还是文末。
                        return Some(edit(del_start..del_end, "", del_start));
                    }
                }
            }
            // 非空块首行行首退格：处理块间分隔换行（含外部奇数 3 换行）与上方原子块/分割线/Setext 标题。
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
                    if nl_count == 2 || nl_count == 3 {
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
                            // 保护上方原子块（围栏代码块 / 块级公式 / 表格 / HTML 块）：不破坏其闭合围栏或表格行，移入块末。
                            if let Some(cb) = md.code_block_at(prev_probe).filter(|b| b.fenced) {
                                let caret = cb.editable_content_end(text);
                                return Some(edit(at..at, "", caret));
                            }
                            if let Some(m) = md.math.iter().find(|m| {
                                m.kind == crate::MathKind::Display
                                    && m.range.start <= prev_probe
                                    && prev_probe < m.range.end
                            }) {
                                let caret = text
                                    .get(m.content.clone())
                                    .map_or(m.content.start, |s| {
                                        m.content.start
                                            + s.strip_suffix("\r\n")
                                                .or_else(|| s.strip_suffix('\n'))
                                                .unwrap_or(s)
                                                .len()
                                    });
                                return Some(edit(at..at, "", caret));
                            }
                            if let Some(tbl) = md
                                .tables
                                .iter()
                                .find(|t| t.start <= prev_probe && prev_probe < t.end)
                            {
                                let spans = crate::Table::raw_cell_spans(&text[tbl.clone()]);
                                let caret = spans
                                    .last()
                                    .and_then(|row| row.last())
                                    .map_or(scan, |rel| tbl.start + rel.end);
                                return Some(edit(at..at, "", caret));
                            }
                            if md.html_block_at(prev_probe).is_some() {
                                return Some(edit(at..at, "", scan));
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
                            // 0 个可见空段（2 换行或外部奇数 3 换行）：合并到上一段末尾。
                            return Some(replace(scan..at, ""));
                        }
                        // 文档头部 2–3 换行（1 个可见空段）：移除 2 换行。
                        return Some(replace(at - nl_len * 2..at, ""));
                    }
                    if nl_count >= 4 {
                        // 段间存在空段：单次退格消除紧邻前方的 1 个可见空段（`\n\n`）。
                        return Some(replace(at - nl_len * 2..at, ""));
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
        return Some(replace(span.owner.clone(), ""));
    }
    let n = if forward {
        after.graphemes(true).next()?
    } else {
        before.graphemes(true).next_back()?
    }
    .len();
    // 删空段首 `\` 硬换行后的唯一正文行时，同步回收孤立 `\` 还原为干净的软换行空行（避免残留字面 `\`）。
    if !forward && at >= n {
        let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let line_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let in_literal = md.code_block_at(at).is_some()
            || md.front_matter.as_ref().is_some_and(|b| b.contains(&at))
            || md.html_block_at(at).is_some();
        if !in_literal
            && at - n >= line_start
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
    Some(replace(if forward { at..at + n } else { at - n..at }, ""))
}

pub fn plan_backspace(text: &str, sel: Selection, md: &Markdown) -> Option<EditPlan> {
    plan_erase(text, sel, md, false)
}

pub fn plan_delete(text: &str, sel: Selection, md: &Markdown) -> Option<EditPlan> {
    plan_erase(text, sel, md, true)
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
        return Some(replace(r, ""));
    }
    let at = r.start;
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[line_start..line_raw_end].trim_end_matches('\r');
    let line_end = line_start + line.len();
    let code_at = md
        .code_block_at(at)
        .or_else(|| at.checked_sub(1).and_then(|p| md.code_block_at(p)))
        .filter(|b| b.fenced && at >= b.content.start && at <= b.content.end);
    let in_literal = code_at.is_some()
        || md.code_block_at(at).is_some()
        || md.front_matter.as_ref().is_some_and(|b| b.contains(&at))
        || md.html_block_at(at).is_some();
    let min_col = if let Some(code) = code_at {
        md.code_line_content_start(code, line_start, line_end)
    } else if in_literal {
        line_start
    } else {
        md.live_content_start(line_start, line)
    };

    if !forward {
        if at <= min_col {
            return plan_erase_with(text, sel, md, false, opts);
        }
        let target = word_boundary_in_str(text, at, false).max(min_col);
        if target < at {
            return Some(replace(target..at, ""));
        }
        plan_erase_with(text, sel, md, false, opts)
    } else {
        if at >= line_end {
            return plan_erase_with(text, sel, md, true, opts);
        }
        let target = word_boundary_in_str(text, at, true).min(line_end);
        if target > at {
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
}
