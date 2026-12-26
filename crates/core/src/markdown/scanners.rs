//! Markdown 行内局部扫描器：Emoji 短码、实体/转义、裸链、高亮、上下标与跳过区间合并。

use super::emoji::{is_emoji_code_byte, lookup_emoji};
use super::model::{
    EmojiSpan, FootnoteRefSpan, Link, Markdown, MarkdownOptions, Replacement, RubySegment,
    RubySpan, Span, Style, Styled, normalize_footnote_key,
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
    skip.extend(result.link_defs.iter().map(|def| def.range.clone()));
    skip.extend(result.pending_fences.iter().map(|fence| fence.line.clone()));
    skip.extend(result.rubies.iter().map(|ruby| ruby.range.clone()));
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

/// pulldown-cmark 为每个已识别的实体单独发出带源区间的文本事件，直接保留其完整解码结果。
pub(super) fn text_replacement(
    text: &str,
    range: Span,
    decoded: &str,
    previous_end: usize,
) -> Option<Replacement> {
    let source = text.get(range.clone())?;
    if let Some(ch) = source.bytes().next()
        && ch.is_ascii_punctuation()
        && decoded.as_bytes().first() == Some(&ch)
        && let Some(prefix) = text.as_bytes().get(previous_end..range.start)
        && prefix.iter().rev().take_while(|&&byte| byte == b'\\').count() % 2 == 1
    {
        // 转义事件从标点开始，反斜杠落在事件区间外；链接标签也走这条路径。
        // 从上一个已消费的标记末尾倒查，避免连续反斜杠导致重复扫描。
        return Some(Replacement {
            range: range.start - 1..range.start + 1,
            text: char::from(ch).to_string(),
            line_break: false,
        });
    }
    let entity = source
        .strip_prefix('&')
        .and_then(|body| body.strip_suffix(';'))
        .map(|body| body.strip_prefix('#').unwrap_or(body))
        .is_some_and(|body| !body.is_empty() && body.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let escaped = matches!(source.as_bytes(), [b'\\', ch] if ch.is_ascii_punctuation())
        && source.get(1..) == Some(decoded);
    (source != decoded && (entity || escaped)).then(|| Replacement {
        range,
        text: decoded.to_owned(),
        line_break: false,
    })
}

fn is_escaped_at(text: &str, pos: usize) -> bool {
    text[..pos]
        .bytes()
        .rev()
        .take_while(|&b| b == b'\\')
        .count()
        % 2
        == 1
}

fn is_emphasis_punct(ch: char) -> bool {
    ch.is_ascii_punctuation() || (!ch.is_alphanumeric() && !ch.is_whitespace() && !ch.is_control())
}

/// 在单个连续普通文本段内按指定定界符（`**`、`~~`、`*`）补扫被严格 CommonMark 侧翼规则拒绝的强调。
///
/// 仅在开定界符紧跟标点或闭定界符紧跟标点之后（例如 `测试**加粗！**后续文本`、`**输入：**值`）时触发，
/// 避免干扰正常单词与已由 `pulldown-cmark` 解析的区间。
fn scan_delimiter_pair(
    text: &str,
    run: &Span,
    delim: &str,
    style: Style,
    skip: &mut Vec<Span>,
    result: &mut Markdown,
) {
    let raw = &text[run.clone()];
    if !raw.contains(delim) {
        return;
    }
    let ch = delim.as_bytes()[0];
    let dlen = delim.len();
    let bytes = text.as_bytes();
    let mut i = run.start;
    while i + dlen <= run.end {
        if bytes[i..].starts_with(delim.as_bytes())
            && !is_escaped_at(text, i)
            && !is_skipped(skip, i)
            && (i == 0 || bytes[i - 1] != ch)
            && bytes.get(i + dlen) != Some(&ch)
            && let Some(first_inner) = text[i + dlen..run.end].chars().next()
            && !first_inner.is_whitespace()
        {
            let line_end = text[i..run.end]
                .find('\n')
                .map_or(run.end, |rel| i + rel);
            let mut j = i + dlen;
            let mut found_close = None;
            while j + dlen <= line_end {
                if bytes[j..].starts_with(delim.as_bytes())
                    && !is_escaped_at(text, j)
                    && !is_skipped(skip, j)
                    && bytes[j - 1] != ch
                    && bytes.get(j + dlen) != Some(&ch)
                    && let Some(last_inner) = text[i + dlen..j].chars().next_back()
                    && !last_inner.is_whitespace()
                {
                    if is_emphasis_punct(first_inner) || is_emphasis_punct(last_inner) {
                        found_close = Some(j);
                        break;
                    }
                    // 未命中标点边界时不跨过有效闭合候选，直接退出当前起点。
                    break;
                }
                if is_skipped(skip, j) {
                    break;
                }
                let step = text[j..].chars().next().map_or(1, char::len_utf8);
                j += step;
            }
            if let Some(close) = found_close
                && close > i + dlen
            {
                let owner = i..close + dlen;
                add_marks(result, &owner, [i..i + dlen, close..close + dlen]);
                result.styles.push(Styled {
                    range: owner.clone(),
                    style,
                });
                skip.push(owner);
                *skip = merge_spans(std::mem::take(skip));
                i = close + dlen;
                continue;
            }
        }
        let step = text[i..].chars().next().map_or(1, char::len_utf8);
        i += step;
    }
}

/// 兼容 Typora 风格的标点紧跟星号/删除线写法（`**加粗！**后续文本`、`*斜体！*后续`、`~~删除！~~后续`）。
pub(super) fn scan_cjk_emphasis(text: &str, run: Span, result: &mut Markdown) {
    let raw = &text[run.clone()];
    if !raw.contains('*') && !raw.contains("~~") {
        return;
    }
    let mut skip = Vec::new();
    for s in &result.styles {
        if s.range.start < run.end
            && s.range.end > run.start
            && matches!(
                s.style,
                Style::Strong | Style::Emphasis | Style::Strike | Style::Code | Style::Link | Style::Math | Style::Ruby
            )
        {
            skip.push(s.range.clone());
        }
    }
    for m in &result.markers {
        if m.token.start < run.end && m.token.end > run.start {
            skip.push(m.token.clone());
        }
    }
    for r in &result.rubies {
        if r.range.start < run.end && r.range.end > run.start {
            skip.push(r.range.clone());
        }
    }
    skip = merge_spans(skip);

    scan_delimiter_pair(text, &run, "**", Style::Strong, &mut skip, result);
    scan_delimiter_pair(text, &run, "~~", Style::Strike, &mut skip, result);
    scan_delimiter_pair(text, &run, "*", Style::Emphasis, &mut skip, result);
}

/// 解码 HTML 常用实体（用于 `<ruby>` 注音文本等轻量提取场景）。
fn decode_simple_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", "\u{00A0}")
}

/// 解析 `<ruby>...</ruby>` 内部字节区间为 `(base_text, rt_text)` 分段（忽略 `<rp>`，容错省略 `</rt>`/`</rp>`）。
pub(super) fn parse_ruby_inner(inner: &str) -> Vec<RubySegment> {
    let mut segments: Vec<RubySegment> = Vec::new();
    let mut cur_base = String::new();
    let mut cur_rt = String::new();
    let mut mode = 0u8; // 0 = base, 1 = rt, 2 = rp
    let mut i = 0usize;
    let flush = |segments: &mut Vec<RubySegment>, base: &mut String, rt: &mut String| {
        if !base.is_empty() || !rt.is_empty() {
            segments.push(RubySegment {
                base_text: decode_simple_entities(base),
                rt_text: decode_simple_entities(rt),
            });
            base.clear();
            rt.clear();
        }
    };
    while i < inner.len() {
        let Some(rel) = inner[i..].find('<') else {
            let text = &inner[i..];
            match mode {
                0 => cur_base.push_str(text),
                1 => cur_rt.push_str(text),
                _ => {}
            }
            break;
        };
        if rel > 0 {
            let text = &inner[i..i + rel];
            match mode {
                0 => cur_base.push_str(text),
                1 => cur_rt.push_str(text),
                _ => {}
            }
        }
        let tag_start = i + rel;
        let Some(gt_rel) = inner[tag_start..].find('>') else {
            break;
        };
        let raw_tag = inner[tag_start + 1..tag_start + gt_rel].trim();
        let closing = raw_tag.starts_with('/');
        let name = raw_tag
            .trim_start_matches('/')
            .split_ascii_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        i = tag_start + gt_rel + 1;
        match (name.as_str(), closing) {
            ("rt", false) => {
                if mode == 1 {
                    flush(&mut segments, &mut cur_base, &mut cur_rt);
                }
                mode = 1;
            }
            ("rt", true) => {
                if mode == 1 {
                    flush(&mut segments, &mut cur_base, &mut cur_rt);
                    mode = 0;
                }
            }
            ("rp", false) => {
                if mode == 1 {
                    flush(&mut segments, &mut cur_base, &mut cur_rt);
                }
                mode = 2;
            }
            ("rp", true) => {
                if mode == 2 {
                    mode = 0;
                }
            }
            ("rb", false) => {
                if mode == 1 {
                    flush(&mut segments, &mut cur_base, &mut cur_rt);
                }
                mode = 0;
            }
            ("rb", true) => {
                mode = 0;
            }
            _ => {}
        }
    }
    flush(&mut segments, &mut cur_base, &mut cur_rt);
    segments.retain(|seg| !seg.base_text.is_empty() || !seg.rt_text.is_empty());
    segments
}

/// 扫描行内 `<ruby>...</ruby>` 东亚注音标签并登记为可展开编辑的行内元素。
pub(super) fn scan_ruby_tags(text: &str, skip: &[Span], result: &mut Markdown) {
    if !text.contains('<') {
        return;
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 13 <= bytes.len() {
        if bytes[i] == b'<'
            && !is_skipped(skip, i)
            && bytes[i + 1..].len() >= 4
            && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"ruby")
            && matches!(bytes.get(i + 5), Some(b'>' | b' ' | b'\t'))
            && let Some(open_gt_rel) = text[i..].find('>')
        {
            let open_end = i + open_gt_rel + 1;
            let line_end = text[open_end..].find('\n').map_or(text.len(), |r| open_end + r);
            // 在同一行内查找 `</ruby>`（大小写不敏感）。
            let mut search = open_end;
            let mut close_span: Option<(usize, usize)> = None;
            while search + 7 <= line_end {
                let Some(lt_rel) = text[search..line_end].find('<') else {
                    break;
                };
                let lt = search + lt_rel;
                if lt + 6 <= line_end
                    && bytes[lt + 1] == b'/'
                    && bytes[lt + 2..lt + 6].eq_ignore_ascii_case(b"ruby")
                    && let Some(gt_rel) = text[lt + 6..line_end].find('>')
                    && text[lt + 6..lt + 6 + gt_rel].trim().is_empty()
                {
                    close_span = Some((lt, lt + 6 + gt_rel + 1));
                    break;
                }
                search = lt + 1;
            }
            if let Some((close_start, close_end)) = close_span {
                let inner = &text[open_end..close_start];
                let segments = parse_ruby_inner(inner);
                if !segments.is_empty() {
                    let owner = i..close_end;
                    let display_text: String =
                        segments.iter().map(|s| s.base_text.as_str()).collect();
                    add_marks(result, &owner, [i..open_end, close_start..close_end]);
                    result.styles.push(Styled {
                        range: owner.clone(),
                        style: Style::Ruby,
                    });
                    result.rubies.push(RubySpan {
                        range: owner,
                        segments,
                        display_text,
                    });
                    i = close_end;
                    continue;
                }
            }
        }
        let step = text[i..].chars().next().map_or(1, char::len_utf8);
        i += step;
    }
}

/// 在给定字节偏移 `i` 处识别裸链接（`http://`、`https://` 或 `mailto:<address>`），返回结束偏移。
pub(super) fn match_bare_url_end(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
        return None;
    }
    let is_http = bytes[i..].starts_with(b"https://") || bytes[i..].starts_with(b"http://");
    let is_mailto = !is_http && bytes[i..].starts_with(b"mailto:");
    if !is_http && !is_mailto {
        return None;
    }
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
    if is_http {
        (end > i + 8).then_some(end)
    } else {
        let addr = &text[i + "mailto:".len()..end];
        let (local, domain) = addr.split_once('@')?;
        (!local.is_empty() && !domain.is_empty() && !domain.contains('@')).then_some(end)
    }
}

/// GFM 风格的裸 URL 自动链接（支持 `http://`、`https://` 与 `mailto:`）。
/// pulldown-cmark 0.13 的 `ENABLE_GFM` 只作用于引用标签（`> [!NOTE]`），不支持裸 URL，因此这里本地识别。
pub(super) fn scan_bare_urls(text: &str, skip: &[Span], result: &mut Markdown) {
    if !text.contains("http://") && !text.contains("https://") && !text.contains("mailto:") {
        return;
    }
    let mut push = |start: usize, end: usize| {
        let span = start..end;
        let target = text[span.clone()].to_owned();
        result.links.push(Link {
            range: span.clone(),
            target,
            label: String::new(),
            destination: None,
        });
        result.styles.push(Styled {
            range: span,
            style: Style::Link,
        });
    };
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !is_skipped(skip, i)
            && let Some(end) = match_bare_url_end(text, i)
        {
            push(i, end);
            i = end;
            continue;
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
    // 事件与上下标扫描的替换按起点排序后即可用二分查重，避免大文件退化为 O(N^2)。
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
                    line_break: false,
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
                    line_break: false,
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
