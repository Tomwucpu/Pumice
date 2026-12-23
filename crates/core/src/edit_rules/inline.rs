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

/// 按给定编辑选项（默认换行符）规划正文粘贴与 TSV 转表。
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
    plan_paste(text, sel, pasted)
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
}
