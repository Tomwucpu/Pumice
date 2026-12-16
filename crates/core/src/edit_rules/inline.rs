//! 字符输入配对、粘贴自动建链与纯文本切片提取。

use super::{EditPlan, edit, replace, wrap};
use crate::{Markdown, Selection, Span};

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
