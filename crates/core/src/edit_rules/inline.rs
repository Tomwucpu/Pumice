//! 字符输入语境配对、中文标点规范化、粘贴自动建链与纯文本切片提取。

use super::{EditOptions, EditPlan, edit, effective_newline, replace, wrap};
use crate::{Markdown, Selection, Span};

/// 判断字符串末尾是否处于奇数个反斜杠转义后。
fn is_escaped_end(before: &str) -> bool {
    before
        .bytes()
        .rev()
        .take_while(|&b| b == b'\\')
        .count()
        % 2
        == 1
}

/// 括号自动配对允许的后继字符（空白、闭合括号、引号或常见标点）。
fn allows_bracket_pair_after(after: &str) -> bool {
    let Some(next) = after.chars().next() else {
        return true;
    };
    next.is_whitespace()
        || matches!(
            next,
            ')' | ']'
                | '}'
                | '）'
                | '】'
                | '」'
                | '》'
                | '>'
                | '"'
                | '\''
                | '`'
                | '$'
                | '*'
                | '_'
                | '~'
                | ','
                | '.'
                | ';'
                | ':'
                | '!'
                | '?'
                | '，'
                | '。'
                | '；'
                | '：'
                | '！'
                | '？'
                | '、'
        )
}

/// 统计本行前文中未转义的同款引号个数（对单引号跳过词内撇号如 `don't`）。
fn count_unclosed_quotes(before: &str, quote: char) -> usize {
    let chars: Vec<char> = before.chars().collect();
    let mut count = 0;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' {
            i += 2;
            continue;
        }
        if ch == quote {
            if quote == '\'' {
                let prev_alnum = i > 0 && chars[i - 1].is_ascii_alphanumeric();
                let next_alnum = i + 1 < chars.len() && chars[i + 1].is_ascii_alphanumeric();
                if prev_alnum && next_alnum {
                    i += 1;
                    continue;
                }
            }
            count += 1;
        }
        i += 1;
    }
    count
}

/// 统计本行前文中未转义的 Markdown 符号个数（对 `_` 跳过词内下划线如 `a_b`）。
fn count_unclosed_md_symbol(before: &str, sym: char) -> usize {
    let chars: Vec<char> = before.chars().collect();
    let mut count = 0;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' {
            i += 2;
            continue;
        }
        if ch == sym {
            if sym == '_' {
                let prev_alnum = i > 0 && chars[i - 1].is_ascii_alphanumeric();
                let next_alnum = i + 1 < chars.len() && chars[i + 1].is_ascii_alphanumeric();
                if prev_alnum && next_alnum {
                    i += 1;
                    continue;
                }
            }
            count += 1;
        }
        i += 1;
    }
    count
}

/// 匹配空选区输入空格时的中文全角标点规范化（`》 ` → `> `、`- 【】 ` → `- [ ] `）。
fn try_remap_cjk_space(line_before: &str, caret: usize) -> Option<EditPlan> {
    // 1. 行首（含可选 0–3 空格与已有 `> ` 嵌套前缀）后紧跟 `》` / `〉` + 空格 → `> `。
    let mut rest = line_before;
    loop {
        let lead = rest.bytes().take_while(|&b| b == b' ').count();
        if lead > 3 {
            break;
        }
        let trimmed = &rest[lead..];
        if let Some(after_gt) = trimmed.strip_prefix("> ") {
            rest = after_gt;
            continue;
        }
        if let Some(after_gt) = trimmed.strip_prefix('>') {
            rest = after_gt;
            continue;
        }
        if matches!(trimmed, "》" | "〉") {
            return Some(replace(caret - trimmed.len()..caret, "> "));
        }
        break;
    }

    // 2. 列表行首 `- 【】` / `- 【 】` / `- 【x】` / `- 【X】` + 空格 → `- [ ] ` / `- [x] `。
    let mut scan = line_before;
    // 允许嵌套在引用块内（如 `> - 【】`）。
    loop {
        let lead = scan.bytes().take_while(|&b| b == b' ').count();
        let after_lead = &scan[lead..];
        if let Some(after_gt) = after_lead.strip_prefix("> ") {
            scan = after_gt;
            continue;
        }
        if let Some(after_gt) = after_lead.strip_prefix('>') {
            scan = after_gt;
            continue;
        }
        break;
    }
    let after_indent = scan.trim_start_matches([' ', '\t']);
    let after_bullet = after_indent
        .strip_prefix("- ")
        .or_else(|| after_indent.strip_prefix("* "))
        .or_else(|| after_indent.strip_prefix("+ "))?;
    let normalized = match after_bullet {
        "【】" | "【 】" => "[ ] ",
        "【x】" | "【X】" => "[x] ",
        _ => return None,
    };
    Some(replace(caret - after_bullet.len()..caret, normalized))
}

pub fn plan_text_input(text: &str, sel: Selection, input: &str) -> EditPlan {
    plan_text_input_with(text, sel, input, EditOptions::default(), false)
}

/// 语境感知的字符输入与自动配对（对齐 Typora 1.14.9 `module "61"`）。
pub fn plan_text_input_with(
    text: &str,
    sel: Selection,
    input: &str,
    opts: EditOptions,
    in_literal_block: bool,
) -> EditPlan {
    let r = sel.range();
    let line_start = text[..r.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[r.end..].find('\n').map_or(text.len(), |i| r.end + i);
    let line_before = &text[line_start..r.start];
    let line_after = text[r.end..line_end].trim_end_matches('\r');

    // 1. 选区非空：包裹选区（括号/引号受 `auto_pair_brackets` 控制；Markdown 符号在非字面块内始终支持）。
    if !r.is_empty() {
        let close = match input {
            "(" if opts.auto_pair_brackets => ")",
            "[" if opts.auto_pair_brackets => "]",
            "{" if opts.auto_pair_brackets => "}",
            "\"" | "'" if opts.auto_pair_brackets => input,
            "（" if opts.auto_pair_brackets => "）",
            "【" if opts.auto_pair_brackets => "】",
            "「" if opts.auto_pair_brackets => "」",
            "《" if opts.auto_pair_brackets => "》",
            "“" if opts.auto_pair_brackets => "”",
            "‘" if opts.auto_pair_brackets => "’",
            "*" | "_" | "~" | "=" | "^" | "`" if !in_literal_block => input,
            "$" if !in_literal_block && opts.inline_math => "$",
            _ => return replace(r, input),
        };
        return wrap(text, sel, r, input, close);
    }

    // 2. 空选区右符号跳过（括号/引号与已开启的 Markdown 符号）。
    if opts.auto_pair_brackets
        && matches!(
            input,
            ")" | "]" | "}" | "）" | "】" | "」" | "》" | "”" | "’" | "\"" | "'"
        )
        && line_after.starts_with(input)
    {
        return edit(r.clone(), "", r.end + input.len());
    }
    if opts.effective_auto_pair_markdown()
        && !in_literal_block
        && (matches!(input, "*" | "_" | "`") || (input == "$" && opts.inline_math))
        && line_after.starts_with(input)
    {
        // `*|*` 再输 `*` 自动升级为 `**|**`（对齐 Typora `module "61":159`）。
        if matches!(input, "*" | "_")
            && line_before.ends_with(input)
            && !line_after[input.len()..].starts_with(input)
        {
            return wrap(text, sel, r, input, input);
        }
        return edit(r.clone(), "", r.end + input.len());
    }

    // 3. 空选区中文全角标点实时规范化（按空格触发）。
    if opts.remap_cjk_punctuation
        && !in_literal_block
        && input == " "
        && let Some(plan) = try_remap_cjk_space(line_before, r.start)
    {
        return plan;
    }

    // 4. 空选区括号自动配对（带后继语境校验）。
    if opts.auto_pair_brackets {
        let bracket_close = match input {
            "(" => Some(")"),
            "[" => Some("]"),
            "{" => Some("}"),
            "（" => Some("）"),
            "【" => Some("】"),
            "「" => Some("」"),
            "《" => Some("》"),
            _ => None,
        };
        if let Some(close) = bracket_close {
            if !is_escaped_end(line_before) && allows_bracket_pair_after(line_after) {
                return wrap(text, sel, r, input, close);
            }
            return replace(r, input);
        }

        // 5. 空选区引号语境配对（`don'` 不误补，已存在未闭合引号不误补）。
        if matches!(input, "\"" | "'") {
            let quote = input.chars().next().unwrap();
            let prev_char = line_before.chars().next_back();
            let next_char = line_after.chars().next();
            let blocked = is_escaped_end(line_before)
                || prev_char == Some(quote)
                || prev_char.is_some_and(|c| c.is_ascii_alphanumeric())
                || next_char.is_some_and(|c| c.is_ascii_alphanumeric())
                || count_unclosed_quotes(line_before, quote) % 2 == 1;
            if !blocked {
                return wrap(text, sel, r, input, input);
            }
            return replace(r, input);
        }
    }

    // 6. 空选区 Markdown 符号自动配对（默认关，关闭括号配对时同步失效，严格豁免第 3 个反引号）。
    if opts.effective_auto_pair_markdown()
        && !in_literal_block
        && (matches!(input, "*" | "_" | "`") || (input == "$" && opts.inline_math))
    {
        let sym = input.chars().next().unwrap();
        // 反引号三连豁免：已有连续 2 个反引号时绝不自动配对，保证第 3 个 `` ` `` 干净产出 ```` ``` ````。
        if sym == '`' && line_before.ends_with("``") {
            return replace(r, input);
        }
        // `$$` 块级公式输入时第二个 `$` 不误补。
        if sym == '$' && line_before.ends_with('$') {
            return replace(r, input);
        }
        let prev_char = line_before.chars().next_back();
        let next_char = line_after.chars().next();
        let blocked = is_escaped_end(line_before)
            || (sym != '$' && prev_char == Some('$'))
            || (sym == '_'
                && (prev_char.is_some_and(|c| c.is_ascii_alphanumeric())
                    || next_char.is_some_and(|c| c.is_ascii_alphanumeric())))
            || count_unclosed_md_symbol(line_before, sym) % 2 == 1;
        if !blocked {
            return wrap(text, sel, r, input, input);
        }
    }

    replace(r, input)
}

pub fn plan_paste(text: &str, sel: Selection, pasted: &str) -> EditPlan {
    let r = sel.range();
    if !r.is_empty()
        && !pasted.chars().any(char::is_whitespace)
        && ["https://", "http://", "mailto:"]
            .iter()
            .any(|prefix| pasted.strip_prefix(prefix).is_some_and(|v| !v.is_empty()))
    {
        return replace(r.clone(), &format!("[{}]({pasted})", &text[r]));
    }
    replace(r, pasted)
}

/// 在常规粘贴基础上，若光标处于正文上下文且剪贴板为制表符分隔的多行多列数据，自动转换为 GFM 表格。
pub fn plan_paste_in_prose(text: &str, sel: Selection, pasted: &str, in_prose: bool) -> EditPlan {
    plan_paste_in_prose_with(text, sel, pasted, in_prose, EditOptions::default())
}

/// 容器感知多行粘贴：在列表项或引用块内粘贴多行文本时保持全部内容留在当前容器内，
/// 若在列表内粘贴同类多行列表则按当前缩进层级合并并重排有序编号。
fn plan_container_multiline_paste(
    text: &str,
    sel: Selection,
    pasted: &str,
    nl: &str,
    opts: &EditOptions,
) -> Option<EditPlan> {
    if !pasted.contains('\n') && !pasted.contains('\r') {
        return None;
    }
    let r = sel.range();
    let doc = crate::list::ListDoc::parse_around(text, r.clone());
    let first_idx = doc.line_at_offset(r.start);
    let first = doc.lines.get(first_idx)?;
    if first.in_literal {
        return None;
    }

    let owner_idx = doc.owning_item(first_idx);
    let in_quote = first.quote_depth > 0;
    if owner_idx.is_none() && !in_quote {
        return None;
    }

    // 规范化待粘贴文本行序列（保留行间空行）。
    let normalized = pasted.replace("\r\n", "\n").replace('\r', "\n");
    let pasted_lines: Vec<&str> = normalized.split('\n').collect();
    if pasted_lines.len() < 2 {
        return None;
    }

    // 若选区跨行，剥离尾行隐藏容器前缀再拼接。
    let last_idx = if r.is_empty() {
        first_idx
    } else {
        doc.line_at_offset(r.end.saturating_sub(1))
    };
    let tail_strip_end = if last_idx > first_idx
        && let Some(last) = doc.lines.get(last_idx)
        && r.end <= last.start + last.body_byte
    {
        (last.start + last.body_byte).min(last.end)
    } else {
        r.end
    };

    // 情况 1：列表项内多行粘贴。
    if let Some(o_idx) = owner_idx {
        let owner = &doc.lines[o_idx];
        let qd = owner.quote_depth;
        let quote_sep = owner.quote_sep();
        let child_indent = doc.list_item_child_indent(o_idx, opts.indent);

        // 检测粘贴内容本身是否为同族多行列表（如在无序列表项内粘贴多行 `- ...`，或有序内粘贴 `1. ...`）。
        let non_empty_pasted: Vec<&str> = pasted_lines
            .iter()
            .copied()
            .filter(|l| !l.trim().is_empty())
            .collect();
        let compatible_list_paste = !non_empty_pasted.is_empty()
            && non_empty_pasted.iter().all(|l| {
                let Some(pre) = crate::parse_prefix(l) else {
                    return false;
                };
                if !pre.quote.is_empty() || pre.marker.is_empty() {
                    return false;
                }
                match owner.kind {
                    Some(crate::ListItemKind::Ordered) => pre.ordered,
                    Some(crate::ListItemKind::Unordered | crate::ListItemKind::Task) => {
                        !pre.ordered
                    }
                    None => false,
                }
            });

        if compatible_list_paste {
            let min_pasted_indent = non_empty_pasted
                .iter()
                .filter_map(|l| crate::parse_prefix(l))
                .map(|p| crate::list::indent_columns_cm(&p.indent))
                .min()
                .unwrap_or(0);
            let at_item_body_start =
                first_idx == o_idx && r.start <= owner.start + owner.body_byte;
            let mut cur_ord_num = owner.ordered_num.unwrap_or(1);
            let mut out = String::new();

            for (i, raw_line) in pasted_lines.iter().enumerate() {
                if raw_line.trim().is_empty() {
                    if i > 0 {
                        out.push_str(nl);
                        out.push_str(&quote_sep);
                    }
                    continue;
                }
                let pre = crate::parse_prefix(raw_line).unwrap();
                let rel_indent =
                    crate::list::indent_columns_cm(&pre.indent).saturating_sub(min_pasted_indent);
                let body = &raw_line[pre.content..];
                if i == 0 && at_item_body_start {
                    // 光标位于空项或项首正文起点：首项融入当前项前缀，不重复堆叠两个标记。
                    let stripped = if owner.task.is_some() && pre.task.is_some() {
                        &raw_line[pre.body_start()..]
                    } else {
                        body
                    };
                    out.push_str(stripped);
                } else {
                    if i > 0 {
                        out.push_str(nl);
                    } else if !at_item_body_start {
                        out.push_str(nl);
                    }
                    let extra_indent = " ".repeat(rel_indent);
                    if owner.kind == Some(crate::ListItemKind::Ordered) && rel_indent == 0 {
                        cur_ord_num = cur_ord_num.saturating_add(1);
                        let m = crate::format_ol_prefix(cur_ord_num, owner.delimiter, opts.indent);
                        out.push_str(&owner.quote);
                        out.push_str(&owner.indent_str);
                        out.push_str(&m);
                        out.push_str(body);
                    } else {
                        out.push_str(&owner.quote);
                        out.push_str(&owner.indent_str);
                        out.push_str(&extra_indent);
                        out.push_str(&pre.marker);
                        out.push_str(body);
                    }
                }
            }

            let caret = r.start + out.len();
            let mut plan = edit(r.start..tail_strip_end, out, caret);
            // 若当前为有序列表且顺延编号，同步重排粘贴点之后的同级有序兄弟。
            if owner.kind == Some(crate::ListItemKind::Ordered)
                && opts.ol_style == crate::OrderedListStyle::Increment
                && let Some(owner_pre) = crate::parse_prefix(&text[owner.start..owner.end])
            {
                // 即使首项融入原项，也从实际写入的最后一个同级编号继续。
                let next_after = cur_ord_num.saturating_add(1);
                let tail_line_end = doc.lines[last_idx].raw_end;
                super::apply_renumber_tail(text, tail_line_end, &owner_pre, next_after, &mut plan);
            }
            return Some(plan);
        }

        // 普通多行文本粘贴到列表项内：首行直插，后续行补齐列表项正文列缩进（空行保留为干净分隔行）。
        let mut out = String::with_capacity(pasted.len() + pasted_lines.len() * child_indent.len());
        for (i, raw_line) in pasted_lines.iter().enumerate() {
            if i == 0 {
                out.push_str(raw_line);
            } else {
                out.push_str(nl);
                if raw_line.trim().is_empty() {
                    if qd > 0 {
                        out.push_str(&quote_sep);
                    }
                } else {
                    out.push_str(&child_indent);
                    out.push_str(raw_line);
                }
            }
        }
        let caret = r.start + out.len();
        return Some(edit(r.start..tail_strip_end, out, caret));
    }

    // 情况 2：引用块（非列表）内多行粘贴：后续每行自动续补当前引用前缀（空行补纯 `>` 分隔行）。
    let q_prefix = first.normalized_quote_prefix();
    let q_sep = first.quote_sep();
    let mut out = String::with_capacity(pasted.len() + pasted_lines.len() * q_prefix.len());
    for (i, raw_line) in pasted_lines.iter().enumerate() {
        if i == 0 {
            out.push_str(raw_line);
        } else {
            out.push_str(nl);
            if raw_line.trim().is_empty() {
                out.push_str(&q_sep);
            } else {
                out.push_str(&q_prefix);
                out.push_str(raw_line);
            }
        }
    }
    let caret = r.start + out.len();
    Some(edit(r.start..tail_strip_end, out, caret))
}

/// 判断光标 `at` 所在的空行是否为线性 `k - 1` 模型下的**可见空段**且下一行非空（需要自动补充 1 个同容器分隔空行）。
/// - 若处于 `k = 1` 隐藏紧贴软换行行（第 1 次 `Shift+Enter`）：返回 `None`（输入后合并回同段软换行）；
/// - 若下一行已是同容器空行：返回 `None`（直接“向下截取”复用为段落分隔符）；
/// - 若下一行非空：返回应追加在输入内容末尾的分隔串（顶层与列表/任务返回无尾随空格的 `nl`，引用/Alert 返回 `format!("{nl}{q_prefix}")`）。
pub fn empty_paragraph_trailing_separator(
    text: &str,
    at: usize,
    md: Option<&Markdown>,
    opts: EditOptions,
) -> Option<String> {
    let at = at.min(text.len());
    if let Some(md) = md {
        let in_verbatim = md.code_block_at(at).is_some()
            || md.html_block_at(at).is_some()
            || md.tables.iter().any(|t| t.start <= at && at < t.end)
            || md
                .math
                .iter()
                .any(|m| m.kind == crate::MathKind::Display && m.range.start <= at && at <= m.range.end)
            || md.front_matter.as_ref().is_some_and(|f| f.start <= at && at <= f.end);
        if in_verbatim {
            return None;
        }
    }

    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[line_start..line_raw_end].trim_end_matches('\r');

    let quote_depth = if line.trim().is_empty() {
        0usize
    } else if let Some(pre) = crate::parse_prefix(line)
        && pre.marker.is_empty()
        && !pre.quote.is_empty()
        && !pre.has_content
        && at >= line_start + pre.quote.len()
    {
        pre.quote_depth()
    } else {
        return None;
    };

    let nl = effective_newline(text, opts.default_line_ending);
    let is_matching_blank = |raw: &str| -> bool {
        if quote_depth == 0 {
            raw.trim().is_empty()
        } else {
            crate::list::is_pure_quote_blank_line(raw)
                && crate::list::quote_depth_of(raw) == quote_depth
        }
    };

    // 向上扫描连续同类空行及容器/文档头部边界。
    let mut blank_before = 0usize;
    let mut at_head = true;
    let mut scan_start = line_start;
    while scan_start > 0 {
        let prev_end = if text[..scan_start].ends_with("\r\n") {
            scan_start - 2
        } else if text[..scan_start].ends_with('\n') {
            scan_start - 1
        } else {
            break;
        };
        let prev_start = text[..prev_end].rfind('\n').map_or(0, |i| i + 1);
        let prev_line = text[prev_start..prev_end].trim_end_matches('\r');
        if quote_depth > 0 && crate::list::quote_depth_of(prev_line) < quote_depth {
            at_head = true;
            break;
        }
        if is_matching_blank(prev_line) {
            blank_before += 1;
            scan_start = prev_start;
            continue;
        }
        at_head = false;
        break;
    }

    // 向下扫描连续同类空行及容器/文档尾部边界。
    let mut blank_after = 0usize;
    let mut at_tail = true;
    let mut next_outside_nonblank = false;
    let mut scan_raw_end = line_raw_end;
    while scan_raw_end < text.len() {
        let next_start = scan_raw_end + 1;
        let next_raw_end = text[next_start..]
            .find('\n')
            .map_or(text.len(), |i| next_start + i);
        let next_line = text[next_start..next_raw_end].trim_end_matches('\r');
        if quote_depth > 0 && crate::list::quote_depth_of(next_line) < quote_depth {
            at_tail = true;
            if blank_after == 0 && !next_line.trim().is_empty() {
                next_outside_nonblank = true;
            }
            break;
        }
        if is_matching_blank(next_line) {
            blank_after += 1;
            scan_raw_end = next_raw_end;
            continue;
        }
        at_tail = false;
        break;
    }

    let first = usize::from(!at_head);
    let end = first + blank_before + 1 + blank_after;
    let total = end + usize::from(!at_tail);
    let rel_line = first + blank_before;
    if !crate::blocks::is_blank_line_visible_in_run(rel_line, first, end, total) {
        return None;
    }

    // 下一行已是同容器空行：直接“向下截取”作为段落分隔符，无需额外补行。
    if blank_after >= 1 {
        return None;
    }

    if !at_tail {
        if quote_depth == 0 {
            return Some(nl.to_owned());
        }
        let q_norm = "> ".repeat(quote_depth);
        return Some(format!("{nl}{q_norm}"));
    }
    if next_outside_nonblank {
        return Some(nl.to_owned());
    }
    None
}

/// 按给定编辑选项（默认换行符）规划正文粘贴、TSV 转表与容器内多行粘贴。
pub fn plan_paste_in_prose_with(
    text: &str,
    sel: Selection,
    pasted: &str,
    in_prose: bool,
    opts: EditOptions,
) -> EditPlan {
    let nl = effective_newline(text, opts.default_line_ending);
    if in_prose
        && sel.range().is_empty()
        && let Some(table_md) = crate::Table::from_tsv(pasted, nl)
    {
        let at = sel.head.min(text.len());
        let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let line_end_trimmed = text[line_start..line_end]
            .strip_suffix('\r')
            .map_or(line_end, |s| line_start + s.len());
        let before = &text[line_start..at];
        let after = &text[at..line_end_trimmed];
        let blank_above = line_start == 0 || {
            let prev_end = text[..line_start - 1]
                .strip_suffix('\r')
                .map_or(line_start - 1, |s| s.len());
            let prev_start = text[..prev_end].rfind('\n').map_or(0, |i| i + 1);
            text[prev_start..prev_end].trim().is_empty()
        };
        let lead = if !before.trim().is_empty() {
            format!("{nl}{nl}")
        } else if !blank_above {
            nl.to_owned()
        } else {
            String::new()
        };
        let tail = if after.trim().is_empty() {
            String::new()
        } else {
            format!("{nl}{nl}")
        };
        let replacement = format!("{lead}{table_md}{tail}");
        let caret = at + lead.len() + table_md.len();
        return super::edit(at..at, replacement, caret);
    }
    let mut plan = if in_prose
        && let Some(plan) = plan_container_multiline_paste(text, sel, pasted, nl, &opts)
    {
        plan
    } else {
        plan_paste(text, sel, pasted)
    };
    if in_prose
        && sel.range().is_empty()
        && !pasted.trim().is_empty()
        && !plan.replacement.ends_with(['\r', '\n'])
        && let Some(sep) = empty_paragraph_trailing_separator(text, sel.head, None, opts)
    {
        plan.replacement.push_str(&sep);
    }
    plan
}

pub fn plain_text_slice(text: &str, md: &Markdown, r: Span) -> String {
    let mut edits: Vec<_> = md
        .markers_in(r.clone())
        .map(|m| (m.token.start.max(r.start)..m.token.end.min(r.end), ""))
        .collect();
    edits.extend(
        md.replacements
            .iter()
            .filter(|v| v.range.start >= r.start && v.range.end <= r.end)
            .map(|v| (v.range.clone(), v.text.as_str())),
    );
    edits.extend(
        md.emojis
            .iter()
            .filter(|e| e.range.start >= r.start && e.range.end <= r.end)
            .map(|e| (e.range.clone(), e.glyph)),
    );
    edits.sort_by_key(|(s, v)| (s.start, std::cmp::Reverse(s.end), v.is_empty()));
    let mut pos = r.start;
    let mut output = String::new();
    for (s, v) in edits {
        if s.start >= pos && s.end > s.start {
            output.push_str(&text[pos..s.start]);
            output.push_str(v);
            pos = s.end;
        }
    }
    output.push_str(&text[pos..r.end]);
    output
}

/// 仅剥离区间内的行内格式标记（`!m.block`）与空定界符对，保留块级前缀（`# ` / `> ` / `- `）与原始 `:emoji:` 源码。
/// 对齐 Typora 1.14.18 `clearStyle()`。
pub fn strip_inline_format_slice(text: &str, md: &Markdown, r: Span) -> String {
    let mut edits: Vec<Span> = md
        .markers_in(r.clone())
        .filter(|m| !m.block && m.hard_break.is_none() && m.owner != m.token)
        .filter(|m| {
            // 保留行内公式 `$...$` 与脚注引用 `[^1]`，仅清除排版/链接类行内格式标记。
            !md.inline_spans.iter().any(|s| {
                s.owner == m.owner
                    && matches!(s.kind, crate::Style::Math | crate::Style::Footnote)
            })
        })
        .map(|m| m.token.start.max(r.start)..m.token.end.min(r.end))
        .filter(|s| !s.is_empty())
        .collect();
    for pair in &md.empty_pairs {
        if pair.start >= r.start && pair.end <= r.end && !pair.is_empty() {
            edits.push(pair.clone());
        }
    }
    edits.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    let mut pos = r.start;
    let mut output = String::new();
    for s in edits {
        if s.start >= pos && s.end > s.start {
            output.push_str(&text[pos..s.start]);
            pos = s.end;
        }
    }
    output.push_str(&text[pos..r.end]);
    output
}

#[cfg(test)]
mod tests {
    use super::plan_paste_in_prose;
    use crate::Selection;

    #[test]
    fn plan_paste_in_prose_converts_tsv_between_paragraphs() {
        let doc = "前文内容后文内容";
        let at = "前文内容".len();
        let plan = plan_paste_in_prose(doc, Selection::caret(at), "列1\t列2\n值1\t值2", true);
        assert_eq!(
            plan.replacement,
            "\n\n| 列1 | 列2 |\n| --- | --- |\n| 值1 | 值2 |\n\n"
        );
        let non_prose = plan_paste_in_prose(doc, Selection::caret(at), "列1\t列2\n值1\t值2", false);
        assert_eq!(non_prose.replacement, "列1\t列2\n值1\t值2");
    }

    #[test]
    fn empty_paragraph_insert_consumes_next_blank_or_pads_separator_across_containers() {
        use super::{EditOptions, empty_paragraph_trailing_separator, plan_paste_in_prose_with};
        use crate::{Markdown, MarkdownOptions};

        let opts = EditOptions::default();
        let md_opts = MarkdownOptions::all();

        // 1. 顶层 k=1 紧贴软换行（隐藏行）：输字合并回同段，不补分隔行。
        let top_k1 = "a\n\na";
        assert_eq!(
            empty_paragraph_trailing_separator(top_k1, 2, Some(&Markdown::parse_with(top_k1, md_opts)), opts.clone()),
            None
        );

        // 2. 顶层空段 1（k=2，下一行非空 `a`）：自动补 `\n` 保持独立段落。
        let top_k2 = "a\n\n\na";
        assert_eq!(
            empty_paragraph_trailing_separator(top_k2, 3, Some(&Markdown::parse_with(top_k2, md_opts)), opts.clone()),
            Some("\n".to_owned())
        );

        // 3. 顶层空段 1（k=3，下一行是空段 2）：向下截取下一空行，不补额外换行。
        let top_k3 = "a\n\n\n\na";
        assert_eq!(
            empty_paragraph_trailing_separator(top_k3, 3, Some(&Markdown::parse_with(top_k3, md_opts)), opts.clone()),
            None
        );
        // 空段 2（下一行非空 `a`）：补 `\n`。
        assert_eq!(
            empty_paragraph_trailing_separator(top_k3, 4, Some(&Markdown::parse_with(top_k3, md_opts)), opts.clone()),
            Some("\n".to_owned())
        );

        // 4. 列表 & GFM 任务列表内空段：下一行非空时补无尾随空格 `\n`，下一行是空行时向下截取。
        for src in ["- a\n  \n  \n  a", "- [ ] a\n  \n  \n  a"] {
            let at = src.rfind("  \n  a").unwrap() + 2;
            assert_eq!(
                empty_paragraph_trailing_separator(src, at, Some(&Markdown::parse_with(src, md_opts)), opts.clone()),
                Some("\n".to_owned()),
                "src={src:?}"
            );
        }
        let ul_k3 = "- a\n  \n  \n  \n  a";
        assert_eq!(
            empty_paragraph_trailing_separator(ul_k3, "- a\n  \n  ".len(), Some(&Markdown::parse_with(ul_k3, md_opts)), opts.clone()),
            None
        );

        // 5. 引用块 & GitHub Alerts 内空段：下一行非空时补 `"\n> "`，下一行是空行时向下截取。
        let q_k2 = "> a\n> \n> \n> a";
        assert_eq!(
            empty_paragraph_trailing_separator(q_k2, "> a\n> \n> ".len(), Some(&Markdown::parse_with(q_k2, md_opts)), opts.clone()),
            Some("\n> ".to_owned())
        );
        let q_k3 = "> a\n> \n> \n> \n> a";
        assert_eq!(
            empty_paragraph_trailing_separator(q_k3, "> a\n> \n> ".len(), Some(&Markdown::parse_with(q_k3, md_opts)), opts.clone()),
            None
        );

        let alert_k2 = "> [!NOTE]\n> a\n> \n> \n> a";
        assert_eq!(
            empty_paragraph_trailing_separator(
                alert_k2,
                "> [!NOTE]\n> a\n> \n> ".len(),
                Some(&Markdown::parse_with(alert_k2, md_opts)),
                opts.clone(),
            ),
            Some("\n> ".to_owned())
        );

        // 6. 粘贴到可见空段且下一行非空：自动追加分隔空行且光标停在粘贴内容末尾。
        let pasted = plan_paste_in_prose_with(
            q_k2,
            Selection::caret("> a\n> \n> ".len()),
            "x\ny",
            true,
            opts,
        );
        let mut out = q_k2.to_owned();
        out.replace_range(pasted.range, &pasted.replacement);
        assert_eq!(out, "> a\n> \n> x\n> y\n> \n> a");
        assert_eq!(pasted.selection, Selection::caret("> a\n> \n> x\n> y".len()));
    }
}
