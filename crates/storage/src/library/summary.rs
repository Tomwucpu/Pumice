//! Markdown 文件头部净化摘要提取，复用 `pumice_core` front matter 边界判断。

use std::{fs, io::Read, path::Path};

use pumice_core::markdown::front_matter_bounds;

/// 从文件头部提取最多 2 行净化正文摘要（只读前 2 KiB，跳过 YAML front matter 与冗余标题）。
pub fn extract_summary(path: &Path, title: &str) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let mut buf = vec![0u8; 2048];
    let Ok(n) = file.read(&mut buf) else {
        return String::new();
    };
    buf.truncate(n);
    let raw = match std::str::from_utf8(&buf) {
        Ok(s) => s,
        Err(err) => {
            let valid = err.valid_up_to();
            std::str::from_utf8(&buf[..valid]).unwrap_or("")
        }
    };
    extract_summary_from_text(raw, title)
}

/// 从给定文本提取净化摘要（纯函数，便于单元测试）。
pub fn extract_summary_from_text(raw: &str, title: &str) -> String {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let body = strip_front_matter(text);
    let mut parts = Vec::new();
    let mut total_chars = 0usize;
    let mut skipped_title = false;
    let mut in_fence = false;

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence && trimmed.is_empty() {
            continue;
        }
        let cleaned = clean_summary_line(trimmed);
        if cleaned.is_empty() {
            continue;
        }
        if !skipped_title && parts.is_empty() {
            skipped_title = true;
            if cleaned.eq_ignore_ascii_case(title.trim()) {
                continue;
            }
        }
        total_chars += cleaned.chars().count();
        parts.push(cleaned);
        if total_chars >= 180 || parts.len() >= 4 {
            break;
        }
    }

    parts.join(" ")
}

fn strip_front_matter(text: &str) -> &str {
    let Some((_, close_start)) = front_matter_bounds(text) else {
        return text;
    };
    let end = text[close_start..]
        .find('\n')
        .map_or(text.len(), |i| close_start + i + 1);
    &text[end..]
}

fn clean_summary_line(line: &str) -> String {
    let mut s = line.trim();
    if s.is_empty() {
        return String::new();
    }
    // 跳过 Setext 标题下划线和水平分隔线。
    if s.len() >= 3
        && (s.chars().all(|c| c == '-' || c == ' ')
            || s.chars().all(|c| c == '=' || c == ' ')
            || s.chars().all(|c| c == '*' || c == ' '))
    {
        return String::new();
    }
    // 去掉标题 `#`、引用 `>` 与常见列表前缀。
    loop {
        let before = s;
        s = s.trim_start_matches(['#', '>']).trim_start();
        if let Some(rest) = s
            .strip_prefix("- [ ] ")
            .or_else(|| s.strip_prefix("- [x] "))
            .or_else(|| s.strip_prefix("- [X] "))
            .or_else(|| s.strip_prefix("* [ ] "))
            .or_else(|| s.strip_prefix("* [x] "))
            .or_else(|| s.strip_prefix("* [X] "))
            .or_else(|| s.strip_prefix("- "))
            .or_else(|| s.strip_prefix("* "))
            .or_else(|| s.strip_prefix("+ "))
        {
            s = rest.trim_start();
        } else if let Some(dot) = s.find(". ")
            && dot > 0
            && dot <= 4
            && s[..dot].bytes().all(|b| b.is_ascii_digit())
        {
            s = s[dot + 2..].trim_start();
        }
        if s == before {
            break;
        }
    }

    // 去掉 Markdown 图片 `![alt](url)` 并展开链接 `[text](url)` -> `text`。
    let s = strip_markdown_links(s);
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if matches!(ch, '*' | '_' | '`' | '~' | '=') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_owned()
}

fn strip_markdown_links(mut input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    while let Some(idx) = input.find('[') {
        let is_image = idx > 0 && input.as_bytes()[idx - 1] == b'!';
        let prefix_end = if is_image { idx - 1 } else { idx };
        out.push_str(&input[..prefix_end]);
        let after_bracket = &input[idx + 1..];
        if let Some(close_bracket) = after_bracket.find(']') {
            let label = &after_bracket[..close_bracket];
            let after_close = &after_bracket[close_bracket + 1..];
            if let Some(rest) = after_close.strip_prefix('(')
                && let Some(close_paren) = rest.find(')')
            {
                if !is_image {
                    out.push_str(label);
                }
                input = &rest[close_paren + 1..];
                continue;
            }
        }
        if is_image {
            out.push('!');
        }
        out.push('[');
        input = after_bracket;
    }
    out.push_str(input);
    out
}
