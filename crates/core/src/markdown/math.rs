//! 识别 Typora 的美元定界符，并为常规 Markdown 解析隔离 TeX。

use std::borrow::Cow;

use pulldown_cmark::{Event, Options, Parser, Tag};

use super::{MathKind, MathSpan, Span, scanners::merge_spans};

/// 掩码保持 UTF-8 字节偏移和行号。块公式充当空行，行内公式充当普通文本。
/// `guard_line` 为相对 `source` 的行号，若指定则跳过该行的 `$$` 围栏配对，防止编辑期劫持下文公式。
pub(super) fn prepare<'a>(
    source: &'a str,
    offset: usize,
    options: Options,
    inline: bool,
    guard_line: Option<usize>,
) -> (Cow<'a, str>, Vec<MathSpan>) {
    if !source.contains('$') || (!inline && !source.contains("$$")) {
        return (Cow::Borrowed(source), Vec::new());
    }

    let parser = Parser::new_ext(source, options);
    let mut excluded: Vec<Span> = parser
        .reference_definitions()
        .iter()
        .map(|(_, def)| def.span.clone())
        .collect();
    excluded.extend(parser.into_offset_iter().filter_map(|(event, range)| {
        matches!(
            event,
            Event::Code(_)
                | Event::Start(
                    Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Table(_) | Tag::Image { .. }
                )
                | Event::Html(_)
                | Event::InlineHtml(_)
        )
        .then_some(range)
    }));
    let excluded = merge_spans(excluded);
    let excluded_at = |pos| {
        let i = excluded.partition_point(|span| span.end <= pos);
        excluded.get(i).is_some_and(|span| span.start <= pos)
    };
    let mut lines = Vec::new();
    let mut start = 0;
    for line in source.split_inclusive('\n') {
        lines.push((start, line));
        start += line.len();
    }

    let mut math = Vec::new();
    let mut line_index = 0;
    while let Some(&(start, line)) = lines.get(line_index) {
        if guard_line == Some(line_index) {
            line_index += 1;
            continue;
        }
        if let Some(open) = fence(start, line) {
            if !excluded_at(open.start)
                && let Some((relative, close)) = lines[line_index + 1..]
                    .iter()
                    .enumerate()
                    .find_map(|(i, &(start, line))| {
                        if guard_line == Some(line_index + 1 + i) {
                            return None;
                        }
                        fence(start, line).map(|range| (i, range))
                    })
            {
                line_index += relative + 1;
                let end =
                    lines[line_index].0 + lines[line_index].1.trim_end_matches(['\r', '\n']).len();
                math.push(MathSpan {
                    range: start..end,
                    content: start + line.len()..lines[line_index].0,
                    open,
                    close,
                    kind: MathKind::Display,
                });
            }
        } else if inline && line.contains('$') {
            scan_inline(line, start, &excluded, &mut math);
        }
        line_index += 1;
    }

    if math.is_empty() {
        return (Cow::Borrowed(source), math);
    }
    let mut masked = source.as_bytes().to_vec();
    for formula in &mut math {
        for byte in &mut masked[formula.range.clone()] {
            if !matches!(*byte, b'\r' | b'\n') {
                *byte = match formula.kind {
                    MathKind::Inline => b'x',
                    MathKind::Display => b' ',
                };
            }
        }
        for span in [
            &mut formula.range,
            &mut formula.content,
            &mut formula.open,
            &mut formula.close,
        ] {
            span.start += offset;
            span.end += offset;
        }
    }
    (
        Cow::Owned(String::from_utf8(masked).expect("公式掩码必须保留 UTF-8")),
        math,
    )
}

fn fence(start: usize, line: &str) -> Option<Span> {
    let prefix = line.bytes().take_while(|byte| *byte == b' ').count();
    (prefix <= 3 && line[prefix..].trim_end_matches([' ', '\t', '\r', '\n']) == "$$")
        .then_some(start + prefix..start + prefix + 2)
}

fn scan_inline(line: &str, start: usize, excluded: &[Span], math: &mut Vec<MathSpan>) {
    let mut open: Option<Span> = None;
    let mut cursor = 0;
    while let Some(next) = line[cursor..].find('$') {
        let left = cursor + next;
        let width = line[left..]
            .bytes()
            .take_while(|byte| *byte == b'$')
            .count();
        cursor = left + width;
        if width > 2
            || line[..left]
                .bytes()
                .rev()
                .take_while(|byte| *byte == b'\\')
                .count()
                % 2
                == 1
        {
            continue;
        }
        let token = start + left..start + cursor;
        let excluded_at = excluded.partition_point(|span| span.end <= token.start);
        if excluded
            .get(excluded_at)
            .is_some_and(|span| span.start < token.end)
        {
            open = None;
            continue;
        }
        if let Some(first) = open.take() {
            let excluded_between = excluded.partition_point(|span| span.end <= first.end);
            if first.len() == width
                && first.end < token.start
                && excluded
                    .get(excluded_between)
                    .is_none_or(|span| span.start >= token.start)
                && line[..left]
                    .chars()
                    .next_back()
                    .is_some_and(|ch| !ch.is_whitespace())
                && (width == 2 || !line.as_bytes().get(cursor).is_some_and(u8::is_ascii_digit))
            {
                math.push(MathSpan {
                    range: first.start..token.end,
                    content: first.end..token.start,
                    open: first,
                    close: token,
                    kind: MathKind::Inline,
                });
                continue;
            }
            if first.len() != width {
                open = Some(first);
                continue;
            }
        }
        if line[cursor..]
            .chars()
            .next()
            .is_some_and(|ch| !ch.is_whitespace())
        {
            open = Some(token);
        }
    }
}
