//! 编辑计划的区间、光标和选区统一使用 UTF-8 字节偏移。
use crate::{
    Continuation, Markdown, Selection, Span, Style, continuation, dedent_line, indent_step,
    parse_prefix,
};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone)]
pub struct EditPlan {
    pub range: Span,
    pub replacement: String,
    pub selection: Selection,
    pub expand_owner: Option<Span>,
}
fn edit(range: Span, replacement: impl Into<String>, caret: usize) -> EditPlan {
    EditPlan {
        range,
        replacement: replacement.into(),
        selection: Selection::caret(caret),
        expand_owner: None,
    }
}
fn replace(range: Span, value: &str) -> EditPlan {
    let end = range.start + value.len();
    edit(range, value, end)
}
fn wrap(text: &str, sel: Selection, r: Span, a: &str, b: &str) -> EditPlan {
    let mut p = edit(
        r.clone(),
        format!("{a}{}{b}", &text[r.clone()]),
        r.start + a.len(),
    );
    p.selection = Selection {
        anchor: sel.anchor + a.len(),
        head: sel.head + a.len(),
    };
    p
}
pub fn plan_text_input(text: &str, sel: Selection, input: &str) -> EditPlan {
    let r = sel.range();
    if r.is_empty()
        && matches!(input, ")" | "]" | "}" | "）" | "】" | "」" | "\"" | "'")
        && text[r.end..].starts_with(input)
    {
        return edit(r.clone(), "", r.end + input.len());
    }
    let close = match input {
        "(" => ")",
        "[" => "]",
        "{" => "}",
        "（" => "）",
        "【" => "】",
        "「" => "」",
        "\"" | "'" => input,
        "*" | "_" | "~" | "=" | "^" | "`" if !r.is_empty() => input,
        _ => return replace(r, input),
    };
    wrap(text, sel, r, input, close)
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

/// 将续写或取消编号后的同级列表重排为一个替换，撤销时只恢复一次。
fn numbered_tail(
    text: &str,
    line_end: usize,
    prefix: &crate::LinePrefix,
    mut number: u64,
    plan: &mut EditPlan,
) {
    let mut cursor = line_end;
    let mut tail = String::new();
    let mut changed = false;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let Some(nl) = rest
            .strip_prefix("\r\n")
            .map(|_| 2)
            .or_else(|| rest.strip_prefix('\n').map(|_| 1))
        else {
            break;
        };
        let start = cursor + nl;
        let end = text[start..]
            .find(['\r', '\n'])
            .map_or(text.len(), |i| start + i);
        let line = &text[start..end];
        let Some(next) = parse_prefix(line) else {
            break;
        };
        if next.quote != prefix.quote {
            break;
        }
        if next.indent.len() > prefix.indent.len() {
            tail.push_str(&text[cursor..end]);
            cursor = end;
            continue;
        }
        if next.indent != prefix.indent || !next.ordered || prefix.delimiter != next.delimiter {
            break;
        }
        let pos = next.quote.len() + next.indent.len();
        let digits = line[pos..].bytes().take_while(u8::is_ascii_digit).count();
        tail.push_str(&text[cursor..start + pos]);
        tail.push_str(&number.to_string());
        tail.push_str(&line[pos + digits..]);
        changed |= next.number != Some(number);
        number = number.saturating_add(1);
        cursor = end;
    }
    if changed {
        plan.replacement.push_str(&text[plan.range.end..line_end]);
        plan.replacement.push_str(&tail);
        plan.range.end = cursor;
    }
}

pub fn plan_enter(text: &str, sel: Selection, md: &Markdown, soft: bool) -> EditPlan {
    let r = sel.range();
    let at = r.start;
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[start..end].trim_end_matches('\r');
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    // 元数据保留当前缩进，列表和引用标记均按 YAML 原文处理。
    if md.front_matter.as_ref().is_some_and(|block| block.contains(&at))
        && !md.front_matter_fence(start)
    {
        let indent: String = text[start..at].chars().take_while(|c| matches!(c, ' ' | '\t')).collect();
        return replace(r, &format!("{nl}{indent}"));
    }
    if soft {
        // 引用的软换行延续当前引用层级，代码正文中的大于号保持字面含义。
        if md.quote_depth(start) > 0 && md.code_block_at(at.saturating_sub(1)).is_none()
            && let Some(prefix) = parse_prefix(line)
        {
            return replace(r, &format!("{nl}{}", prefix.quote));
        }
        return replace(r, nl);
    }
    let t = line.trim();
    if at == start + line.len() && r.is_empty() {
        let fence = t
            .as_bytes()
            .first()
            .filter(|&&b| matches!(b, b'`' | b'~'))
            .map_or(0, |&b| t.bytes().take_while(|&c| c == b).count());
        let closing = if t == "---" && start == 0 || t == "$$" {
            Some(t)
        } else if fence >= 3
            && md
                .code_block_at(at.saturating_sub(1))
                .is_some_and(|b| b.open_line.start == start && b.close_line.is_none())
        {
            Some(&t[..fence])
        } else {
            None
        };
        if let Some(close) = closing {
            return edit(r, format!("{nl}{nl}{close}"), at + nl.len());
        }
    }
    if md
        .code_block_at(at.saturating_sub(1))
        .is_some_and(|b| b.content.start <= at && at <= b.content.end)
    {
        return replace(r, nl);
    }
    if at == start + line.len()
        && md.tables.iter().all(|v| !v.contains(&start))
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
    if let Some(pre) = parse_prefix(line) {
        let content = &line[pre.content..];
        let task = content.starts_with("[ ] ")
            || content.starts_with("[x] ")
            || content.starts_with("[X] ");
        if !pre.has_content || task && content[4..].trim().is_empty() {
            if let Some((p, n)) = dedent_line(line, start, indent_step(line)) {
                return edit(p..p + n, "", at.saturating_sub(n));
            }
            // 空引用段退出时把前一行的引用分隔符还原为空行。
            if pre.marker.is_empty() && let Some(before) = text[..start].strip_suffix(nl) {
                let previous_start = before.rfind('\n').map_or(0, |i| i + 1);
                if before[previous_start..].trim_end() == pre.quote.trim_end() {
                    return replace(previous_start..start + line.len(), nl);
                }
            }
            let keep = if pre.marker.is_empty() {
                ""
            } else {
                &pre.quote
            };
            return replace(start..start + line.len(), keep);
        }
        // 引用内另起一段时，空的引用标记行分隔前后两段。
        if pre.marker.is_empty() && !pre.quote.is_empty() {
            return replace(r, &format!("{nl}{}{nl}{}", pre.quote.trim_end(), pre.quote));
        }
        if let Some(Continuation::Prefix(next)) = continuation(line) {
            let mut plan = replace(r, &format!("{nl}{next}{}", if task { "[ ] " } else { "" }));
            if pre.ordered && plan.range.end <= start + line.len() {
                numbered_tail(
                    text,
                    start + line.len(),
                    &pre,
                    pre.number.unwrap_or(1).saturating_add(2),
                    &mut plan,
                );
            }
            return plan;
        }
    }
    if at == md.live_content_start(start, line) && md.heading_prefix_range(start, line).is_some() {
        return edit(start..start, format!("{nl}{nl}"), start);
    }
    replace(r, &format!("{nl}{nl}"))
}

pub fn plan_erase(text: &str, sel: Selection, md: &Markdown, forward: bool) -> Option<EditPlan> {
    let r = sel.range();
    let at = r.start;
    if !r.is_empty() {
        return Some(replace(r, ""));
    }
    if let Some(body) = md.front_matter_body() {
        let content = &text[body.clone()];
        let end = body.start + content.strip_suffix("\r\n").or_else(|| content.strip_suffix('\n')).unwrap_or(content).len();
        if (!forward && at == body.start) || (forward && at == end) {
            // 空块整体删除；非空块边缘保护隐藏围栏。
            return Some(if end == body.start {
                edit(md.front_matter.clone()?, "", 0)
            } else {
                edit(at..at, "", at)
            });
        }
    }
    let before = &text[..at];
    let after = &text[at..];
    if !forward {
        for (left, right) in [
            ("**", "**"),
            ("~~", "~~"),
            ("==", "=="),
            ("(", ")"),
            ("[", "]"),
            ("{", "}"),
            ("\"", "\""),
            ("'", "'"),
            ("`", "`"),
            ("*", "*"),
            ("_", "_"),
            ("^", "^"),
            ("~", "~"),
            ("（", "）"),
            ("【", "】"),
            ("「", "」"),
        ] {
            if before.ends_with(left) && after.starts_with(right) {
                return Some(replace(at - left.len()..at + right.len(), ""));
            }
        }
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
    if !forward {
        if let Some(code) = md
            .code_blocks
            .iter()
            .find(|b| b.fenced && at == b.content.start)
        {
            if text[code.content.clone()]
                .trim_end_matches(['\r', '\n'])
                .is_empty()
            {
                return Some(replace(code.range.clone(), ""));
            }
            return Some(edit(at..at, "", at));
        }
        let start = before.rfind('\n').map_or(0, |i| i + 1);
        let line = text[start..].split('\n').next().unwrap_or("");
        if let Some(p) = parse_prefix(line) {
            let body = &line[p.content..];
            if at == start + p.content + 4
                && ["[ ] ", "[x] ", "[X] "].iter().any(|s| body.starts_with(s))
            {
                return Some(replace(at - 4..at, ""));
            }
            if at == start + p.content {
                if let Some((p, n)) = dedent_line(line, start, indent_step(line)) {
                    return Some(edit(p..p + n, "", at - n));
                }
                if !p.marker.is_empty() {
                    let mut plan = replace(at - p.marker.len()..at, "");
                    if p.ordered {
                        numbered_tail(
                            text,
                            start + line.trim_end_matches('\r').len(),
                            &p,
                            p.number.unwrap_or(1),
                            &mut plan,
                        );
                    }
                    return Some(plan);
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
        if at == start && before.ends_with("\r\n\r\n") {
            return Some(replace(at - 4..at, ""));
        }
        if at == start && before.ends_with("\n\n") {
            return Some(replace(at - 2..at, ""));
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
    Some(replace(if forward { at..at + n } else { at - n..at }, ""))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatCmd {
    Bold,
    Italic,
    Underline,
    Code,
    Strike,
    Highlight,
    Superscript,
    Subscript,
    Link,
    ClearFormat,
    Heading(u8),
    Paragraph,
    PromoteHeading,
    DemoteHeading,
    Quote,
    OrderedList,
    UnorderedList,
    CodeFence,
    Table,
}

/// 优先编辑光标所在的语法元素，命令产生的文本与选区一起进入撤销历史。
pub fn plan_format(text: &str, sel: Selection, md: &Markdown, cmd: FormatCmd) -> EditPlan {
    use FormatCmd::*;
    let selected = sel.range();
    let at = selected.start;
    let mut r = selected.clone();
    let markup = match cmd {
        Bold => Some(("**", "**", Style::Strong)),
        Italic => Some(("*", "*", Style::Emphasis)),
        Underline => Some(("<u>", "</u>", Style::Underline)),
        Code => Some(("`", "`", Style::Code)),
        Strike => Some(("~~", "~~", Style::Strike)),
        Highlight => Some(("==", "==", Style::Highlight)),
        Superscript => Some(("^", "^", Style::Superscript)),
        Subscript => Some(("~", "~", Style::Subscript)),
        Link => Some(("[", "]()", Style::Link)),
        _ => None,
    };
    if let Some((a, b, kind)) = markup {
        if let Some(span) = md
            .inline_spans
            .iter()
            .filter(|s| s.kind == kind && s.owner.start <= at && selected.end <= s.owner.end)
            .min_by_key(|s| s.owner.len())
        {
            if cmd == Link && text[span.close.clone()].starts_with("](") {
                let start = span.close.start + 2;
                let mut p = edit(start..start, "", start);
                p.selection.head = span.close.end - 1;
                return p;
            }
            let body = &text[span.content.clone()];
            let mut p = replace(span.owner.clone(), body);
            let map = |off: usize| {
                span.owner.start + off.clamp(span.content.start, span.content.end)
                    - span.content.start
            };
            p.selection = Selection {
                anchor: map(sel.anchor),
                head: map(sel.head),
            };
            return p;
        }
        if r.is_empty() {
            for c in text[..at]
                .chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
            {
                r.start -= c.len_utf8();
            }
            for c in text[at..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
            {
                r.end += c.len_utf8();
            }
        }
        if cmd == Code {
            let value = &text[r.clone()];
            let width = value
                .split(|ch| ch != char::from(96))
                .map(str::len)
                .max()
                .unwrap_or(0)
                + 1;
            let fence = char::from(96).to_string().repeat(width);
            let pad = if value.starts_with(char::from(96)) || value.ends_with(char::from(96)) {
                " "
            } else {
                ""
            };
            return wrap(
                text,
                sel,
                r,
                &format!("{fence}{pad}"),
                &format!("{pad}{fence}"),
            );
        }
        let mut p = wrap(text, sel, r.clone(), a, b);
        if cmd == Link {
            p.selection = Selection::caret(r.end + 3);
        }
        return p;
    }
    if cmd == ClearFormat {
        for s in &md.inline_spans {
            if s.owner.start <= at && selected.end <= s.owner.end {
                r.start = r.start.min(s.owner.start);
                r.end = r.end.max(s.owner.end);
            }
        }
        return replace(r.clone(), &plain_text_slice(text, md, r));
    }
    let start = text[..at].rfind('\n').map_or(0, |p| p + 1);
    let last = if !selected.is_empty() && text[..selected.end].ends_with('\n') {
        selected.end - 1
    } else {
        selected.end
    };
    let end = text[last..].find('\n').map_or(text.len(), |i| last + i);
    let value = &text[start..end];
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if cmd == CodeFence {
        let fence = "```";
        return edit(
            start..end,
            format!("{fence}{nl}{value}{nl}{fence}"),
            start + fence.len() + nl.len(),
        );
    }
    if cmd == Table {
        let table = ["|  |  |", "| --- | --- |", "|  |  |"].join(nl);
        return edit(selected, table, at + 2);
    }
    let mut result = String::new();
    for (idx, row) in value.split('\n').enumerate() {
        if idx > 0 {
            result.push('\n');
        }
        let level = row.bytes().take_while(|b| *b == b'#').count();
        let level = if level <= 6 && row.as_bytes().get(level) == Some(&b' ') {
            level
        } else {
            0
        };
        let body = if level > 0 { &row[level + 1..] } else { row };
        match cmd {
            Heading(_) | Paragraph | PromoteHeading | DemoteHeading => {
                let n = match cmd {
                    Heading(n) => n.min(6) as usize,
                    PromoteHeading => {
                        if level == 0 {
                            1
                        } else {
                            level.saturating_sub(1).max(1)
                        }
                    }
                    DemoteHeading => (level + 1).min(6),
                    _ => 0,
                };
                if n > 0 {
                    result.push_str(&"#".repeat(n));
                    result.push(' ');
                }
                result.push_str(body);
            }
            Quote => {
                if let Some(rest) = row.strip_prefix("> ") {
                    result.push_str(rest)
                } else {
                    result.push_str("> ");
                    result.push_str(row)
                }
            }
            OrderedList | UnorderedList => {
                let pre = parse_prefix(row);
                let existing = pre.as_ref().filter(|p| !p.marker.is_empty());
                let body = existing.map_or(row, |p| &row[p.content..]);
                if existing.is_none_or(|p| p.ordered != (cmd == OrderedList)) {
                    if cmd == OrderedList {
                        result.push_str(&format!("{}. ", idx + 1))
                    } else {
                        result.push_str("- ")
                    }
                }
                result.push_str(body);
            }
            _ => unreachable!(),
        }
    }
    replace(start..end, &result)
}
pub fn plan_backspace(text: &str, sel: Selection, md: &Markdown) -> Option<EditPlan> {
    plan_erase(text, sel, md, false)
}
pub fn plan_delete(text: &str, sel: Selection, md: &Markdown) -> Option<EditPlan> {
    plan_erase(text, sel, md, true)
}
