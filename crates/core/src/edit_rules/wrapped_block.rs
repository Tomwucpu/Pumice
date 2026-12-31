//! 实时模式的块级包裹结构及原子编辑计划。

use super::{EditOptions, EditPlan, edit, effective_newline, replace};
use crate::{CodeBlock, Markdown, MathDelimiter, MathKind, MathSpan, Selection, Span};

#[derive(Clone, Copy)]
enum Kind<'a> {
    Code(&'a CodeBlock),
    DisplayMath(&'a MathSpan),
    EmptyDisplayMath,
    FrontMatter,
    RawHtml,
    Details,
    Setext,
}

struct Container {
    start: usize,
    end: usize,
    keep_open_prefix: bool,
    quote_depth: usize,
}

pub(super) struct WrappedBlock<'a> {
    kind: Kind<'a>,
    pub(super) full_range: Span,
    pub(super) body_range: Span,
    open_wrapper: Span,
    close_wrapper: Span,
    pub(super) empty: bool,
}

fn line_start(text: &str, at: usize) -> usize {
    text.as_bytes()[..at]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |pos| pos + 1)
}

fn line_end(text: &str, start: usize) -> usize {
    let tail = &text[start..];
    start
        + tail[..tail.find('\n').unwrap_or(tail.len())]
            .trim_end_matches('\r')
            .len()
}

fn line_after(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |pos| at + pos + 1)
}

fn previous_line(text: &str, start: usize) -> Option<Span> {
    let end = trim_newline(&text[..start]).len();
    (end < start).then(|| line_start(text, end)..end)
}

fn trim_newline(value: &str) -> &str {
    value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix('\n'))
        .unwrap_or(value)
}

fn overlaps(a: &Span, b: &Span) -> bool {
    a.start < b.end && b.start < a.end
}

fn contains(outer: &Span, inner: &Span) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

fn math_is_wrapped(math: &MathSpan) -> bool {
    math.kind == MathKind::Display || math.delimiter == MathDelimiter::Bracket
}

fn multiline_math(math: &MathSpan) -> bool {
    math.open.end < math.content.start
}

/// 块级公式的可见正文范围，不含容器前缀及闭合围栏前的换行。
pub fn display_math_body_range(text: &str, math: &MathSpan) -> Span {
    if !multiline_math(math) {
        return math.content.clone();
    }
    let end = math.content.start + trim_newline(&text[math.content.clone()]).len();
    let opening_line = line_start(text, math.open.start);
    let prefix = &text[opening_line..math.open.start];
    let first_end = line_end(text, math.content.start).min(end);
    let first_line = &text[math.content.start..first_end];
    math.content.start + math.display_body_prefix_len(prefix, first_line)..end
}

impl<'a> WrappedBlock<'a> {
    fn new(kind: Kind<'a>, full_range: Span, body_range: Span, empty: bool) -> Self {
        Self {
            kind,
            open_wrapper: full_range.start..body_range.start,
            close_wrapper: body_range.end..full_range.end,
            full_range,
            body_range,
            empty,
        }
    }

    fn code(text: &str, md: &Markdown, code: &'a CodeBlock) -> Self {
        let body_end = code.editable_content_end(text);
        let first_end = line_end(text, code.content.start).min(body_end);
        let body_start = md.code_line_content_start(code, code.content.start, first_end);
        let full_end = code.close_line.as_ref().map_or_else(
            || trim_newline(&text[..code.range.end]).len().max(body_end),
            |close| close.end,
        );
        Self::new(
            Kind::Code(code),
            code.range.start..full_end,
            body_start..body_end,
            md.is_single_empty_code_body(code, &text[code.content.clone()]),
        )
    }

    fn math(text: &str, math: &'a MathSpan) -> Self {
        let body = display_math_body_range(text, math);
        let empty = body.is_empty();
        Self::new(Kind::DisplayMath(math), math.range.clone(), body, empty)
    }

    fn front_matter(text: &str, md: &Markdown) -> Option<Self> {
        let body = md.front_matter_body()?;
        let end = body.start + trim_newline(&text[body.clone()]).len();
        let full_end = trim_newline(&text[..md.front_matter.as_ref()?.end]).len();
        Some(Self::new(
            Kind::FrontMatter,
            0..full_end,
            body.start..end,
            body.start == end,
        ))
    }

    fn html(text: &str, md: &Markdown, full: Span) -> Self {
        let (body, own_content) =
            html_body_range(text, md, &full).unwrap_or_else(|| (full.clone(), false));
        let empty = !own_content && text[body.clone()].trim().is_empty();
        Self::new(Kind::RawHtml, full, body, empty)
    }

    pub(super) fn line_body_start(&self, text: &str, md: &Markdown, start: usize) -> usize {
        if start <= self.body_range.start {
            return self.body_range.start;
        }
        let end = line_end(text, start).min(self.body_range.end).max(start);
        match self.kind {
            Kind::Code(code) => md.code_line_content_start(code, start, end),
            Kind::DisplayMath(math) if multiline_math(math) => {
                let opening_line = line_start(text, math.open.start);
                start
                    + math.display_body_prefix_len(
                        &text[opening_line..math.open.start],
                        &text[start..end],
                    )
            }
            Kind::RawHtml => html_line_body_start(text, md, self.full_range.start, start, end),
            Kind::Setext => md.live_content_start(start, &text[start..end]),
            _ => start,
        }
    }

    pub(super) fn is_verbatim(&self) -> bool {
        !matches!(self.kind, Kind::Details | Kind::Setext)
    }

    fn visible_remainder(&self, text: &str, md: &Markdown, range: Span) -> bool {
        let mut start = line_start(text, range.start);
        while start < range.end {
            let end = line_end(text, start).min(range.end);
            let visible = self
                .line_body_start(text, md, start)
                .max(range.start)
                .min(end);
            if !text[visible..end].trim().is_empty() {
                return true;
            }
            start = line_after(text, end);
        }
        false
    }

    fn container(&self, text: &str, md: &Markdown) -> Option<Container> {
        let start = self.full_range.start;
        let line = line_start(text, start);
        let item = md
            .item_mark_at(start)
            .filter(|mark| self.full_range.end <= mark.item.end);
        let quote_depth = md.quote_depth(start);
        let quote = (quote_depth > 0)
            .then(|| {
                md.quotes
                    .iter()
                    .rev()
                    .find(|q| contains(q, &self.full_range))
            })
            .flatten();
        let owner = match (item, quote) {
            (Some(item), Some(quote)) if item.item.start < quote.start => quote,
            (Some(item), _) => &item.item,
            (None, Some(quote)) => quote,
            _ => return None,
        };
        let keep_open_prefix = owner.start >= line
            && (item.is_some_and(|mark| mark.marker.start >= line && mark.marker.end <= start)
                || text[line..start].contains('>'));
        Some(Container {
            start: owner.start,
            end: owner.end,
            keep_open_prefix,
            quote_depth,
        })
    }
}

fn html_line_body_start(
    text: &str,
    md: &Markdown,
    opening: usize,
    start: usize,
    end: usize,
) -> usize {
    let quote_depth = md.quote_depth(opening);
    if quote_depth == 0 && md.item_depth(opening) == 0 {
        return start;
    }
    let prefix = &text[line_start(text, opening)..opening];
    start
        + crate::markdown::parse::nested_code_line_prefix_len(
            &text[start..end],
            quote_depth,
            crate::list::indent_columns_cm(prefix),
        )
}

fn html_body_range(text: &str, md: &Markdown, full: &Span) -> Option<(Span, bool)> {
    let src = &text[full.clone()];
    let trimmed = src.trim();
    let open = trimmed.strip_prefix('<')?;
    let name_len = open
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b':' | b'_'))
        .count();
    if name_len == 0 {
        return None;
    }
    let name = &open[..name_len];
    let mut quote = None;
    let mut opening_end = None;
    for (i, ch) in open.char_indices().skip(name_len) {
        match (quote, ch) {
            (Some(active), ch) if active == ch => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, '>') => {
                opening_end = Some(i + 2);
                break;
            }
            _ => {}
        }
    }
    let open_end = opening_end?;
    let close_start = trimmed.rfind("</")?;
    let close_name = trimmed[close_start + 2..].strip_suffix('>')?.trim_end();
    if !close_name.eq_ignore_ascii_case(name)
        || close_start < open_end
        || trimmed[..open_end].ends_with("/>")
    {
        return None;
    }
    let base = full.start + src.len() - src.trim_start().len();
    let mut start = base + open_end;
    let mut end = base + close_start;
    // 独占一行的开闭标签保留换行与延续行前缀，清空正文后原始 HTML 块仍合法。
    let opening_line_end = line_end(text, start);
    if opening_line_end < end && text[start..opening_line_end].trim().is_empty() {
        let next = line_after(text, opening_line_end);
        let next_end = line_end(text, next).min(end);
        start = html_line_body_start(text, md, full.start, next, next_end);
    }
    let closing_line = line_start(text, end);
    let closing_end = line_end(text, closing_line);
    let before_close = html_line_body_start(text, md, full.start, closing_line, closing_end);
    if closing_line >= start && before_close <= end && text[before_close..end].trim().is_empty() {
        end = trim_newline(&text[..closing_line]).len().max(start);
    }
    Some((start..end, crate::html_tag_has_own_content(name)))
}

fn details_blocks<'a>(text: &str, md: &Markdown) -> Vec<WrappedBlock<'a>> {
    let mut blocks = Vec::new();
    let mut openings = Vec::new();
    let mut comment_end = 0;
    for (at, _) in text.match_indices('<') {
        let tag = &text[at..];
        let possible_wrapper = tag
            .as_bytes()
            .get(..8)
            .is_some_and(|value| value.eq_ignore_ascii_case(b"<details"))
            || tag
                .as_bytes()
                .get(..9)
                .is_some_and(|value| value.eq_ignore_ascii_case(b"</details"));
        if !possible_wrapper && !tag.starts_with("<!--") {
            continue;
        }
        if at < comment_end
            || md.code_block_at(at).is_some()
            || md.html_block_at(at).is_some()
            || md
                .math_overlapping(at, at + 1)
                .is_some_and(|math| math.kind == MathKind::Display && math.range.contains(&at))
            || md
                .front_matter
                .as_ref()
                .is_some_and(|span| span.contains(&at))
        {
            continue;
        }
        if let Some(comment) = text[at..].strip_prefix("<!--") {
            comment_end = comment.find("-->").map_or(text.len(), |i| at + 7 + i);
            continue;
        }
        let start = line_start(text, at);
        if at - start > 3 || !text[start..at].bytes().all(|byte| byte == b' ') {
            continue;
        }
        let end = line_end(text, at);
        let raw = text[at..end].trim_end();
        let opening = raw
            .as_bytes()
            .get(..8)
            .is_some_and(|tag| tag.eq_ignore_ascii_case(b"<details"))
            && matches!(raw.as_bytes().get(8), Some(b'>' | b' ' | b'\t'))
            && raw.ends_with('>');
        if opening {
            let summary_start = line_after(text, end);
            let summary_end = line_end(text, summary_start);
            let summary = text[summary_start..summary_end].trim().to_ascii_lowercase();
            let blank = line_after(text, summary_end);
            let blank_end = line_end(text, blank);
            let valid = blank < text.len()
                && summary.starts_with("<summary")
                && summary.ends_with("</summary>")
                && text[blank..blank_end].trim().is_empty();
            openings.push(valid.then_some((start, blank, line_after(text, blank_end))));
        } else if raw.eq_ignore_ascii_case("</details>")
            && let Some(Some((opening, blank, first_body))) = openings.pop()
        {
            // 保留隔开 summary 和 Markdown 正文的空行，并把末尾空行留给闭标签。
            let body = &text[first_body..start];
            let trimmed = body.trim_matches(['\r', '\n']);
            let visible_start =
                first_body + body.len() - body.trim_start_matches(['\r', '\n']).len();
            let range = if trimmed.trim().is_empty() {
                let empty_at = if first_body < start {
                    first_body
                } else {
                    blank
                };
                empty_at..empty_at
            } else {
                visible_start..visible_start + trimmed.len()
            };
            let empty = range.is_empty();
            blocks.push(WrappedBlock::new(Kind::Details, opening..end, range, empty));
        }
    }
    blocks
}

fn html_root_ranges(text: &str, md: &Markdown, full: Span) -> Vec<Span> {
    let mut ranges = Vec::new();
    let mut start = full.start;
    while let Some(length) =
        crate::markdown::html_block::first_html_root_end(&text[start..full.end])
    {
        let end = line_end(text, start + length);
        if end >= full.end || !text[start + length..end].trim().is_empty() {
            break;
        }
        let next = line_after(text, end);
        let next_end = line_end(text, next);
        let visible = html_line_body_start(text, md, start, next, next_end);
        let next_root = next_end - text[visible..next_end].trim_start().len();
        if next_root >= full.end || !text[next_root..].starts_with('<') {
            break;
        }
        // 相邻根元素可共用一张 HTML 卡片，但跨边界删改与单光标边界均按实际包裹标签拆分。
        ranges.push(start..end);
        start = next_root;
    }
    ranges.push(start..full.end);
    ranges
}

fn collect_wrapped_blocks<'a>(text: &str, md: &'a Markdown) -> Vec<WrappedBlock<'a>> {
    let mut blocks = details_blocks(text, md);
    blocks.extend(
        md.code_blocks
            .iter()
            .filter(|code| code.fenced)
            .map(|code| WrappedBlock::code(text, md, code)),
    );
    blocks.extend(
        md.math
            .iter()
            .filter(|math| math_is_wrapped(math))
            .map(|math| WrappedBlock::math(text, math)),
    );
    blocks.extend(WrappedBlock::front_matter(text, md));
    for html in &md.html_blocks {
        for root in html_root_ranges(text, md, html.range.clone()) {
            blocks.push(WrappedBlock::html(text, md, root));
        }
    }
    blocks.extend(
        text.match_indices("\\[\\]")
            .filter_map(|(at, _)| empty_math_on_line(text, md, line_start(text, at))),
    );
    blocks
}

fn empty_math_on_line(text: &str, md: &Markdown, start: usize) -> Option<WrappedBlock<'static>> {
    let end = line_end(text, start);
    let raw = &text[start..end];
    let body = raw.trim_end_matches([' ', '\t']);
    let count = body.len() - body.trim_start_matches(' ').len();
    let opening = start + count;
    if count > 3
        || &body[count..] != "\\[\\]"
        || md.code_block_at(opening).is_some()
        || md.html_block_at(opening).is_some()
        || md
            .front_matter
            .as_ref()
            .is_some_and(|span| span.contains(&opening))
        || md.math_overlapping(opening, end).is_some()
    {
        return None;
    }
    let center = opening + 2;
    Some(WrappedBlock::new(
        Kind::EmptyDisplayMath,
        opening..end,
        center..center,
        true,
    ))
}

pub(super) fn wrapped_block_at<'a>(
    text: &str,
    md: &'a Markdown,
    at: usize,
) -> Option<WrappedBlock<'a>> {
    let probes = [Some(at), at.checked_sub(1)];
    let in_range =
        |block: &WrappedBlock<'_>| block.full_range.start <= at && at <= block.full_range.end;
    for block in probes
        .into_iter()
        .flatten()
        .filter_map(|probe| md.code_block_at(probe))
    {
        if block.fenced {
            let wrapped = WrappedBlock::code(text, md, block);
            if in_range(&wrapped) {
                return Some(wrapped);
            }
        }
    }
    let math = md.math.partition_point(|m| m.range.end < at);
    if let Some(math) = md
        .math
        .get(math)
        .filter(|m| m.range.start <= at && math_is_wrapped(m))
    {
        return Some(WrappedBlock::math(text, math));
    }
    if let Some(front) = WrappedBlock::front_matter(text, md).filter(&in_range) {
        return Some(front);
    }
    for block in probes
        .into_iter()
        .flatten()
        .filter_map(|probe| md.html_block_at(probe))
    {
        for root in html_root_ranges(text, md, block.range.clone()) {
            let wrapped = WrappedBlock::html(text, md, root);
            if in_range(&wrapped) {
                return Some(wrapped);
            }
        }
    }
    if let Some(empty) = empty_math_on_line(text, md, line_start(text, at)).filter(&in_range) {
        return Some(empty);
    }
    details_blocks(text, md)
        .into_iter()
        .filter(in_range)
        .min_by_key(|block| block.full_range.len())
}

fn separator_line(text: &str, range: &Span, quote_depth: usize) -> bool {
    let value = &text[range.clone()];
    value.trim().is_empty()
        || (quote_depth > 0
            && crate::list::is_pure_quote_blank_line(value)
            && crate::list::quote_depth_of(value) == quote_depth)
}

fn nonblank_before(text: &str, start: usize, limit: usize, quote_depth: usize) -> Option<Span> {
    let mut current = start;
    while let Some(prev) = previous_line(text, current).filter(|line| line.end >= limit) {
        if !separator_line(text, &prev, quote_depth) {
            return Some(prev);
        }
        current = prev.start;
    }
    None
}

fn nonblank_after(text: &str, start: usize, limit: usize, quote_depth: usize) -> Option<Span> {
    let mut current = start;
    while current < limit {
        let line = current..line_end(text, current);
        if !separator_line(text, &line, quote_depth) {
            return Some(line);
        }
        current = line_after(text, line.end);
    }
    None
}

fn safe_caret_end(text: &str, md: &Markdown, line: &Span, inline_math: bool) -> usize {
    if let Some(other) =
        wrapped_block_at(text, md, line.end).filter(|other| line.end > other.body_range.end)
    {
        return other.body_range.end;
    }
    if md.setext_underline(line.start)
        && let Some(heading) = md.headings.iter().find(|h| {
            h.underline
                .as_ref()
                .is_some_and(|ul| ul.start == line.start)
        })
    {
        let ul_start = heading.underline.as_ref().unwrap().start;
        return trim_newline(&text[..ul_start]).len();
    }
    if line.end > 0
        && let Some(tbl) = md
            .tables
            .iter()
            .find(|t| t.start <= line.end - 1 && line.end - 1 < t.end)
    {
        let spans = crate::Table::raw_cell_spans_with(&text[tbl.clone()], inline_math);
        if let Some(rel) = spans.last().and_then(|row| row.last()) {
            return tbl.start + rel.end;
        }
    }
    line.end
}

fn safe_caret_start(text: &str, md: &Markdown, line: &Span, inline_math: bool) -> usize {
    let raw = &text[line.clone()];
    let probe = line.start + raw.len() - raw.trim_start().len();
    if let Some(other) = wrapped_block_at(text, md, line.start)
        .or_else(|| wrapped_block_at(text, md, probe))
        .filter(|other| other.full_range.start >= line.start)
    {
        return other.body_range.start;
    }
    if let Some(tbl) = md
        .tables
        .iter()
        .find(|t| t.start >= line.start && t.start <= line.end)
    {
        let spans = crate::Table::raw_cell_spans_with(&text[tbl.clone()], inline_math);
        if let Some(rel) = spans.first().and_then(|row| row.first()) {
            return tbl.start + rel.start;
        }
    }
    md.live_content_start(line.start, raw)
}

/// 删除一个完整包裹块，保留同一列表项或引用中的其余内容。
pub(super) fn plan_delete_wrapped_block(
    text: &str,
    md: &Markdown,
    block: &WrappedBlock<'_>,
    nl: &str,
    prefer_caret_before: bool,
) -> EditPlan {
    let start = line_start(text, block.full_range.start);
    let end = block.full_range.end;
    let after = line_after(text, end);
    if let Some(container) = block.container(text, md) {
        if container.keep_open_prefix {
            return replace(block.full_range.clone(), "");
        }

        let before = nonblank_before(text, start, container.start, container.quote_depth);
        let next = nonblank_after(text, after, container.end, container.quote_depth);
        return match (before, next) {
            (Some(before), Some(next)) => {
                // 原有引用空行使用同层级标记，列表空行沿用普通换行。
                let blank = [previous_line(text, start), previous_line(text, next.start)]
                    .into_iter()
                    .flatten()
                    .find(|line| separator_line(text, line, container.quote_depth));
                let mut sep = nl.to_owned();
                if let Some(blank) = blank {
                    sep.push_str(&text[blank].trim_end());
                    sep.push_str(nl);
                }
                let caret = if prefer_caret_before {
                    safe_caret_end(text, md, &before, true)
                } else {
                    before.end + sep.len() + safe_caret_start(text, md, &next, true) - next.start
                };
                edit(before.end..next.start, sep, caret)
            }
            (Some(before), None) => {
                let mut stop = end;
                let mut next = after;
                while next < container.end {
                    let line = next..line_end(text, next);
                    if !separator_line(text, &line, container.quote_depth) {
                        break;
                    }
                    stop = line.end;
                    next = line_after(text, stop);
                }
                let caret = safe_caret_end(text, md, &before, true);
                edit(before.end..stop, "", caret)
            }
            (None, Some(next)) => {
                let caret = start + safe_caret_start(text, md, &next, true) - next.start;
                edit(start..next.start, "", caret)
            }
            (None, None) => {
                let prefix = &text[start..block.full_range.start];
                edit(start..end, prefix, start + prefix.len())
            }
        };
    }

    let before = nonblank_before(text, start, 0, 0);
    let next = nonblank_after(text, after, text.len(), 0);
    match (before, next) {
        (Some(before), Some(next)) => {
            let sep = format!("{nl}{nl}");
            let previous_is_hidden = wrapped_block_at(text, md, before.end)
                .is_some_and(|other| before.end > other.body_range.end)
                || md.setext_underline(before.start)
                || (before.end > 0
                    && md
                        .tables
                        .iter()
                        .any(|t| t.start <= before.end - 1 && before.end - 1 < t.end));
            let caret = if prefer_caret_before && !previous_is_hidden {
                before.end
            } else {
                before.end + sep.len() + safe_caret_start(text, md, &next, true) - next.start
            };
            edit(before.end..next.start, sep, caret)
        }
        (Some(before), None) => {
            let caret = safe_caret_end(text, md, &before, true);
            edit(before.end..text.len(), "", caret)
        }
        (None, Some(next)) => {
            let caret = safe_caret_start(text, md, &next, true) - next.start;
            edit(0..next.start, "", caret)
        }
        (None, None) => replace(0..text.len(), ""),
    }
}

/// 块内删除钳制在可编辑正文，合并续行时同时移除隐藏前缀。
pub(super) fn plan_inside_wrapped_block_erase(
    text: &str,
    at: usize,
    md: &Markdown,
    block: &WrappedBlock<'_>,
    forward: bool,
    nl: &str,
) -> Option<EditPlan> {
    let body = &block.body_range;

    // 语言输入框仍能编辑开围栏上的信息串。
    if let Kind::Code(code) = block.kind
        && at >= code.info_span.start
        && at <= code.info_span.end
        && ((forward && at < code.info_span.end) || (!forward && at > code.info_span.start))
    {
        return None;
    }
    let body_boundary = if forward {
        at >= body.end
    } else {
        at <= body.start
    };
    let empty_details_body = matches!(block.kind, Kind::Details)
        && block.empty
        && line_start(text, at) >= line_start(text, body.start)
        && text[line_start(text, at)..line_end(text, at)]
            .trim()
            .is_empty();
    if block.empty && (body_boundary || at == body.start || empty_details_body) {
        return Some(plan_delete_wrapped_block(text, md, block, nl, !forward));
    }
    if body_boundary || at < body.start || at > body.end {
        return Some(edit(at..at, "", at));
    }
    if matches!(block.kind, Kind::Details) {
        return None;
    }

    let line = line_start(text, at);
    if forward && at == line_end(text, line) {
        let after = line_after(text, at);
        if after <= body.end {
            let visible = block.line_body_start(text, md, after);
            if after < visible {
                return Some(replace(at..visible, ""));
            }
        }
    } else if !forward && at <= block.line_body_start(text, md, line) {
        if let Some(before) = previous_line(text, line).filter(|line| line.end >= body.start) {
            let visible = block.line_body_start(text, md, line);
            return Some(replace(before.end..visible, ""));
        }
    }
    None
}

/// 行剪切可以一步删除当前没有可见正文的包裹块。
pub fn plan_empty_wrapped_block_at(
    text: &str,
    md: &Markdown,
    at: usize,
    opts: &EditOptions,
) -> Option<EditPlan> {
    let block = wrapped_block_at(text, md, at)?;
    if !block.empty || !contains(&block.body_range, &(at..at)) {
        return None;
    }
    let nl = effective_newline(text, opts.default_line_ending);
    Some(plan_delete_wrapped_block(text, md, &block, nl, false))
}

/// 判断给定行是否正好是某个包裹块的开围栏行（`opening_edge == true`）或闭围栏行（`false`）。
pub(super) fn wrapped_block_at_line_edge<'a>(
    text: &str,
    md: &'a Markdown,
    line: &Span,
    opening_edge: bool,
) -> Option<WrappedBlock<'a>> {
    let raw = &text[line.clone()];
    let probe = if opening_edge {
        md.live_content_start(line.start, raw)
    } else {
        line.end
    };
    let wrapped = wrapped_block_at(text, md, probe).or_else(|| {
        // 顶层围栏允许至多三个前导空格，实时前缀查询不会跳过这些空格。
        wrapped_block_at(text, md, line.start + raw.len() - raw.trim_start().len())
    })?;
    let edge = if opening_edge {
        wrapped.full_range.start
    } else {
        wrapped.full_range.end
    };
    (line.start <= edge && edge <= line.end).then_some(wrapped)
}

/// 在真正跨块向相邻包裹块合并时：空块一步删除，非空块保护围栏（退格安全进入块末，前向删除保持不动）。
pub(super) fn plan_erase_adjacent_wrapped_block(
    text: &str,
    md: &Markdown,
    at: usize,
    adjacent_line: &Span,
    forward: bool,
    nl: &str,
) -> Option<EditPlan> {
    let wrapped = wrapped_block_at_line_edge(text, md, adjacent_line, forward)?;
    if wrapped.empty {
        return Some(plan_delete_wrapped_block(text, md, &wrapped, nl, !forward));
    }
    let caret = if forward { at } else { wrapped.body_range.end };
    Some(edit(at..at, "", caret))
}

fn all_selection_candidate_blocks<'a>(text: &str, md: &'a Markdown) -> Vec<WrappedBlock<'a>> {
    let mut blocks = collect_wrapped_blocks(text, md);
    blocks.extend(md.headings.iter().filter_map(|heading| {
        let underline = heading.underline.as_ref()?;
        let start = heading.range.start;
        let end = trim_newline(&text[..underline.start]).len();
        let body_start = md.live_content_start(start, &text[start..line_end(text, start)]);
        (body_start <= end)
            .then(|| WrappedBlock::new(Kind::Setext, start..underline.end, body_start..end, false))
    }));
    blocks
}

fn selection_blocks<'a>(text: &str, md: &'a Markdown, selection: &Span) -> Vec<WrappedBlock<'a>> {
    let mut blocks = all_selection_candidate_blocks(text, md);
    blocks.retain(|block| {
        overlaps(&block.full_range, selection)
            && !(matches!(block.kind, Kind::Details | Kind::Setext)
                && contains(&block.body_range, selection))
    });
    blocks.sort_by_key(|block| {
        (
            block.full_range.start,
            std::cmp::Reverse(block.full_range.end),
        )
    });
    blocks
}

/// 若 `start` 正好位于顶层 ATX 标题 `# ` 之后，删除整行标题正文跨入后续块时一并吸收孤立的 `# `。
fn expand_empty_atx_heading_prefix(text: &str, md: &Markdown, start: usize) -> usize {
    let lstart = line_start(text, start);
    if start <= lstart {
        return start;
    }
    let lend = line_end(text, lstart);
    if let Some(prefix) = md.heading_prefix_range(lstart, &text[lstart..lend])
        && start == prefix.end
        && text[lstart..prefix.start].trim().is_empty()
    {
        return lstart;
    }
    start
}

/// 保护恰好贴在包裹块外边界开始或结束的选区，避免删去分隔换行把普通文字或标题直接拼到围栏行上。
fn plan_boundary_touching_selection(
    text: &str,
    md: &Markdown,
    range: &Span,
    nl: &str,
    insert_text: &str,
) -> Option<EditPlan> {
    let blocks = all_selection_candidate_blocks(text, md);
    let left_block = blocks
        .iter()
        .find(|block| block.full_range.end == range.start);
    let right_block = blocks.iter().find(|block| {
        block.full_range.start == range.end
            || (line_start(text, block.full_range.start) == range.end
                && text[range.end..block.full_range.start]
                    .bytes()
                    .all(|b| b == b' ' || b == b'\t'))
    });
    if left_block.is_none() && right_block.is_none() {
        return None;
    }

    match (left_block, right_block) {
        (Some(left), Some(right)) => {
            if insert_text.is_empty() {
                let sep = format!("{nl}{nl}");
                let caret = range.start + sep.len() + right.body_range.start - range.end;
                return Some(edit(range.start..range.end, sep, caret));
            }
            let opts = EditOptions::default();
            let prefixed_insert =
                super::paste::prefix_multiline_for_container(text, md, range.start, insert_text, &opts);
            let lead = join_blocks(text, left.full_range.end, range.end, nl);
            let mut repl = format!("{lead}{prefixed_insert}");
            let caret = range.start + repl.len();
            if !prefixed_insert.ends_with('\n') {
                repl.push_str(nl);
                repl.push_str(nl);
            } else if matches!(right.kind, Kind::Setext)
                && !prefixed_insert.ends_with("\n\n")
                && !prefixed_insert.ends_with("\r\n\r\n")
            {
                repl.push_str(nl);
            }
            Some(edit(range.start..range.end, repl, caret))
        }
        (Some(left), None) => {
            let line = line_start(text, range.end);
            let lend = line_end(text, line);
            if range.end == lend && insert_text.is_empty() {
                return None;
            }
            let mut repl = join_blocks(text, left.full_range.end, range.end, nl);
            if range.end < lend {
                let visible = md.live_content_start(line, &text[line..lend]);
                if line < visible && visible <= range.end {
                    repl.push_str(&text[line..visible]);
                }
            }
            let opts = EditOptions::default();
            let prefixed_insert = if range.end > line {
                super::paste::prefix_multiline_for_container(text, md, range.end, insert_text, &opts)
            } else {
                insert_text.to_owned()
            };
            repl.push_str(&prefixed_insert);
            let caret = range.start + repl.len();
            Some(edit(range.start..range.end, repl, caret))
        }
        (None, Some(right)) => {
            let start = if insert_text.is_empty() {
                expand_empty_atx_heading_prefix(text, md, range.start)
            } else {
                range.start
            };
            let need_sep = if insert_text.is_empty() {
                start != line_start(text, start)
            } else if insert_text.ends_with('\n') {
                matches!(right.kind, Kind::Setext)
                    && !insert_text.ends_with("\n\n")
                    && !insert_text.ends_with("\r\n\r\n")
            } else {
                true
            };
            if !need_sep {
                if start != range.start {
                    return Some(edit(start..range.end, "", start + right.body_range.start - range.end));
                }
                return None;
            }
            let tail_line = line_start(text, right.full_range.start);
            let before = nonblank_before(text, tail_line, 0, 0).map_or(tail_line, |l| l.end);
            let opts = EditOptions::default();
            let prefixed_insert = if start > line_start(text, start) {
                super::paste::prefix_multiline_for_container(text, md, start, insert_text, &opts)
            } else {
                insert_text.to_owned()
            };
            let mut repl = prefixed_insert.clone();
            let caret = start + repl.len();
            if prefixed_insert.ends_with('\n') {
                repl.push_str(nl);
            } else {
                repl.push_str(&join_blocks(text, before, tail_line, nl));
            }
            Some(edit(start..range.end, repl, caret))
        }
        (None, None) => None,
    }
}

/// 键入与粘贴优先处理触及包裹边界的选区，避免行内规则先改写围栏。
pub fn is_wrapped_block_boundary_selection(text: &str, sel: Selection, md: &Markdown) -> bool {
    let range = sel.range();
    if range.is_empty() || range.end > text.len() {
        return false;
    }
    if selection_blocks(text, md, &range)
        .iter()
        .any(|block| !contains(&block.body_range, &range) || range == block.full_range)
    {
        return true;
    }
    let blocks = all_selection_candidate_blocks(text, md);
    blocks.iter().any(|block| {
        block.full_range.end == range.start
            || block.full_range.start == range.end
            || (line_start(text, block.full_range.start) == range.end
                && text[range.end..block.full_range.start]
                    .bytes()
                    .all(|b| b == b' ' || b == b'\t'))
    })
}

fn whole_start(text: &str, md: &Markdown, block: &WrappedBlock<'_>) -> usize {
    if block
        .container(text, md)
        .is_some_and(|owner| owner.keep_open_prefix)
    {
        block.full_range.start
    } else {
        line_start(text, block.full_range.start)
    }
}

fn join_blocks(text: &str, before: usize, after: usize, nl: &str) -> String {
    let count = text[before..after]
        .split_inclusive('\n')
        .take_while(|line| line.ends_with('\n') && line.trim().is_empty())
        .count();
    nl.repeat(count.clamp(1, 2))
}

fn trim_cross_selection(text: &str, mut range: Span, nl: &str) -> EditPlan {
    let has_left = !text[..range.start].trim().is_empty();
    let has_right = !text[range.end..].trim().is_empty();
    if !has_left {
        range.start = 0;
    }
    if !has_right {
        range.end = text.len();
    }
    if !has_left && has_right && range.end == line_end(text, range.end) {
        range.end = nonblank_after(text, line_after(text, range.end), text.len(), 0)
            .map_or(text.len(), |line| line.start);
    }
    if has_left && !has_right && range.start == line_start(text, range.start) {
        range.start = nonblank_before(text, range.start, 0, 0).map_or(0, |line| line.end);
    }
    if has_left
        && has_right
        && range.start == line_start(text, range.start)
        && range.end == line_end(text, range.end)
        && let Some(before) = nonblank_before(text, range.start, 0, 0)
        && let Some(after) = nonblank_after(text, line_after(text, range.end), text.len(), 0)
    {
        return edit(before.end..after.start, format!("{nl}{nl}"), before.end);
    }
    replace(range, "")
}

fn nested_at<'a, 'md>(
    blocks: &'a [WrappedBlock<'md>],
    owner: &WrappedBlock<'md>,
    at: usize,
) -> Option<&'a WrappedBlock<'md>> {
    if !matches!(owner.kind, Kind::Details) {
        return None;
    }
    blocks.iter().find(|child| {
        owner.full_range != child.full_range
            && contains(&owner.body_range, &child.full_range)
            && child.full_range.start < at
            && at < child.full_range.end
    })
}

fn visible_head(
    text: &str,
    md: &Markdown,
    blocks: &[WrappedBlock<'_>],
    block: &WrappedBlock<'_>,
    at: usize,
) -> bool {
    let at = at.clamp(block.body_range.start, block.body_range.end);
    if let Some(child) = nested_at(blocks, block, at) {
        return block.visible_remainder(text, md, block.body_range.start..child.full_range.start)
            || visible_head(text, md, blocks, child, at);
    }
    block.visible_remainder(text, md, block.body_range.start..at)
}

fn visible_tail(
    text: &str,
    md: &Markdown,
    blocks: &[WrappedBlock<'_>],
    block: &WrappedBlock<'_>,
    at: usize,
) -> bool {
    let at = at.clamp(block.body_range.start, block.body_range.end);
    if let Some(child) = nested_at(blocks, block, at) {
        return block.visible_remainder(text, md, child.full_range.end..block.body_range.end)
            || visible_tail(text, md, blocks, child, at);
    }
    block.visible_remainder(text, md, at..block.body_range.end)
}

fn head_fragment(
    text: &str,
    md: &Markdown,
    blocks: &[WrappedBlock<'_>],
    block: &WrappedBlock<'_>,
    at: usize,
    insert_text: &str,
) -> (usize, String) {
    let at = at.clamp(block.body_range.start, block.body_range.end);
    let (start, mut fragment) = if let Some(child) = nested_at(blocks, block, at) {
        if visible_head(text, md, blocks, child, at) {
            head_fragment(text, md, blocks, child, at, insert_text)
        } else {
            let start = if insert_text.is_empty() {
                text[..whole_start(text, md, child)]
                    .trim_end_matches(['\r', '\n'])
                    .len()
            } else {
                whole_start(text, md, child)
            };
            (start.max(block.body_range.start), insert_text.to_owned())
        }
    } else {
        (at, insert_text.to_owned())
    };
    fragment.push_str(&text[block.close_wrapper.clone()]);
    (start, fragment)
}

fn tail_fragment(
    text: &str,
    md: &Markdown,
    blocks: &[WrappedBlock<'_>],
    block: &WrappedBlock<'_>,
    at: usize,
) -> (String, usize) {
    let start = line_start(text, block.full_range.start);
    let open = &text[start..block.open_wrapper.end];
    let visible = block.line_body_start(text, md, line_start(text, at));
    let at = at
        .max(visible)
        .max(block.body_range.start)
        .min(block.body_range.end);
    // 详情正文中的子块也要在选区端点处保持闭合。
    if let Some(child) = nested_at(blocks, block, at) {
        if visible_tail(text, md, blocks, child, at) {
            let (fragment, caret) = tail_fragment(text, md, blocks, child, at);
            return (
                format!(
                    "{open}{fragment}{}",
                    &text[child.full_range.end..block.full_range.end]
                ),
                open.len() + caret,
            );
        }
        let rest = &text[child.full_range.end..block.full_range.end];
        return (
            format!("{open}{}", rest.trim_start_matches(['\r', '\n'])),
            open.len(),
        );
    }
    (
        format!("{open}{}", &text[at..block.full_range.end]),
        open.len(),
    )
}

/// 规划块内清空及跨块删改，半跨块只重建仍含可见正文的包裹结构。
pub fn plan_wrapped_block_selection_edit(
    text: &str,
    sel: Selection,
    md: &Markdown,
    opts: &EditOptions,
    insert_text: &str,
) -> Option<EditPlan> {
    let range = sel.range();
    if range.is_empty() || range.end > text.len() {
        return None;
    }
    let nl = effective_newline(text, opts.default_line_ending);
    if insert_text.is_empty()
        && let Some(html) = md.html_block_at(range.start)
        && range == html.range
    {
        let block = WrappedBlock::html(text, md, html.range.clone());
        return Some(plan_delete_wrapped_block(text, md, &block, nl, false));
    }
    let blocks = selection_blocks(text, md, &range);
    let Some(first) = blocks.first() else {
        return plan_boundary_touching_selection(text, md, &range, nl, insert_text);
    };
    // 再次 Ctrl+A 选中整篇文档时，即使全文只有一个包裹块，也按文档选区处理。
    if range == (0..text.len()) {
        return Some(replace(range, insert_text));
    }
    if let Some(block) = blocks.iter().rev().find(|block| {
        contains(&block.full_range, &range) && !matches!(block.kind, Kind::Details | Kind::Setext)
    }) {
        if matches!(block.kind, Kind::RawHtml)
            && range == block.full_range
            && insert_text.is_empty()
        {
            return Some(plan_delete_wrapped_block(text, md, block, nl, false));
        }
        let body = &block.body_range;
        let start = range.start.clamp(body.start, body.end);
        let end = range.end.clamp(body.start, body.end);
        let start_line = line_start(text, start);
        if insert_text.is_empty()
            && range.end > body.end
            && start > body.start
            && start == block.line_body_start(text, md, start_line)
            && let Some(previous) = previous_line(text, start_line)
        {
            // 按行剪切末尾正文时，保留围栏所需的换行，移除被剪行之前的分隔换行。
            return Some(replace(previous.end..end, ""));
        }
        if matches!(block.kind, Kind::EmptyDisplayMath) && insert_text.is_empty() {
            return Some(plan_delete_wrapped_block(text, md, block, nl, false));
        }
        if body.is_empty()
            && !insert_text.is_empty()
            && matches!(
                block.kind,
                Kind::Code(_) | Kind::FrontMatter | Kind::DisplayMath(_)
            )
            && start == line_start(text, start)
            && start < block.full_range.end
        {
            // 相邻的开闭围栏之间尚无正文行时，先为新正文补一条独立行并保留闭围栏容器前缀。
            let prefixed = super::paste::prefix_multiline_for_container(
                text,
                md,
                block.full_range.start,
                insert_text,
                opts,
            );
            let close_line_start = line_start(text, block.close_wrapper.start);
            let close_prefix = if close_line_start <= block.close_wrapper.start
                && !matches!(block.kind, Kind::FrontMatter)
            {
                let raw_close = &text[close_line_start..block.close_wrapper.end];
                let ws_or_q = raw_close
                    .bytes()
                    .take_while(|&b| matches!(b, b' ' | b'\t' | b'>'))
                    .count();
                &raw_close[..ws_or_q]
            } else {
                ""
            };
            let caret = start + prefixed.len();
            let mut repl = prefixed;
            if !repl.ends_with('\n') {
                repl.push_str(nl);
            }
            repl.push_str(close_prefix);
            return Some(edit(start..end, repl, caret));
        }
        let prefixed = if !insert_text.is_empty() && insert_text.contains(['\n', '\r']) {
            super::paste::prefix_multiline_for_container(text, md, start, insert_text, opts)
        } else {
            insert_text.to_owned()
        };
        return Some(replace(start..end, &prefixed));
    }

    // 外层详情块跨界时负责保留自身边界；完全位于其正文的选区已经从候选项中移除。
    let last = blocks.iter().max_by_key(|block| block.full_range.end)?;
    let at_head = range
        .start
        .clamp(first.body_range.start, first.body_range.end);
    let at_tail = range.end.clamp(last.body_range.start, last.body_range.end);
    let preserve_head =
        range.start > first.full_range.start && visible_head(text, md, &blocks, first, at_head);
    let preserve_tail =
        range.end < last.full_range.end && visible_tail(text, md, &blocks, last, at_tail);
    let (mut start, mut repl, inserted_len) = if preserve_head {
        let (s, frag) = head_fragment(text, md, &blocks, first, at_head, insert_text);
        let at_prefixed = super::paste::prefix_multiline_for_container(text, md, s, insert_text, opts);
        if at_prefixed != insert_text {
            let (s2, frag2) = head_fragment(text, md, &blocks, first, at_head, &at_prefixed);
            (s2, frag2, at_prefixed.len())
        } else {
            (s, frag, insert_text.len())
        }
    } else {
        let mut s = range.start.min(whole_start(text, md, first));
        if insert_text.is_empty() && s == range.start {
            s = expand_empty_atx_heading_prefix(text, md, s);
        }
        let prefixed = if s > line_start(text, s) && !insert_text.is_empty() {
            super::paste::prefix_multiline_for_container(text, md, s, insert_text, opts)
        } else {
            insert_text.to_owned()
        };
        let len = prefixed.len();
        (s, prefixed, len)
    };
    let end = range.end.max(last.full_range.end);
    let tail_line = line_start(text, last.full_range.start);
    if !preserve_head && preserve_tail && tail_line <= start && start < last.full_range.start {
        // 原选区落在同一行的列表或引用前缀中时，由重建后的块恢复一份完整前缀。
        start = tail_line;
    }
    if !preserve_head
        && !preserve_tail
        && start == first.full_range.start
        && end > first.full_range.end
        && end < line_end(text, end)
        && let Some(container) = first
            .container(text, md)
            .filter(|owner| owner.keep_open_prefix)
    {
        let caret = start + repl.len();
        let line = line_start(text, end);
        let visible = md.live_content_start(line, &text[line..line_end(text, line)]);
        repl.push_str(nl);
        if end >= container.end {
            repl.push_str(nl);
        }
        if visible <= end {
            repl.push_str(&text[line..visible]);
        }
        return Some(edit(start..end, repl, caret));
    }
    if !preserve_head && !preserve_tail && insert_text.is_empty() {
        if first.full_range == last.full_range
            && start >= whole_start(text, md, first)
            && end == first.full_range.end
        {
            return Some(plan_delete_wrapped_block(text, md, first, nl, false));
        }
        return Some(trim_cross_selection(text, start..end, nl));
    }

    let mut caret = start + inserted_len;
    if preserve_tail {
        if preserve_head {
            repl.push_str(&join_blocks(
                text,
                first.full_range.end.min(last.full_range.start),
                last.full_range.start,
                nl,
            ));
        } else if !insert_text.ends_with('\n')
            && (start != line_start(text, start) || !insert_text.is_empty())
        {
            let tail_line = line_start(text, last.full_range.start);
            let before = nonblank_before(text, tail_line, 0, 0).map_or(tail_line, |line| line.end);
            repl.push_str(&join_blocks(text, before, tail_line, nl));
        } else if matches!(last.kind, Kind::Setext)
            && insert_text.ends_with('\n')
            && !insert_text.ends_with("\n\n")
            && !insert_text.ends_with("\r\n\r\n")
        {
            repl.push_str(nl);
        }
        let (tail, body_start) = tail_fragment(text, md, &blocks, last, at_tail);
        if !preserve_head && insert_text.is_empty() && start == line_start(text, start) {
            caret = start + repl.len() + body_start;
        }
        repl.push_str(&tail);
    } else if preserve_head && end < line_end(text, end) {
        repl.push_str(&join_blocks(text, first.full_range.end, end, nl));
        let line = line_start(text, end);
        let visible = md.live_content_start(line, &text[line..line_end(text, line)]);
        if line < visible && visible <= end {
            repl.push_str(&text[line..visible]);
        }
    }
    Some(edit(start..end, repl, caret))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MarkdownOptions;

    fn apply(text: &str, plan: EditPlan) -> String {
        let mut output = text.to_owned();
        output.replace_range(plan.range, &plan.replacement);
        assert!(output.is_char_boundary(plan.selection.head));
        output
    }

    #[test]
    fn wrapped_block_html_on_nested_opening_line_keeps_the_container() {
        for (prefix, continuation) in [("- ", "  "), ("> ", "> "), ("> - ", ">   ")] {
            let text = format!("{prefix}<div>\n{continuation}\n{continuation}</div>");
            let md = Markdown::parse_live(&text, MarkdownOptions::all(), Some(1));
            assert_eq!(md.html_blocks.len(), 1, "{text:?}");
            let at = text.find('\n').unwrap() + 1 + continuation.len();
            let plan =
                plan_empty_wrapped_block_at(&text, &md, at, &EditOptions::default()).unwrap();
            assert_eq!(apply(&text, plan), prefix, "{text:?}");
        }
    }

    #[test]
    fn wrapped_block_nested_html_half_selection_keeps_its_tags() {
        let text = "前文\n\n- <div>\n  甲乙\n  </div>\n\n后文";
        let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
        let end = text.find('乙').unwrap();
        let plan = plan_wrapped_block_selection_edit(
            text,
            Selection {
                anchor: 0,
                head: end,
            },
            &md,
            &EditOptions::default(),
            "",
        )
        .unwrap();
        let output = apply(text, plan);
        assert_eq!(output, "- <div>\n  乙\n  </div>\n\n后文");
        let parsed = Markdown::parse_live(&output, MarkdownOptions::all(), None);
        assert_eq!(parsed.html_blocks.len(), 1);
        assert_eq!(parsed.items.len(), 1);
    }

    #[test]
    fn wrapped_block_consecutive_html_roots_are_preserved_individually() {
        let text = "前文\n\n<div data-title=\">\">甲</div>\n<div>乙丙</div>\n\n后文";
        let md = Markdown::parse_live(text, MarkdownOptions::all(), None);
        assert_eq!(md.html_blocks.len(), 1);
        let end = text.find('丙').unwrap();
        let plan = plan_wrapped_block_selection_edit(
            text,
            Selection {
                anchor: 0,
                head: end,
            },
            &md,
            &EditOptions::default(),
            "",
        )
        .unwrap();
        let output = apply(text, plan);
        assert_eq!(output, "<div>丙</div>\n\n后文");
        let parsed = Markdown::parse_live(&output, MarkdownOptions::all(), None);
        assert_eq!(
            &output[parsed.html_blocks[0].range.clone()],
            "<div>丙</div>"
        );
    }

    #[test]
    fn wrapped_block_cross_selection_leaves_a_nested_marker_on_its_own_line() {
        for (prefix, continuation) in [("- ", "  "), ("> ", "> ")] {
            let text = format!("{prefix}~~~\n{continuation}正文\n{continuation}~~~\n\n下段");
            let md = Markdown::parse_live(&text, MarkdownOptions::all(), None);
            let start = text.find('正').unwrap();
            let end = text.find('下').unwrap();
            let plan = plan_wrapped_block_selection_edit(
                &text,
                Selection {
                    anchor: start,
                    head: end,
                },
                &md,
                &EditOptions::default(),
                "",
            )
            .unwrap();
            let output = apply(&text, plan);
            assert_eq!(output, format!("{prefix}\n\n下段"));
            let parsed = Markdown::parse_live(&output, MarkdownOptions::all(), None);
            assert!(parsed.pending_fences.is_empty());
            assert!(parsed.code_blocks.is_empty());
        }
    }

    #[test]
    fn wrapped_block_half_selected_details_preserves_its_nested_code_fence() {
        let open = "<details>\n<summary>标题</summary>\n\n";
        let close = "\n\n</details>";
        let text = format!("前文\n\n{open}~~~rust\n甲乙\n~~~{close}\n\n后文");
        let md = Markdown::parse_live(&text, MarkdownOptions::all(), None);
        let body = text.find('乙').unwrap();
        let after = text.find('文').unwrap();
        let last = text.rfind('文').unwrap();
        for (range, expected) in [
            (
                after..body,
                format!("前\n\n{open}~~~rust\n乙\n~~~{close}\n\n后文"),
            ),
            (
                body..last,
                format!("前文\n\n{open}~~~rust\n甲\n~~~{close}\n\n文"),
            ),
        ] {
            let plan = plan_wrapped_block_selection_edit(
                &text,
                Selection {
                    anchor: range.start,
                    head: range.end,
                },
                &md,
                &EditOptions::default(),
                "",
            )
            .unwrap();
            let output = apply(&text, plan);
            assert_eq!(output, expected);
            let parsed = Markdown::parse_live(&output, MarkdownOptions::all(), None);
            assert!(parsed.pending_fences.is_empty());
            assert!(parsed.html_blocks.is_empty());
            assert_eq!(parsed.code_blocks.len(), 1);
        }
    }
}
