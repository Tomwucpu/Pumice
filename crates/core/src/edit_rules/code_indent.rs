//! 代码块 `Shift+Tab` 智能自动缩进（纯 Rust 通用括号/冒号块启发式算法）。

use std::ops::RangeInclusive;

#[derive(Clone, Copy, Debug)]
struct OpenDelim {
    ch: char,
    contributed: bool,
}

fn matching_open(close: char) -> char {
    match close {
        '}' => '{',
        ']' => '[',
        ')' => '(',
        _ => '\0',
    }
}

fn pop_matching(stack: &mut Vec<OpenDelim>, close: char) {
    let target = matching_open(close);
    if let Some(pos) = stack.iter().rposition(|d| d.ch == target) {
        stack.truncate(pos);
    }
}

/// 剥离行内字符串字面量与单行注释后，返回用于括号/冒号分析的有效代码字符。
fn strip_strings_and_comments(trimmed: &str) -> String {
    let mut out = String::with_capacity(trimmed.len());
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;

    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            break;
        }
        if ch == '-' && chars.get(i + 1) == Some(&'-') && chars.get(i + 2) == Some(&' ') {
            break;
        }
        // `#` 注释：跳过 Rust 属性 `#[...]` / `#![...]`。
        if ch == '#'
            && !matches!(chars.get(i + 1), Some('[' | '!'))
            && (i == 0 || chars[i - 1].is_whitespace())
        {
            break;
        }
        if matches!(ch, '"' | '\'' | '`') {
            // 跳过 Rust 生命周期 `'a` 或字符字面量 `'x'` 以外的孤立单引号误判：
            // 仅当后续存在配对闭合引号时才进入字符串态。
            if ch == '\'' {
                let mut j = i + 1;
                let mut closed = false;
                while j < chars.len() {
                    if chars[j] == '\\' {
                        j += 2;
                        continue;
                    }
                    if chars[j] == '\'' {
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    out.push(ch);
                    i += 1;
                    continue;
                }
            }
            quote = Some(ch);
            out.push(' ');
            i += 1;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn is_colon_dedent_keyword(trimmed: &str) -> bool {
    trimmed.starts_with("elif ")
        || trimmed.starts_with("elif(")
        || trimmed == "else:"
        || trimmed.starts_with("else:")
        || trimmed.starts_with("except ")
        || trimmed.starts_with("except:")
        || trimmed == "finally:"
        || trimmed.starts_with("finally:")
}

fn is_colon_top_level_reset(trimmed: &str) -> bool {
    trimmed.starts_with("def ")
        || trimmed.starts_with("async def ")
        || trimmed.starts_with("class ")
}

fn leading_indent_cols(line: &str, indent_size: usize) -> usize {
    let mut cols = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols += indent_size,
            _ => break,
        }
    }
    cols
}

/// 按括号嵌套（`{}` / `[]` / `()`）与冒号块（Python / YAML 尾部 `:`）启发式重排目标行区间缩进。
///
/// 从代码块首行扫描到目标区间末行以建立上下文缩进栈，仅返回 `target_lines` 区间内
/// 每一行重排后的文本（空行清空尾随空白）。
pub fn auto_indent_code_block(
    body_lines: &[&str],
    target_lines: RangeInclusive<usize>,
    indent_size: u8,
) -> Vec<String> {
    if body_lines.is_empty() {
        return Vec::new();
    }
    let step = (indent_size.clamp(1, 8)) as usize;
    let start = (*target_lines.start()).min(body_lines.len() - 1);
    let end = (*target_lines.end()).min(body_lines.len() - 1);
    if start > end {
        return Vec::new();
    }

    let mut delim_stack: Vec<OpenDelim> = Vec::new();
    // 记录每个冒号块开启行原始缩进列宽，用于无花括号语言的回退判断。
    let mut colon_stack: Vec<usize> = Vec::new();
    let mut result = Vec::with_capacity(end - start + 1);

    for (idx, raw_line) in body_lines.iter().enumerate().take(end + 1) {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if idx >= start {
                result.push(String::new());
            }
            continue;
        }

        let orig_cols = leading_indent_cols(raw_line, step);
        // 在无花括号的冒号块语言中，目标区间之前若原缩进已退回，则同步弹出已结束的冒号块。
        if idx < start && delim_stack.is_empty() {
            while let Some(&opener_cols) = colon_stack.last() {
                if orig_cols <= opener_cols {
                    colon_stack.pop();
                } else {
                    break;
                }
            }
        }

        let clean = strip_strings_and_comments(trimmed);
        let clean_trimmed = clean.trim();

        // 1. 统计行首连续闭合定界符（如 `}`, `});`, `],`）并提前回退层级。
        let mut lead_bytes = 0usize;
        for (byte_idx, ch) in clean_trimmed.char_indices() {
            if matches!(ch, '}' | ']' | ')') {
                pop_matching(&mut delim_stack, ch);
                lead_bytes = byte_idx + ch.len_utf8();
            } else if ch.is_whitespace() {
                lead_bytes = byte_idx + ch.len_utf8();
            } else {
                break;
            }
        }

        // 2. Python `elif`/`else`/`except`/`finally` 回退一层冒号块；顶层 `def`/`class` 且原无缩进时复位。
        if delim_stack.is_empty() && !colon_stack.is_empty() {
            if is_colon_dedent_keyword(trimmed) {
                colon_stack.pop();
            } else if is_colon_top_level_reset(trimmed) && orig_cols == 0 {
                colon_stack.clear();
            }
        }

        let brace_level = delim_stack.iter().filter(|d| d.contributed).count();
        let level = brace_level + colon_stack.len();

        if idx >= start {
            let mut formatted = String::with_capacity(level * step + trimmed.len());
            for _ in 0..(level * step) {
                formatted.push(' ');
            }
            formatted.push_str(trimmed);
            result.push(formatted);
        }

        // 3. 处理行内剩余部分的开闭定界符，每行至多贡献 +1 级缩进避免 `foo({` 叠加两层。
        let start_len = delim_stack.len();
        for ch in clean_trimmed[lead_bytes..].chars() {
            match ch {
                '{' | '[' | '(' => delim_stack.push(OpenDelim {
                    ch,
                    contributed: false,
                }),
                '}' | ']' | ')' => pop_matching(&mut delim_stack, ch),
                _ => {}
            }
        }
        if delim_stack.len() > start_len {
            delim_stack[start_len].contributed = true;
        }

        // 4. 若不在花括号块中且行尾为单个 `:`（排除 `::`），开启新冒号缩进层。
        let has_brace_open = delim_stack.iter().any(|d| d.ch == '{');
        if !has_brace_open
            && delim_stack.len() == start_len
            && clean_trimmed.ends_with(':')
            && !clean_trimmed.ends_with("::")
        {
            colon_stack.push(orig_cols);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indents_rust_braces_brackets_and_else_branches() {
        let lines = vec![
            "fn main() {",
            "let items = vec![",
            "1,",
            "2,",
            "];",
            "if !items.is_empty() {",
            "println!(\"{ not brace\"); // { comment",
            "} else {",
            "println!(\"empty\");",
            "}",
            "}",
        ];
        let out = auto_indent_code_block(&lines, 0..=lines.len() - 1, 4);
        assert_eq!(
            out,
            vec![
                "fn main() {",
                "    let items = vec![",
                "        1,",
                "        2,",
                "    ];",
                "    if !items.is_empty() {",
                "        println!(\"{ not brace\"); // { comment",
                "    } else {",
                "        println!(\"empty\");",
                "    }",
                "}",
            ]
        );
    }

    #[test]
    fn handles_nested_call_object_without_double_indent() {
        let lines = vec!["foo({", "a: 1,", "b: [", "2,", "]", "});"];
        let out = auto_indent_code_block(&lines, 0..=lines.len() - 1, 2);
        assert_eq!(
            out,
            vec!["foo({", "  a: 1,", "  b: [", "    2,", "  ]", "});"]
        );
    }

    #[test]
    fn indents_python_colon_blocks_and_partial_range() {
        let lines = vec![
            "def f(x):",
            "if x > 0:",
            "return x",
            "else:",
            "return 0",
        ];
        let out = auto_indent_code_block(&lines, 1..=4, 4);
        assert_eq!(
            out,
            vec!["    if x > 0:", "        return x", "    else:", "        return 0"]
        );
    }
}
