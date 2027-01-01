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

/// 增量跟踪 `scan_cjk_emphasis` 在事件流中的单调游标，消除每次命中 `"~~"` 时的全表重扫（$O(N^2) \to O(N)$）。
#[derive(Default)]
pub(super) struct CjkEmphasisCursor {
    pub(super) pre_styles_len: usize,
    pub(super) pre_markers_len: usize,
    pub(super) style_ix: usize,
    pub(super) marker_ix: usize,
}

/// 兼容 Typora 风格的标点紧跟删除线写法（`~~删除！~~后续`）。
/// `*` / `**` / `_` / `__` 已由 `scan_typora_emphasis` 按 Typora 规则统一解析。
pub(super) fn scan_cjk_emphasis(
    text: &str,
    run: Span,
    cursor: &mut CjkEmphasisCursor,
    result: &mut Markdown,
) {
    let raw = &text[run.clone()];
    if !raw.contains("~~") {
        return;
    }
    let is_cjk_skip_style = |s: Style| {
        matches!(
            s,
            Style::Strong
                | Style::Emphasis
                | Style::Strike
                | Style::Code
                | Style::Link
                | Style::Math
                | Style::Ruby
        )
    };
    let mut skip = Vec::new();
    // 预循环写入的静态条目（一般极少，按起点二分扫描）。
    for s in &result.styles[..cursor.pre_styles_len.min(result.styles.len())] {
        if s.range.start < run.end && s.range.end > run.start && is_cjk_skip_style(s.style) {
            skip.push(s.range.clone());
        }
    }
    let mut s_ix = cursor.style_ix.max(cursor.pre_styles_len);
    let mut advanced_s = true;
    while s_ix < result.styles.len() {
        let s = &result.styles[s_ix];
        if !is_cjk_skip_style(s.style) || s.range.end <= run.start {
            if advanced_s {
                cursor.style_ix = s_ix + 1;
            }
        } else {
            advanced_s = false;
            if s.range.start < run.end {
                skip.push(s.range.clone());
            }
        }
        s_ix += 1;
    }

    for m in &result.markers[..cursor.pre_markers_len.min(result.markers.len())] {
        if m.token.start < run.end && m.token.end > run.start {
            skip.push(m.token.clone());
        }
    }
    let mut m_ix = cursor.marker_ix.max(cursor.pre_markers_len);
    let mut advanced_m = true;
    while m_ix < result.markers.len() {
        let m = &result.markers[m_ix];
        if m.token.end <= run.start {
            if advanced_m {
                cursor.marker_ix = m_ix + 1;
            }
        } else {
            advanced_m = false;
            if m.token.start < run.end {
                skip.push(m.token.clone());
            }
        }
        m_ix += 1;
    }
    for r in &result.rubies {
        if r.range.start < run.end && r.range.end > run.start {
            skip.push(r.range.clone());
        }
    }
    skip = merge_spans(skip);

    scan_delimiter_pair(text, &run, "~~", Style::Strike, &mut skip, result);
}

#[derive(Clone, Copy, Debug)]
enum EmUnit {
    Char { ch: char, start: usize, end: usize },
    /// 原子遮蔽单元（代码、公式、图片、转义、链接定界符、词内下划线等）：视作非空白、非定界符字符。
    Masked,
    /// 对齐 Typora `\uE031\uE031` 的虚拟粗体定界符（由 `***X**` 转换而来，保留原始 `**` 字节范围）。
    Sentinel { start: usize, end: usize },
}

impl EmUnit {
    #[inline]
    fn is_ws(self) -> bool {
        matches!(self, Self::Char { ch, .. } if ch.is_whitespace())
    }

    #[inline]
    fn is_char(self, target: char) -> bool {
        matches!(self, Self::Char { ch, .. } if ch == target)
    }

    #[inline]
    fn is_star_or_under(self) -> bool {
        matches!(self, Self::Char { ch: '*' | '_', .. })
    }

    #[inline]
    fn is_ascii_alnum(self) -> bool {
        matches!(self, Self::Char { ch, .. } if ch.is_ascii_alphanumeric())
    }

    #[inline]
    fn span(self) -> Option<(usize, usize)> {
        match self {
            Self::Char { start, end, .. } | Self::Sentinel { start, end } => Some((start, end)),
            Self::Masked => None,
        }
    }
}

/// 严格对齐本地 Typora 1.14.9 `frame.js` 的 `strong` 正则：
/// `/^(\*\*|__)(?=\S)([^\r]*?\S?[*_]?)\1/`
fn match_typora_strong(units: &[EmUnit], i: usize) -> Option<(usize, usize)> {
    let delim = match units.get(i)? {
        EmUnit::Char { ch: ch @ ('*' | '_'), .. } => *ch,
        _ => return None,
    };
    if !units.get(i + 1).is_some_and(|u| u.is_char(delim)) {
        return None;
    }
    if !units.get(i + 2).is_some_and(|u| !u.is_ws()) {
        return None;
    }
    let len = units.len();
    let is_close = |pos: usize| {
        pos + 1 < len && units[pos].is_char(delim) && units[pos + 1].is_char(delim)
    };
    for p in i + 2..len {
        // 模拟 Lazy `[^\r]*?` 后紧接贪婪 `\S?` 与贪婪 `[*_]?` 再匹配 `\1` 的回溯顺序。
        if p + 2 <= len
            && !units[p].is_ws()
            && units.get(p + 1).is_some_and(|u| u.is_star_or_under())
            && is_close(p + 2)
        {
            return Some((p + 2, p + 4));
        }
        if p + 1 <= len && !units[p].is_ws() && is_close(p + 1) {
            return Some((p + 1, p + 3));
        }
        if units[p].is_star_or_under() && is_close(p + 1) {
            return Some((p + 1, p + 3));
        }
        if is_close(p) {
            return Some((p, p + 2));
        }
    }
    None
}

/// 匹配 Typora `frame.js` 中的 `E = /^\*\*\*([^\*]*[^\s*\s])\*\*/`。
fn match_typora_triple_star_strong(units: &[EmUnit], i: usize, close_end: usize) -> Option<usize> {
    if i + 5 >= close_end {
        return None;
    }
    if !(units[i].is_char('*') && units[i + 1].is_char('*') && units[i + 2].is_char('*')) {
        return None;
    }
    let mut k = i + 3;
    while k < close_end && !units[k].is_char('*') {
        k += 1;
    }
    if k > i + 3
        && !units[k - 1].is_ws()
        && k + 1 < close_end
        && units[k].is_char('*')
        && units[k + 1].is_char('*')
    {
        Some(k)
    } else {
        None
    }
}

/// 匹配 Typora `frame.js` 中的 `em1 = /^(\_)(?=\S)([^\r]*?[^\s_])\1(?!\1)/`。
fn match_typora_em1(units: &[EmUnit], i: usize) -> Option<usize> {
    if !units.get(i).is_some_and(|u| u.is_char('_')) {
        return None;
    }
    if !units.get(i + 1).is_some_and(|u| !u.is_ws()) {
        return None;
    }
    let len = units.len();
    for close in i + 2..len {
        if units[close].is_char('_')
            && !units[close - 1].is_ws()
            && !units[close - 1].is_char('_')
            && !units.get(close + 1).is_some_and(|u| u.is_char('_'))
        {
            return Some(close);
        }
    }
    None
}

/// 匹配 Typora `frame.js` 中的 `em2 = /^(\*)(?=\S)([^\r]*?[^\s*])(\1{1}|\1{3})(?!\1)/`。
fn match_typora_em2(units: &[EmUnit], i: usize) -> Option<(usize, usize)> {
    if !units.get(i).is_some_and(|u| u.is_char('*')) {
        return None;
    }
    if !units.get(i + 1).is_some_and(|u| !u.is_ws()) {
        return None;
    }
    let len = units.len();
    for close in i + 2..len {
        if !units[close].is_char('*') || units[close - 1].is_ws() || units[close - 1].is_char('*') {
            continue;
        }
        let mut run_end = close;
        while run_end < len && units[run_end].is_char('*') {
            run_end += 1;
        }
        let run_len = run_end - close;
        if run_len == 1 || run_len == 3 {
            return Some((run_end - 1, run_end));
        }
    }
    None
}

fn parse_typora_emphasis_units(units: &mut [EmUnit], result: &mut Markdown) {
    let mut i = 0;
    // 记录已确认在当前片尾无闭合候选的定界符类型，消除长段未配对 `*`/`_` 的 O(L^2) 退化。
    let mut dead_strong_star = false;
    let mut dead_strong_under = false;
    let mut dead_em1 = false;
    let mut dead_em2 = false;
    while i < units.len() {
        // 1. `^\uE031\uE031([^\uE031]+)\uE031\uE031`
        if let EmUnit::Sentinel { start: open_s, end: open_e } = units[i] {
            let mut j = i + 1;
            while j < units.len() && !matches!(units[j], EmUnit::Sentinel { .. }) {
                j += 1;
            }
            if j > i + 1
                && let Some(EmUnit::Sentinel { start: close_s, end: close_e }) = units.get(j).copied()
            {
                let owner = open_s..close_e;
                add_marks(result, &owner, [open_s..open_e, close_s..close_e]);
                result.styles.push(Styled {
                    range: owner,
                    style: Style::Strong,
                });
                parse_typora_emphasis_units(&mut units[i + 1..j], result);
                i = j + 1;
                continue;
            }
        }
        // 2. `strong`（遇到 `***X**` 时原地改为 `*` + `Sentinel` + `X` + `Sentinel` 后重扫当前位点）
        let strong_delim = match units.get(i) {
            Some(EmUnit::Char { ch: ch @ ('*' | '_'), .. })
                if units.get(i + 1).is_some_and(|u| u.is_char(*ch))
                    && units.get(i + 2).is_some_and(|u| !u.is_ws()) =>
            {
                Some(*ch)
            }
            _ => None,
        };
        let strong_matched = match strong_delim {
            Some('*') if !dead_strong_star => {
                let m = match_typora_strong(units, i);
                if m.is_none() {
                    dead_strong_star = true;
                }
                m
            }
            Some('_') if !dead_strong_under => {
                let m = match_typora_strong(units, i);
                if m.is_none() {
                    dead_strong_under = true;
                }
                m
            }
            _ => None,
        };
        if let Some((close_start, close_end)) = strong_matched {
            if let Some(k) = match_typora_triple_star_strong(units, i, close_end) {
                if let (Some((s1, _)), Some((_, e1)), Some((s2, _)), Some((_, e2))) = (
                    units[i + 1].span(),
                    units[i + 2].span(),
                    units[k].span(),
                    units[k + 1].span(),
                ) {
                    units[i + 1] = EmUnit::Sentinel { start: s1, end: e1 };
                    units[i + 2] = EmUnit::Masked;
                    units[k] = EmUnit::Sentinel { start: s2, end: e2 };
                    units[k + 1] = EmUnit::Masked;
                    dead_em2 = false;
                    continue;
                }
            } else if let (Some((open_s, _)), Some((_, open_e)), Some((close_s, _)), Some((_, close_e))) = (
                units[i].span(),
                units[i + 1].span(),
                units[close_start].span(),
                units[close_end - 1].span(),
            ) {
                let owner = open_s..close_e;
                add_marks(result, &owner, [open_s..open_e, close_s..close_e]);
                result.styles.push(Styled {
                    range: owner,
                    style: Style::Strong,
                });
                parse_typora_emphasis_units(&mut units[i + 2..close_start], result);
                i = close_end;
                continue;
            }
        }
        // 3. `em1`（`_..._`）
        let em1_cand = !dead_em1
            && units[i].is_char('_')
            && units.get(i + 1).is_some_and(|u| !u.is_ws());
        if em1_cand {
            if let Some(close) = match_typora_em1(units, i) {
                if let (Some((open_s, open_e)), Some((close_s, close_e))) =
                    (units[i].span(), units[close].span())
                {
                    let owner = open_s..close_e;
                    add_marks(result, &owner, [open_s..open_e, close_s..close_e]);
                    result.styles.push(Styled {
                        range: owner,
                        style: Style::Emphasis,
                    });
                    parse_typora_emphasis_units(&mut units[i + 1..close], result);
                    i = close + 1;
                    continue;
                }
            } else {
                dead_em1 = true;
            }
        }
        // 4. `em2`（`*...*` 或 `*...***`，若内层含 `\s\*(?!\*)` 则把前导 `*+` 作为普通文本跳过）
        let em2_cand = !dead_em2
            && units[i].is_char('*')
            && units.get(i + 1).is_some_and(|u| !u.is_ws());
        if em2_cand {
            if let Some((inner_end, close_end)) = match_typora_em2(units, i) {
                let has_inner_space_star = (i + 1..inner_end).any(|k| {
                    k + 1 < inner_end
                        && units[k].is_ws()
                        && units[k + 1].is_char('*')
                        && !(k + 2 < inner_end && units[k + 2].is_char('*'))
                });
                if has_inner_space_star {
                    while i < units.len() && units[i].is_char('*') {
                        i += 1;
                    }
                    continue;
                }
                if let (Some((open_s, open_e)), Some((close_s, close_e))) =
                    (units[i].span(), units[inner_end].span())
                {
                    let owner = open_s..close_e;
                    add_marks(result, &owner, [open_s..open_e, close_s..close_e]);
                    result.styles.push(Styled {
                        range: owner,
                        style: Style::Emphasis,
                    });
                    parse_typora_emphasis_units(&mut units[i + 1..inner_end], result);
                    i = close_end;
                    continue;
                }
            } else {
                dead_em2 = true;
            }
        }
        i += 1;
    }
}

/// 构造单个行内容器在 `scan_typora_emphasis` / `scan_highlights` 内的单元序列（跳过块级前缀，原子遮蔽代码/公式/链接/转义等）。
fn build_emphasis_units(
    text: &str,
    range: &Span,
    transparent: &[Span],
    opaque: &[Span],
    mask_intraword_underscore: bool,
) -> Vec<EmUnit> {
    let mut units = Vec::new();
    let mut pos = range.start;
    let mut t_idx = transparent.partition_point(|s| s.end <= pos);
    let mut o_idx = opaque.partition_point(|s| s.end <= pos);
    while pos < range.end {
        while t_idx < transparent.len() && transparent[t_idx].end <= pos {
            t_idx += 1;
        }
        if t_idx < transparent.len() && transparent[t_idx].start <= pos {
            pos = transparent[t_idx].end.min(range.end);
            continue;
        }
        while o_idx < opaque.len() && opaque[o_idx].end <= pos {
            o_idx += 1;
        }
        if o_idx < opaque.len() && opaque[o_idx].start <= pos {
            units.push(EmUnit::Masked);
            pos = opaque[o_idx].end.min(range.end);
            continue;
        }
        let next_t = transparent
            .get(t_idx)
            .map_or(range.end, |s| s.start.min(range.end));
        let next_o = opaque
            .get(o_idx)
            .map_or(range.end, |s| s.start.min(range.end));
        let limit = next_t.min(next_o);
        for (rel, ch) in text[pos..limit].char_indices() {
            if ch != '\r' {
                let s = pos + rel;
                units.push(EmUnit::Char {
                    ch,
                    start: s,
                    end: s + ch.len_utf8(),
                });
            }
        }
        pos = limit;
    }
    // 对齐 Typora 预处理 `/([a-z0-9])_([a-z0-9])/gi`：将 ASCII 字母数字间的单个 `_` 遮蔽为普通字符。
    if mask_intraword_underscore && units.len() >= 3 {
        let mut intraword = Vec::new();
        for k in 1..units.len() - 1 {
            if units[k].is_char('_')
                && units[k - 1].is_ascii_alnum()
                && units[k + 1].is_ascii_alnum()
            {
                intraword.push(k);
            }
        }
        for k in intraword {
            units[k] = EmUnit::Masked;
        }
    }
    units
}

/// 按本地 Typora 1.14.9 `frame.js` 规则统一扫描 `*` / `**` / `_` / `__` 强调与粗体。
pub(super) fn scan_typora_emphasis(
    text: &str,
    containers: &[Span],
    result: &mut Markdown,
) {
    if containers.is_empty() || (!text.contains('*') && !text.contains('_')) {
        return;
    }
    let mut transparent: Vec<Span> = result
        .markers
        .iter()
        .filter(|m| m.block)
        .map(|m| m.token.clone())
        .collect();
    transparent = merge_spans(transparent);

    let mut opaque: Vec<Span> = Vec::new();
    opaque.extend(result.code_blocks.iter().map(|b| b.range.clone()));
    opaque.extend(
        result
            .styles
            .iter()
            .filter(|s| matches!(s.style, Style::Code | Style::FrontMatter))
            .map(|s| s.range.clone()),
    );
    opaque.extend(result.math.iter().map(|m| m.range.clone()));
    opaque.extend(result.html_blocks.iter().map(|b| b.range.clone()));
    opaque.extend(result.link_defs.iter().map(|d| d.range.clone()));
    opaque.extend(result.pending_fences.iter().map(|f| f.line.clone()));
    opaque.extend(result.pictures.iter().map(|p| p.range.clone()));
    opaque.extend(result.rubies.iter().map(|r| r.range.clone()));
    opaque.extend(result.emojis.iter().map(|e| e.range.clone()));
    opaque.extend(result.replacements.iter().map(|r| r.range.clone()));
    opaque.extend(result.tasks.iter().map(|t| t.range.clone()));
    opaque.extend(result.footnote_refs.iter().map(|f| f.range.clone()));
    opaque.extend(result.alerts.iter().map(|a| a.tag.clone()));
    for link in &result.links {
        if link.destination.as_ref() == Some(&link.range) {
            opaque.push(link.range.clone());
        } else if let Some(dest) = &link.destination {
            opaque.push(dest.clone());
        }
    }
    opaque.extend(
        result
            .markers
            .iter()
            .filter(|m| !m.block)
            .map(|m| m.token.clone()),
    );
    opaque = merge_spans(opaque);

    for range in containers {
        let Some(slice) = text.get(range.clone()) else {
            continue;
        };
        if !slice.contains('*') && !slice.contains('_') {
            continue;
        }
        let mut units = build_emphasis_units(text, range, &transparent, &opaque, true);
        if !units.is_empty() {
            parse_typora_emphasis_units(&mut units, result);
        }
    }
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
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 13 <= bytes.len() {
        let Some(rel) = text[i..].find('<') else {
            break;
        };
        i += rel;
        if i + 13 > bytes.len() {
            break;
        }
        if !is_skipped(skip, i)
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
        i += 1;
    }
}

/// 判断字符是否应在 GFM 裸 URL 扫描中终止链接（空白、定界符与常见通用/CJK/全角标点）。
fn is_bare_url_terminator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(ch, '<' | '>' | '"' | '\'' | '`')
        || matches!(ch as u32, 0x2000..=0x206F | 0x3000..=0x303F | 0xFF00..=0xFFEF)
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
        if is_bare_url_terminator(ch) {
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
    let bytes = text.as_bytes();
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
    let mut skip_ix = 0usize;
    let mut consumed_end = 0usize;
    let mut search = 0usize;
    while search < bytes.len() {
        let Some(rel) = text[search..].find(':') else {
            break;
        };
        let colon = search + rel;
        search = colon + 1;
        let cand_start = if colon >= 5
            && &bytes[colon - 5..colon] == b"https"
            && bytes.get(colon..colon + 3) == Some(b"://")
        {
            Some(colon - 5)
        } else if colon >= 4
            && &bytes[colon - 4..colon] == b"http"
            && bytes.get(colon..colon + 3) == Some(b"://")
        {
            Some(colon - 4)
        } else if colon >= 6 && &bytes[colon - 6..colon] == b"mailto" {
            Some(colon - 6)
        } else {
            None
        };
        let Some(start) = cand_start else {
            continue;
        };
        if start < consumed_end {
            continue;
        }
        while skip_ix < skip.len() && skip[skip_ix].end <= start {
            skip_ix += 1;
        }
        if skip_ix < skip.len() && skip[skip_ix].start <= start {
            continue;
        }
        if let Some(end) = match_bare_url_end(text, start) {
            push(start, end);
            consumed_end = end;
            search = end;
        }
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

/// 判断单元 `i..i+2` 是否为源码中相邻的两枚 `=`（避免跨透明块前缀误拼成 `==`）。
#[inline]
fn is_contiguous_double_eq(units: &[EmUnit], i: usize) -> Option<(usize, usize)> {
    let u0 = *units.get(i)?;
    let u1 = *units.get(i + 1)?;
    if !u0.is_char('=') || !u1.is_char('=') {
        return None;
    }
    let (s0, e0) = u0.span()?;
    let (s1, e1) = u1.span()?;
    (e0 == s1).then_some((s0, e1))
}

/// 按本地 Typora 1.14.18 `frame.js` 规则在各独立行内容器内扫描 `==高亮==`。
/// 定界符内侧不能是空白，至少保留一个内容单元，并选择最早的合法闭定界符。
/// 支持同段落跨软换行、嵌套 `**加粗**` / `` `code` `` 与 `\=` 转义，跳过代码/链接/公式/HTML 等区域。
pub(super) fn scan_highlights(
    text: &str,
    containers: &[Span],
    raw_inline_html: &[Span],
    result: &mut Markdown,
) {
    if containers.is_empty() || !text.contains("==") {
        return;
    }
    // 跳过行首块前缀与 Setext 下划线，但保留硬换行尾随空格（避免 `==  \nfoo==` 绕过 `(?=\S)`）。
    let mut transparent: Vec<Span> = result
        .markers
        .iter()
        .filter(|m| m.block && m.hard_break.is_none())
        .map(|m| m.token.clone())
        .collect();
    transparent = merge_spans(transparent);

    let mut opaque: Vec<Span> = Vec::new();
    opaque.extend(result.code_blocks.iter().map(|b| b.range.clone()));
    opaque.extend(
        result
            .styles
            .iter()
            .filter(|s| matches!(s.style, Style::Code | Style::Link | Style::FrontMatter))
            .map(|s| s.range.clone()),
    );
    opaque.extend(result.math.iter().map(|m| m.range.clone()));
    opaque.extend(result.html_blocks.iter().map(|b| b.range.clone()));
    opaque.extend(result.link_defs.iter().map(|d| d.range.clone()));
    opaque.extend(result.pending_fences.iter().map(|f| f.line.clone()));
    opaque.extend(result.pictures.iter().map(|p| p.range.clone()));
    opaque.extend(result.rubies.iter().map(|r| r.range.clone()));
    opaque.extend(result.emojis.iter().map(|e| e.range.clone()));
    opaque.extend(result.replacements.iter().map(|r| r.range.clone()));
    opaque.extend(result.tasks.iter().map(|t| t.range.clone()));
    opaque.extend(result.footnote_refs.iter().map(|f| f.range.clone()));
    opaque.extend(result.alerts.iter().map(|a| a.tag.clone()));
    opaque.extend(raw_inline_html.iter().cloned());
    opaque.extend(
        result
            .markers
            .iter()
            .filter(|m| !m.block)
            .map(|m| m.token.clone()),
    );
    opaque = merge_spans(opaque);

    for range in containers {
        let Some(slice) = text.get(range.clone()) else {
            continue;
        };
        if !slice.contains("==") {
            continue;
        }
        let units = build_emphasis_units(text, range, &transparent, &opaque, false);
        let mut i = 0;
        while i + 3 < units.len() {
            let Some((open_start, open_end)) =
                is_contiguous_double_eq(&units, i).filter(|_| !units[i + 2].is_ws())
            else {
                i += 1;
                continue;
            };
            let Some((j, (close_start, close_end))) = (i + 3..units.len() - 1).find_map(|j| {
                is_contiguous_double_eq(&units, j)
                    .filter(|_| !units[j - 1].is_ws())
                    .map(|close| (j, close))
            }) else {
                // 后续开定界符只会缩小闭合搜索范围，无需重新扫描剩余段落。
                break;
            };
            let owner = open_start..close_end;
            add_marks(result, &owner, [open_start..open_end, close_start..close_end]);
            result.styles.push(Styled {
                range: owner,
                style: Style::Highlight,
            });
            i = j + 2;
        }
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
    fn bare_urls_stop_at_cjk_and_fullwidth_punctuation() {
        for (text, expected) in [
            ("https://example.com，测试", "https://example.com"),
            ("访问 https://example.com。或继续", "https://example.com"),
            ("（https://example.com）", "https://example.com"),
            ("https://example.com/path_(1).", "https://example.com/path_(1)"),
            ("https://example.com/搜索?q=中文，更多", "https://example.com/搜索?q=中文"),
            ("mailto:user@example.com，测试", "mailto:user@example.com"),
        ] {
            let md = Markdown::parse_with(text, MarkdownOptions::all());
            assert_eq!(md.links.len(), 1, "text={text:?}");
            assert_eq!(md.links[0].target, expected, "text={text:?}");
        }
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

    #[test]
    fn highlights_align_with_typora_1_14_18_all_cases() {
        fn highlights(text: &str) -> Vec<&str> {
            let md = Markdown::parse_with(text, MarkdownOptions::all());
            md.styles
                .iter()
                .filter(|s| s.style == Style::Highlight)
                .map(|s| &text[s.range.clone()])
                .collect()
        }

        // 1. 基本与嵌套行内格式（粗体、行内代码）
        let line = "- 高亮：==高亮文本==、==高亮内嵌套 **加粗** 与 `code`==、===三个等号===、a == b == c";
        assert_eq!(
            highlights(line),
            vec![
                "==高亮文本==",
                "==高亮内嵌套 **加粗** 与 `code`==",
                "===三个等号==",
            ]
        );

        // 2. 空格边界与内置 `==`
        assert!(highlights("a == b == c").is_empty());
        assert!(highlights("== a ==").is_empty());
        assert!(highlights("== a == b==").is_empty());
        assert_eq!(highlights("==a == b=="), vec!["==a == b=="]);
        // 长段落内只有开定界符时，不应为每个开头重复搜索到段尾。
        assert!(highlights(&"==a ".repeat(16_384)).is_empty());

        // 3. 连续等号与紧邻成对高亮
        assert!(highlights("====").is_empty());
        assert_eq!(highlights("====="), vec!["====="]);
        assert_eq!(highlights("==a====b=="), vec!["==a==", "==b=="]);

        // 4. 转义 `\=` 与双反斜杠 `\\==`
        assert!(highlights(r"\==转义==").is_empty());
        assert_eq!(highlights(r"==a\==b=="), vec![r"==a\==b=="]);
        assert_eq!(highlights(r"\\==高亮=="), vec!["==高亮=="]);

        // 5. 同段软换行可配对，跨空行不配对；引用块续行透明跳过
        assert_eq!(highlights("==第一行\n第二行=="), vec!["==第一行\n第二行=="]);
        assert!(highlights("==第一段\n\n第二段==").is_empty());
        assert_eq!(
            highlights("> ==引用第一行\n> 引用第二行=="),
            vec!["==引用第一行\n> 引用第二行=="]
        );
        // 尾随两空格硬换行紧跟在 `==` 后视为以空白开头，不触发高亮
        assert!(highlights("==  \n第二行==").is_empty());

        // 6. Setext 标题下划线与内嵌链接
        assert!(highlights("标题\n===").is_empty());
        assert_eq!(
            highlights("==[链接](https://a.com?x==1)=="),
            vec!["==[链接](https://a.com?x==1)=="]
        );
        // 原始未识别 HTML 标签属性内的 `==` 不触发高亮
        assert!(highlights(r#"<a data="x==1" title="y==2">ok</a>"#).is_empty());
    }
}
