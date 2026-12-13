//! 行内与块级格式化命令状态机。

use super::{EditPlan, edit, inline::plain_text_slice, replace, wrap};
use crate::{Markdown, Selection, Style, parse_prefix};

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
