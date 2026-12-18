//! Markdown 行内局部扫描器：Emoji 短码、实体/转义、裸链、高亮、上下标与跳过区间合并。

use super::emoji::{is_emoji_code_byte, lookup_emoji};
use super::model::{
    EmojiSpan, FootnoteRefSpan, Link, Markdown, MarkdownOptions, Replacement, Span, Style, Styled,
    normalize_footnote_key,
};
use super::parse::add_marks;

/// 按起点排序并合并重叠或相邻的区间，避免短内层区间掩蔽长外层区间。
pub(super) fn merge_spans(mut spans: Vec<Span>) -> Vec<Span> {
    spans.retain(|s| s.start < s.end);
    spans.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut()
            && span.start <= last.end
        {
            last.end = last.end.max(span.end);
        } else {
            merged.push(span);
        }
    }
    merged
}

/// 这些区域内不做本地扫描：代码里 `\` 与 `http://` 都是普通文本，
/// 链接语法内部（包括 URL 部分）也不需要再识别。
pub(super) fn build_skip_ranges(result: &Markdown) -> Vec<Span> {
    let mut skip: Vec<Span> = result
        .code_blocks
        .iter()
        .map(|block| block.range.clone())
        .collect();
    skip.extend(
        result
            .styles
            .iter()
            .filter(|style| matches!(style.style, Style::Code | Style::Link | Style::FrontMatter))
            .map(|style| style.range.clone()),
    );
    skip.extend(result.math.iter().map(|formula| formula.range.clone()));
    skip.extend(result.html_blocks.iter().map(|block| block.range.clone()));
    skip.extend(result.pending_fences.iter().map(|fence| fence.line.clone()));
    merge_spans(skip)
}

#[inline]
pub(super) fn is_skipped(skip: &[Span], offset: usize) -> bool {
    let index = skip.partition_point(|span| span.start <= offset);
    index > 0 && offset < skip[index - 1].end
}

/// 只识别普通文本中的已知 `:shortcode:`，保留原始字节供内联展开、源码编辑与撤销使用。
pub(super) fn scan_emoji(raw: &str, start: usize, result: &mut Markdown) {
    if !raw.contains(':') {
        return;
    }
    let mut cursor = 0;
    while let Some(open) = raw[cursor..].find(':') {
        let open = cursor + open;
        let tail = &raw[open + 1..];
        let len = tail
            .bytes()
            .take_while(|b| is_emoji_code_byte(*b))
            .count();
        cursor = open + 1;
        if !tail[len..].starts_with(':') || len == 0 {
            continue;
        }
        let Some(glyph) = lookup_emoji(&tail[..len]) else {
            continue;
        };
        cursor += len + 1;
        result.emojis.push(EmojiSpan {
            range: start + open..start + cursor,
            glyph,
        });
    }
}

/// 把 `Event::Text` 的解码文本与源文逐字符对齐，为转义与实体生成替换映射。
///
/// 对齐一旦失败（解码文本与源文长度/内容不一致）就放弃整段，宁可显示原样
/// 也不能错位替换。逐字符校验保证替换只发生在「源文 token 与解码字符一一对应」的地方。
pub(super) fn text_replacements(source: &str, range: &Span, decoded: &str) -> Vec<Replacement> {
    let mut result = Vec::new();
    let Some(slice) = source.get(range.clone()) else {
        return result;
    };
    let bytes = slice.as_bytes();
    let mut si = 0;
    let mut di = 0;
    while si < bytes.len() && di < decoded.len() {
        let b = bytes[si];
        if b == b'\\' && bytes.get(si + 1).is_some_and(u8::is_ascii_punctuation) {
            let escaped = slice[si + 1..].chars().next();
            let shown = decoded[di..].chars().next();
            if escaped.is_some() && escaped == shown {
                let ch = escaped.unwrap();
                result.push(Replacement {
                    range: range.start + si..range.start + si + 2,
                    text: ch.to_string(),
                });
                si += 2;
                di += ch.len_utf8();
                continue;
            }
        }
        if b == b'&'
            && let Some(semi) = slice[si..].find(';')
            && semi <= 32
            && !slice[si + 1..si + semi]
                .bytes()
                .any(|c| c.is_ascii_whitespace())
        {
            let token = &slice[si..si + semi + 1];
            let shown = decoded[di..].chars().next();
            if shown.is_some() && decode_entity(token) == shown {
                let ch = shown.unwrap();
                result.push(Replacement {
                    range: range.start + si..range.start + si + semi + 1,
                    text: ch.to_string(),
                });
                si += semi + 1;
                di += ch.len_utf8();
                continue;
            }
        }
        // 逐字符对齐校验：不一致说明有未覆盖的解码规则，放弃整段。
        let raw = slice[si..].chars().next();
        let shown = decoded[di..].chars().next();
        if raw.is_none() || shown.is_none() || raw != shown {
            result.clear();
            return result;
        }
        si += raw.unwrap().len_utf8();
        di += shown.unwrap().len_utf8();
    }
    result
}

/// 最小 HTML 实体表：覆盖技术写作常见符号，其余交给「显示原样」。
fn decode_entity(token: &str) -> Option<char> {
    let body = token.strip_prefix('&')?.strip_suffix(';')?;
    if let Some(number) = body.strip_prefix('#') {
        let value = if let Some(hex) = number.strip_prefix(['x', 'X']) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            number.parse::<u32>().ok()?
        };
        return char::from_u32(value);
    }
    Some(match body {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "times" => '×',
        "divide" => '÷',
        "plusmn" => '±',
        "deg" => '°',
        "middot" => '·',
        "bull" => '•',
        "sect" => '§',
        "para" => '¶',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "larr" => '←',
        "rarr" => '→',
        "uarr" => '↑',
        "darr" => '↓',
        "le" => '≤',
        "ge" => '≥',
        "ne" => '≠',
        "infin" => '∞',
        _ => return None,
    })
}

/// 兼容中文标签后紧接正文的写法，例如双星号包住“输入：”后直接跟变量名。
pub(super) fn scan_strong_labels(text: &str, run: Span, result: &mut Markdown) {
    let raw = &text[run.clone()];
    if !raw.contains("：**") {
        return;
    }
    let mut opening = None;
    for (relative, _) in raw.match_indices("**") {
        let pos = run.start + relative;
        let before = &text[..pos];
        let after = &text[pos + 2..];
        if before.ends_with('*')
            || after.starts_with('*')
            || before.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
        {
            continue;
        }
        if before.ends_with('：')
            && after.starts_with(char::is_alphanumeric)
            && let Some(start) = opening.take()
        {
            let owner = start..pos + 2;
            add_marks(result, &owner, [start..start + 2, pos..pos + 2]);
            result.styles.push(Styled {
                range: owner,
                style: Style::Strong,
            });
        } else {
            opening = after
                .chars()
                .next()
                .filter(|c| !c.is_whitespace())
                .map(|_| pos);
        }
    }
}

/// GFM 风格的裸 URL 自动链接。pulldown-cmark 0.13 的 `ENABLE_GFM` 只作用于
/// 引用标签（`> [!NOTE]`），不支持裸 URL，因此这里本地识别。
pub(super) fn scan_bare_urls(text: &str, skip: &[Span], result: &mut Markdown) {
    if !text.contains("http://") && !text.contains("https://") {
        return;
    }
    let mut push = |start: usize, end: usize| {
        let span = start..end;
        let target = text[span.clone()].to_owned();
        result.links.push(Link {
            range: span.clone(),
            target,
            label: String::new(),
        });
        result.styles.push(Styled {
            range: span,
            style: Style::Link,
        });
    };
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_scheme = (bytes[i..].starts_with(b"https://") || bytes[i..].starts_with(b"http://"))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric());
        if is_scheme && !is_skipped(skip, i) {
            let mut end = i;
            while end < bytes.len() {
                let ch = text[end..].chars().next().unwrap();
                if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') {
                    break;
                }
                end += ch.len_utf8();
            }
            // GFM 会去掉结尾的标点与不成对的右括号。
            while end > i {
                let ch = text[..end].chars().next_back().unwrap();
                if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?' | '*' | '_' | '~') {
                    end -= ch.len_utf8();
                    continue;
                }
                if ch == ')' {
                    let opens = text[i..end].matches('(').count();
                    let closes = text[i..end].matches(')').count();
                    if closes > opens {
                        end -= 1;
                        continue;
                    }
                }
                break;
            }
            if end > i + 8 {
                push(i, end);
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

/// 转义序列的显示替换。被转义的字符由 pulldown 拆成独立事件，反斜杠本身
/// 不在任何事件里，只能按源文补扫。`\` + 反斜杠也算一对。
pub(super) fn scan_escapes(text: &str, skip: &[Span], result: &mut Markdown) {
    if !text.contains('\\') {
        return;
    }
    // `text_replacements` 按事件顺序生成；对其按起点排序后即可用二分查重，避免大文件退化为 O(N^2)。
    let pre_len = result.replacements.len();
    result.replacements[..pre_len].sort_by_key(|item| item.range.start);
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\\' && bytes[i + 1].is_ascii_punctuation() && !is_skipped(skip, i) {
            let pre = &result.replacements[..pre_len];
            let idx = pre.partition_point(|item| item.range.end <= i);
            let covered = pre
                .get(idx)
                .is_some_and(|item| item.range.start <= i && i < item.range.end);
            if !covered {
                result.replacements.push(Replacement {
                    range: i..i + 2,
                    text: text[i + 1..].chars().next().unwrap().to_string(),
                });
                i += 2;
                continue;
            }
        }
        i += 1;
    }
}

/// 本地扫描 `==高亮==`。pulldown-cmark 没有这个扩展，跳过代码块、行内代码
/// 与链接（URL 里可能出现 `==`），同一行内成对才生效。
pub(super) fn scan_highlights(text: &str, skip: &[Span], result: &mut Markdown) {
    if !text.contains("==") {
        return;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'=' && bytes[i + 1] == b'=' && !is_skipped(skip, i) {
            let line_end = text[i..].find('\n').map_or(text.len(), |at| i + at);
            let mut j = i + 2;
            let mut close = None;
            while j + 1 < line_end {
                if bytes[j] == b'=' && bytes[j + 1] == b'=' && !is_skipped(skip, j) {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = close
                && !text[i + 2..end].trim().is_empty()
            {
                let span = i..end + 2;
                add_marks(result, &span, [i..i + 2, end..end + 2]);
                result.styles.push(Styled {
                    range: span,
                    style: Style::Highlight,
                });
                i = end + 2;
                continue;
            }
        }
        i += 1;
    }
}

/// 补扫未被 pulldown-cmark 识别的悬空脚注引用 `[^label]`（无对应定义时仍按 Typora 渲染为上标胶囊并提示创建）。
pub(super) fn scan_undefined_footnotes(
    text: &str,
    base_skip: &[Span],
    result: &mut Markdown,
) {
    if !text.contains("[^") {
        return;
    }
    let mut skip = base_skip.to_vec();
    skip.extend(result.footnote_refs.iter().map(|r| r.range.clone()));
    skip.extend(
        result
            .footnote_defs
            .iter()
            .map(|d| d.open.start..d.close.end),
    );
    skip.extend(
        result
            .styles
            .iter()
            .filter(|s| matches!(s.style, Style::Math | Style::Footnote))
            .map(|s| s.range.clone()),
    );
    let skip = merge_spans(skip);

    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'^' && !is_skipped(&skip, i) {
            let escaped = text[..i]
                .bytes()
                .rev()
                .take_while(|&b| b == b'\\')
                .count()
                % 2
                == 1;
            if !escaped {
                let mut j = i + 2;
                let mut valid = true;
                while j < bytes.len() {
                    let b = bytes[j];
                    if b == b'\n' || b == b'\r' || b == b'[' {
                        valid = false;
                        break;
                    }
                    if b == b']' {
                        break;
                    }
                    if is_skipped(&skip, j) {
                        valid = false;
                        break;
                    }
                    j += 1;
                }
                if valid && j > i + 2 && j < bytes.len() && bytes[j] == b']' && bytes.get(j + 1) != Some(&b':') {
                    let range = i..j + 1;
                    let open = i..i + 2;
                    let label = i + 2..j;
                    let close = j..j + 1;
                    let key = normalize_footnote_key(&text[label.clone()]);
                    add_marks(result, &range, [open.clone(), close.clone()]);
                    result.styles.push(Styled {
                        range: range.clone(),
                        style: Style::Footnote,
                    });
                    result.footnote_refs.push(FootnoteRefSpan {
                        range,
                        open,
                        label,
                        close,
                        key,
                    });
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
}

/// 扫描词内上标 `X^2^` 与下标 `H~2~O`（pulldown-cmark 受 CommonMark 侧翼限制无法识别词内 `^`/`~`）。
pub(super) fn scan_sup_sub(
    text: &str,
    options: MarkdownOptions,
    base_skip: &[Span],
    result: &mut Markdown,
) {
    let has_sup = options.superscript && text.contains('^');
    let has_sub = options.subscript && text.contains('~');
    if !has_sup && !has_sub {
        return;
    }
    let mut skip = base_skip.to_vec();
    skip.extend(
        result
            .styles
            .iter()
            .filter(|style| {
                matches!(
                    style.style,
                    Style::Math | Style::Strike | Style::Superscript | Style::Subscript | Style::Footnote
                )
            })
            .map(|style| style.range.clone()),
    );
    skip.extend(
        result
            .footnote_defs
            .iter()
            .map(|def| def.open.start..def.close.end),
    );
    skip.extend(result.markers.iter().map(|mark| mark.token.clone()));
    let skip = merge_spans(skip);

    let escaped = |offset: usize| -> bool {
        text[..offset]
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count()
            % 2
            == 1
    };

    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        let style = match ch {
            b'^' if options.superscript => Some(Style::Superscript),
            b'~' if options.subscript => Some(Style::Subscript),
            _ => None,
        };
        let Some(style) = style else {
            i += 1;
            continue;
        };
        let single = (i == 0 || bytes[i - 1] != ch) && bytes.get(i + 1) != Some(&ch);
        if !single || is_skipped(&skip, i) || escaped(i) {
            i += 1;
            continue;
        }
        let line_end = text[i..].find(['\r', '\n']).map_or(text.len(), |at| i + at);
        let mut j = i + 1;
        let mut spaces = Vec::new();
        let mut close = None;
        while j < line_end {
            if is_skipped(&skip, j) {
                break;
            }
            if bytes[j] == b'\\' && j + 1 < line_end {
                if bytes[j + 1] == b' ' {
                    spaces.push(j..j + 2);
                }
                j += 2;
                continue;
            }
            if bytes[j] == ch {
                if bytes.get(j + 1) != Some(&ch) && j > i + 1 {
                    close = Some(j);
                }
                break;
            }
            let next = text[j..].chars().next().unwrap();
            if next.is_whitespace() {
                break;
            }
            j += next.len_utf8();
        }
        if let Some(end) = close {
            let span = i..end + 1;
            add_marks(result, &span, [i..i + 1, end..end + 1]);
            result.styles.push(Styled { range: span, style });
            for space in spaces {
                result.replacements.push(Replacement {
                    range: space,
                    text: " ".into(),
                });
            }
            i = end + 1;
            continue;
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_spans_collapses_overlapping_and_nested_intervals() {
        let merged = merge_spans(vec![10..50, 15..25, 45..60, 70..80, 80..90]);
        assert_eq!(merged, vec![10..60, 70..90]);
        assert!(is_skipped(&merged, 35));
        assert!(is_skipped(&merged, 55));
        assert!(!is_skipped(&merged, 65));
    }

    #[test]
    fn skip_ranges_prevent_inner_code_from_masking_outer_link() {
        // 链接标签内嵌行内代码后接 ==高亮== 与裸链形状，整段链接都应被跳过。
        let text = "[`code` ==not_highlight== https://inner.test](https://outer.test?q=a==b)";
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        assert!(!md.styles.iter().any(|s| s.style == Style::Highlight));
        assert_eq!(md.links.len(), 1);
        assert_eq!(md.links[0].target, "https://outer.test?q=a==b");
    }

    #[test]
    fn emoji_spans_expand_only_strictly_inside_and_erase_atomically() {
        let text = "hi :smile: :+1: :e-mail:";
        let md = Markdown::parse(text);
        assert_eq!(md.emojis.len(), 3);
        assert_eq!(md.emojis[0].glyph, "😄");
        assert_eq!(md.emojis[1].glyph, "👍");
        assert_eq!(md.emojis[2].glyph, "📧");
        // 左右边界不命中（自动折叠），严格内部命中。
        let first = &md.emojis[0].range;
        assert!(md.emoji_at(first.start).is_none());
        assert!(md.emoji_at(first.end).is_none());
        assert!(md.emoji_at(first.start + 1).is_some());
        assert!(md.emoji_at(first.end - 1).is_some());

        // 紧贴右侧按 Backspace 与左侧按 Delete 整体删除 Emoji。
        let back = crate::plan_backspace(text, crate::Selection::caret(first.end), &md).unwrap();
        assert_eq!(back.range, first.clone());
        assert_eq!(back.replacement, "");
        let fwd = crate::plan_delete(text, crate::Selection::caret(first.start), &md).unwrap();
        assert_eq!(fwd.range, first.clone());
        assert_eq!(fwd.replacement, "");
    }

    #[test]
    fn html_blocks_preserve_details_comments_and_standalone_img() {
        let text = "<!-- note -->\n\n<img src=\"a.png\" />\n\n<details>\n<summary>title</summary>\n\nbody\n\n</details>\n\n<div style=\"color: red;\"><strong>box</strong></div>\n\n<video src=\"v.mp4\"></video>\n";
        let md = Markdown::parse(text);
        assert_eq!(md.pictures.len(), 1);
        assert_eq!(md.html_blocks.len(), 2);
        assert!(text[md.html_blocks[0].range.clone()].starts_with("<div"));
        assert!(text[md.html_blocks[1].range.clone()].starts_with("<video"));

        let tree = crate::BlockTree::build(text, &md);
        assert!(tree.items.iter().any(|n| n.kind == crate::TopBlockKind::Details));
        assert_eq!(
            tree.items
                .iter()
                .filter(|n| n.kind == crate::TopBlockKind::Html)
                .count(),
            2
        );
    }
}
