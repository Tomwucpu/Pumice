//! 回车分块、原子锁定围栏/公式/YAML/分割线/TOC/表格、列表续写与退出容器规则。

use super::{EditOptions, EditPlan, apply_renumber_tail, edit, effective_newline, replace};
use crate::{
    Continuation, IndentOptions, LinePrefix, Markdown, OrderedListStyle, Selection,
    continuation_with_style, dedent_line_with, format_ol_prefix, parse_prefix,
};

/// 判断紧随当前行 `line_end` 之后的下一行是否存在非空内容（用于决定锁定块后是否补空行分隔）。
fn next_line_is_non_empty(text: &str, line_end: usize) -> bool {
    let rest = &text[line_end..];
    let Some(after_nl) = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')) else {
        return false;
    };
    let next_end = after_nl.find('\n').unwrap_or(after_nl.len());
    !after_nl[..next_end].trim().is_empty()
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

/// 解析待提交的代码块围栏行（0–3 空格 + ≥3 个 `` ` `` / `~` / 中文 `·` + 可选语言 info）。
fn parse_pending_fence_line<'a>(
    line: &'a str,
    remap_cjk: bool,
) -> Option<(&'a str, char, usize, &'a str)> {
    let lead = line.bytes().take_while(|&b| b == b' ').count();
    if lead > 3 {
        return None;
    }
    let rest = &line[lead..];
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
    Some((&line[..lead], ch, count, info.trim()))
}

/// 判断列表项正文是否以任务复选框（`[ ] ` / `[x] ` / `[X] ` 或裸 `[ ]` / `[x]` / `[X]`）开头。
fn is_task_list_body(body: &str) -> bool {
    body.starts_with("[ ] ")
        || body.starts_with("[x] ")
        || body.starts_with("[X] ")
        || matches!(body.trim_end(), "[ ]" | "[x]" | "[X]")
}

/// 按所属列表项前缀构造同级下一个列表项的行首前缀（无序沿用原标记，有序递增/固定 1，任务附加 `[ ] `）。
fn next_list_item_prefix(
    owner: &LinePrefix,
    is_task: bool,
    indent_opts: IndentOptions,
    ol_style: OrderedListStyle,
) -> String {
    let marker = if owner.ordered {
        let next_num = match ol_style {
            OrderedListStyle::Increment => owner.number.unwrap_or(1).saturating_add(1),
            OrderedListStyle::FixedOne => 1,
        };
        if indent_opts.pretty && !indent_opts.size.is_tab() {
            format_ol_prefix(next_num, owner.delimiter, indent_opts)
        } else {
            let pad = owner
                .marker
                .len()
                .saturating_sub(owner.marker.trim_end().len())
                .max(1);
            format!("{next_num}{}{}", owner.delimiter, " ".repeat(pad))
        }
    } else {
        owner.marker.clone()
    };
    let task_suffix = if is_task && !owner.ordered {
        "[ ] "
    } else {
        ""
    };
    format!("{}{}{}{}", owner.quote, owner.indent, marker, task_suffix)
}

/// 解析位于 `item_start` 所在行的所属列表项前缀及其是否为任务列表项。
fn parse_owner_item_at(text: &str, item_start: usize) -> Option<(LinePrefix, bool)> {
    let ls = text[..item_start.min(text.len())]
        .rfind('\n')
        .map_or(0, |i| i + 1);
    let le = text[ls..].find('\n').map_or(text.len(), |i| ls + i);
    let owner_line = text[ls..le].trim_end_matches('\r');
    let owner_pre = parse_prefix(owner_line)?;
    if owner_pre.marker.is_empty() {
        return None;
    }
    let is_task = !owner_pre.ordered && is_task_list_body(&owner_line[owner_pre.content..]);
    Some((owner_pre, is_task))
}

/// 定位当前列表续行（非空续行或 `Shift+Enter` 刚产生的带缩进空续行）所属的最内层列表项。
fn find_owning_list_item(
    text: &str,
    md: &Markdown,
    start: usize,
    line: &str,
    cur_quote: &str,
    cur_indent: &str,
) -> Option<(LinePrefix, bool)> {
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
        && let Some((owner_pre, is_task)) = parse_owner_item_at(text, mark.item.start)
        && owner_pre.quote == cur_quote
    {
        return Some((owner_pre, is_task));
    }

    // 2. 向上扫描兜底：覆盖 `Shift+Enter` 空白续行与异步解析尚未完成时的刚键入续行。
    let cur_indent_cols = crate::list::indent_columns_cm(cur_indent);
    let mut scan = start;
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
        } else {
            return None;
        };
        if prev_rest.trim().is_empty() {
            if prev_rest.is_empty() {
                return None;
            }
            scan = prev_start;
            continue;
        }

        let probe = md.list_probe_offset(prev_start, prev_line);
        let idx = md
            .item_marks
            .partition_point(|mark| mark.item.start <= probe);
        for mark in md.item_marks[..idx].iter().rev() {
            if probe >= mark.item.end {
                continue;
            }
            if let Some((owner_pre, is_task)) = parse_owner_item_at(text, mark.item.start)
                && owner_pre.quote == cur_quote
                && crate::list::indent_columns_cm(&owner_pre.indent) < cur_indent_cols
            {
                return Some((owner_pre, is_task));
            }
        }

        if let Some(prev_pre) = parse_prefix(prev_line)
            && !prev_pre.marker.is_empty()
            && prev_pre.quote == cur_quote
            && crate::list::indent_columns_cm(&prev_pre.indent) < cur_indent_cols
        {
            let is_task = !prev_pre.ordered && is_task_list_body(&prev_line[prev_pre.content..]);
            return Some((prev_pre, is_task));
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
    let (owner_pre, is_task) =
        find_owning_list_item(text, md, start, line, cur_quote, cur_indent)?;
    let next_prefix = next_list_item_prefix(&owner_pre, is_task, opts.indent, opts.ol_style);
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

pub fn plan_enter(text: &str, sel: Selection, md: &Markdown, soft: bool) -> EditPlan {
    plan_enter_with(text, sel, md, soft, EditOptions::default())
}

/// 统一回车编辑规划：覆盖 FrontMatter、代码块缩进继承、围栏/公式/YAML/HR/TOC/表格锁定、列表与标题拆分。
pub fn plan_enter_with(
    text: &str,
    sel: Selection,
    md: &Markdown,
    soft: bool,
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

    // 2. 已闭合代码块正文内部（含 ` ```\n``` ` 空内容块）：继承前导缩进，始终仅插入单个换行。
    let in_closed_code = md
        .code_block_at(at)
        .or_else(|| at.checked_sub(1).and_then(|p| md.code_block_at(p)))
        .is_some_and(|b| {
            if b.fenced && b.close_line.is_none() {
                return false;
            }
            if b.content.is_empty() {
                b.fenced && b.close_line.is_some() && at == b.content.start
            } else {
                b.content.start <= at && at <= b.editable_content_end(text)
            }
        });
    if in_closed_code {
        let indent: String = text[start..at]
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .collect();
        return replace(r, &format!("{nl}{indent}"));
    }

    // 3. 软换行（Shift+Enter）：列表项与列表续行保留内容列缩进，使换行后内容仍归属当前列表项。
    if soft {
        if let Some(prefix) = parse_prefix(line) {
            if !prefix.marker.is_empty() {
                let cont_indent = if opts.indent.size.is_tab() && prefix.indent.contains('\t') {
                    format!("{}{}\t", prefix.quote, prefix.indent)
                } else {
                    format!(
                        "{}{}{}",
                        prefix.quote,
                        prefix.indent,
                        " ".repeat(prefix.marker.len())
                    )
                };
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
        // (a) 围栏代码块锁定（```` ``` ```` / `~~~` / 中文 `···` + 可选语言名）。
        if let Some((indent, ch, count, lang)) =
            parse_pending_fence_line(line, opts.remap_cjk_punctuation)
        {
            // 顶层围栏误带 1–3 个前导空格时归一化到列 0（对标 Typora 1.14.9），
            // 避免把多余空格复制到正文与闭围栏，导致实时与源码模式缩进不一致。
            let in_container = md.quote_depth(start) > 0
                || md.item_depth_on_line(start, line) > 0
                || md.in_footnote_def_block(start);
            let effective_indent = if in_container { indent } else { "" };
            let norm_ch = if ch == '·' { '`' } else { ch };
            let fence: String = std::iter::repeat_n(norm_ch, count).collect();
            let effective_lang = if lang.is_empty() {
                opts.default_code_lang_markdown
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
            } else {
                lang
            };
            let open = format!("{effective_indent}{fence}{effective_lang}");
            let close = format!("{effective_indent}{fence}");
            let sep_after = if next_line_is_non_empty(text, end) {
                nl
            } else {
                ""
            };
            let replacement = format!("{open}{nl}{effective_indent}{nl}{close}{sep_after}");
            let caret = start + open.len() + nl.len() + effective_indent.len();
            return edit(start..line_raw_end, replacement, caret);
        }

        // (b) 块级数学公式 `$$` 锁定。
        let lead = line.bytes().take_while(|&b| b == b' ').count();
        if lead <= 3 && line[lead..].trim_end_matches([' ', '\t']) == "$$" {
            let indent = &line[..lead];
            let sep_after = if next_line_is_non_empty(text, end) {
                nl
            } else {
                ""
            };
            let replacement = format!("{indent}$${nl}{indent}{nl}{indent}$${sep_after}");
            let caret = start + indent.len() + 2 + nl.len() + indent.len();
            return edit(start..line_raw_end, replacement, caret);
        }

        // (c) 首行 YAML Front Matter（`---` 或中文 `———` / `——`）。
        if start == 0
            && (t == "---" || (opts.remap_cjk_punctuation && is_cjk_dash_line(t, 2)))
        {
            let replacement = format!("---{nl}{nl}---");
            return edit(start..line_raw_end, replacement, 3 + nl.len());
        }

        // (d) 非首行水平分割线（`---` / `***` / `___` 或中文 `———`）。
        if start > 0 {
            let prev_non_empty = text[..start]
                .strip_suffix("\r\n")
                .or_else(|| text[..start].strip_suffix('\n'))
                .is_some_and(|before| {
                    let prev_start = before.rfind('\n').map_or(0, |i| i + 1);
                    !before[prev_start..].trim().is_empty()
                });
            if opts.remap_cjk_punctuation && !prev_non_empty && is_cjk_dash_line(t, 3) {
                let replacement = format!("---{nl}{nl}");
                let caret = start + replacement.len();
                return edit(start..line_raw_end, replacement, caret);
            }
            if is_ascii_hr_line(t) {
                return replace(r, &format!("{nl}{nl}"));
            }
        }

        // (e) `[TOC]` / 中文 `【TOC】` 目录块锁定。
        if t.eq_ignore_ascii_case("[toc]")
            || (opts.remap_cjk_punctuation && t.eq_ignore_ascii_case("【toc】"))
        {
            let replacement = format!("[TOC]{nl}{nl}");
            let caret = start + replacement.len();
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

    // 5. 列表与引用续写 / 退出（含列表内 Shift+Enter 续行按 Enter 创建同级下一项）。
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
        let content = &line[pre.content..];
        let task_with_space = content.starts_with("[ ] ")
            || content.starts_with("[x] ")
            || content.starts_with("[X] ");
        let bare_task = matches!(content.trim_end(), "[ ]" | "[x]" | "[X]");
        let empty_task = (task_with_space && content[4..].trim().is_empty()) || bare_task;
        if !pre.has_content || empty_task {
            if !pre.marker.is_empty()
                && !pre.indent.is_empty()
                && let Some(outdented) =
                    crate::plan_list_outdent(text, sel, opts.indent, opts.ol_style)
            {
                return EditPlan {
                    range: outdented.range,
                    replacement: outdented.replacement,
                    selection: outdented.selection,
                    expand_owner: None,
                };
            }
            if let Some((p, n)) = dedent_line_with(line, start, opts.indent) {
                return edit(p..p + n, "", at.saturating_sub(n));
            }
            // 空引用段退出时把前一行的引用分隔符还原为空行。
            if pre.marker.is_empty()
                && let Some(before) = text[..start].strip_suffix(nl)
            {
                let previous_start = before.rfind('\n').map_or(0, |i| i + 1);
                if before[previous_start..].trim_end() == pre.quote.trim_end() {
                    return replace(previous_start..line_raw_end, nl);
                }
            }
            let keep = if pre.marker.is_empty() {
                ""
            } else {
                &pre.quote
            };
            return replace(start..line_raw_end, keep);
        }
        // 已勾选或未勾选的非空任务项在正文起点回车：上方插入未勾选空任务，下方保留原勾选状态与正文。
        if task_with_space && r.is_empty() && at == start + pre.content + 4 {
            let marker_start = pre.quote.len() + pre.indent.len();
            let orig_prefix = &line[marker_start..pre.content + 4];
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
            return replace(
                r,
                &format!("{nl}{}{nl}{}", pre.quote.trim_end(), pre.quote),
            );
        }
        if let Some(Continuation::Prefix(next)) =
            continuation_with_style(line, opts.indent, opts.ol_style)
        {
            let mut plan = replace(
                r,
                &format!("{nl}{next}{}", if task_with_space { "[ ] " } else { "" }),
            );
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

    // 6. ATX 标题行首回车：在上方插入空段；行中或行尾回车：拆分为普通正文段落（不延续 `#`）。
    if at == md.live_content_start(start, line) && md.heading_prefix_range(start, line).is_some() {
        return edit(start..start, format!("{nl}{nl}"), start);
    }
    // 7. Typora 1.14.9 双换行空段 / 文末单换行 / 软折行拆分规则。
    if r.is_empty() && line.trim().is_empty() {
        let rest = &text[at..];
        if rest == nl {
            // 文末空段后紧跟孤立单换行（如 `"\n"` 或 `"A\n\n\n"`）：规整为 `\n\n` 新增 1 个空段。
            return edit(at..text.len(), format!("{nl}{nl}"), at + 2 * nl.len());
        }
        return replace(r, &format!("{nl}{nl}"));
    }
    if r.is_empty() && at == line_raw_end {
        let rest = &text[at..];
        if rest == nl {
            return edit(at..text.len(), format!("{nl}{nl}"), at + 2 * nl.len());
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
    replace(r, &format!("{nl}{nl}"))
}
