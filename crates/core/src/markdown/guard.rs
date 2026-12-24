//! 解析前置围栏隔离与编辑行早产守护（严格保持 UTF-8 字节长度与行号不变）。
//!
//! 在 `math::prepare` 与 `pulldown_cmark` 之前执行，确保：
//! 1. 孤立未闭合围栏行（```` ``` ```` / `~~~` / `···`）绝不吞并下文或触发内联代码样式；
//! 2. 编辑行上的围栏行绝不劫持下文已有代码块；
//! 3. 段落下方正在输入 `-` / `--` / `---` / `===` 时不早产 Setext 标题，且单字符 `-`/`=` 不误成 Setext；
//! 4. 正在输入孤立 `$$` 时不劫持下文已有块级公式；
//! 5. 当前编辑行仅含空加粗占位 `****`（可带引用/列表前缀）时不早产为水平分割线。

use std::borrow::Cow;

use pulldown_cmark::{Event, Options, Parser, Tag};

use super::model::{PendingFence, Span};

pub(super) struct GuardOutput<'a> {
    pub masked: Cow<'a, str>,
    pub pending_fences: Vec<PendingFence>,
    pub skip_math_line: Option<usize>,
    /// 已闭合围栏代码块的相对行号闭区间列表（供空列表项虚拟占位跳过代码块内部）。
    pub closed_code_ranges: Vec<(usize, usize)>,
}

/// 空列表项虚拟占位映射：仅当存在紧贴非空行的空列表项（如 `- a\n  - `）时，
/// 在送入 `pulldown_cmark` 的临时副本对应行尾注入单字节 `'a'` 并将事件偏移 `O(log K)` 回映回原始文本。
pub(super) struct EmptyListSentinelMap {
    /// 每个虚拟字节在原始 `masked` 中的插入偏移（严格递增，每处插入 1 字节 `'a'`）。
    ins_orig: Vec<usize>,
}

impl EmptyListSentinelMap {
    #[inline]
    pub(super) fn map_offset(&self, aug_off: usize) -> usize {
        if self.ins_orig.is_empty() {
            return aug_off;
        }
        let mut lo = 0usize;
        let mut hi = self.ins_orig.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.ins_orig[mid] + mid < aug_off {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        aug_off - lo
    }

    #[inline]
    pub(super) fn map_span(&self, aug_range: Span) -> Span {
        self.map_offset(aug_range.start)..self.map_offset(aug_range.end)
    }
}

/// 校验缩进超过 3 列的空列表项是否归属有效祖先列表链（逐级满足 `parent.content_col <= child <= parent.content_col + 3` 直到 `<= 3`），
/// 避免将 4 空格缩进代码块内的 `- ` 误识别为嵌套列表项。
fn has_valid_list_ancestor_chain(
    lines: &[(usize, &str)],
    rel_line: usize,
    quote: &str,
    mut target_cols: usize,
) -> bool {
    let mut scan = rel_line;
    while target_cols > 3 {
        let mut found_parent = false;
        while scan > 0 {
            scan -= 1;
            let body = lines[scan].1;
            let rest = if quote.is_empty() {
                body
            } else if let Some(r) = body.strip_prefix(quote) {
                r
            } else {
                return false;
            };
            if rest.trim().is_empty() {
                if rest.is_empty() {
                    return false;
                }
                continue;
            }
            if let Some(pre) = crate::list::parse_prefix(body)
                && !pre.marker.is_empty()
                && pre.quote == quote
            {
                let p_cols = crate::list::indent_columns_cm(&pre.indent);
                if p_cols < target_cols {
                    let p_content_col =
                        crate::list::indent_columns_cm(&body[pre.quote.len()..pre.content]);
                    if target_cols >= p_content_col && target_cols <= p_content_col + 3 {
                        target_cols = p_cols;
                        found_parent = true;
                        break;
                    }
                    return false;
                }
                continue;
            }
            let lead_len = rest
                .bytes()
                .take_while(|&b| b == b' ' || b == b'\t')
                .count();
            if lead_len == 0 {
                return false;
            }
        }
        if !found_parent {
            return false;
        }
    }
    true
}

/// 为紧贴非空行的空列表项（如 `- a\n- `、`- a\n  - `、`  - a\n    - `、`1. a\n   1. `、`> - a\n>   - `）
/// 在送入 `pulldown_cmark` 的临时副本末尾注入单字节 `'a'` 占位符，规避 CommonMark §4.3 Setext H2 劫持
/// 与 §5.2 空列表项无法打断父项段落的限制。无可用插入点时直接借用原文。
pub(super) fn inject_empty_list_sentinels<'a>(
    masked: &'a str,
    closed_code_ranges: &[(usize, usize)],
    options: Options,
) -> (Cow<'a, str>, EmptyListSentinelMap) {
    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut pos = 0usize;
    for raw in masked.split_inclusive('\n') {
        let body = raw.trim_end_matches(['\r', '\n']);
        lines.push((pos, body));
        pos += raw.len();
    }

    let in_closed_code = |rel_line: usize| -> bool {
        closed_code_ranges
            .iter()
            .any(|&(open, close)| rel_line >= open && rel_line <= close)
    };

    let mut ins_orig: Vec<usize> = Vec::new();
    for (rel_line, &(rel_start, body)) in lines.iter().enumerate() {
        if rel_line == 0 {
            continue;
        }
        let prev_body = lines[rel_line - 1].1;
        if prev_body.trim().is_empty() {
            continue;
        }
        let Some(pre) = crate::list::parse_prefix(body) else {
            continue;
        };
        if pre.marker.is_empty() || pre.has_content || in_closed_code(rel_line) {
            continue;
        }
        let indent_cols = crate::list::indent_columns_cm(&pre.indent);
        if indent_cols > 3 && !has_valid_list_ancestor_chain(&lines, rel_line, &pre.quote, indent_cols)
        {
            continue;
        }
        // 插入点放在当前行正文末尾（`\r`/`\n` 之前），保持原有换行符与前缀字节完全不动。
        ins_orig.push(rel_start + body.len());
    }

    if !ins_orig.is_empty() {
        // 先以未注入的文本识别跨行行内代码等结构，避免把其正文变成打断段落的列表项。
        let mut protected = vec![false; ins_orig.len()];
        for (event, range) in Parser::new_ext(masked, options).into_offset_iter() {
            if matches!(
                event,
                Event::Code(_)
                    | Event::Html(_)
                    | Event::InlineHtml(_)
                    | Event::Start(
                        Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Link { .. } | Tag::Image { .. }
                    )
            ) {
                let first = ins_orig.partition_point(|&pos| pos < range.start);
                let end = ins_orig.partition_point(|&pos| pos < range.end);
                protected[first..end].fill(true);
            }
        }
        let mut protected = protected.into_iter();
        ins_orig.retain(|_| protected.next() == Some(false));
    }

    if ins_orig.is_empty() {
        return (Cow::Borrowed(masked), EmptyListSentinelMap { ins_orig });
    }

    let mut out = String::with_capacity(masked.len() + ins_orig.len());
    let mut prev = 0usize;
    for &ins in &ins_orig {
        out.push_str(&masked[prev..ins]);
        out.push('a');
        prev = ins;
    }
    out.push_str(&masked[prev..]);
    (Cow::Owned(out), EmptyListSentinelMap { ins_orig })
}

struct FenceCandidate {
    /// 相对于 `source` 的行索引。
    rel_line: usize,
    /// 相对于整段输入 `text` 的行号。
    abs_line: usize,
    /// 行首相对于 `source` 的字节偏移。
    rel_start: usize,
    /// 行内容长度（不含 `\r`/`\n`）。
    body_len: usize,
    /// 围栏定界符相对 `source` 的字节范围。
    fence_rel: Span,
    /// 围栏后的 info 区间（到 `body_len`）相对 `source` 的字节范围。
    info_rel: Span,
    fence_char: char,
    count: usize,
    info_empty: bool,
}

/// 剥离行首重复的引用前缀（`>` 及其后至多一个空格/制表符）与列表续行缩进，返回候选正文起始字节偏移。
///
/// 仅在存在 `>` 前缀时额外允许剥离列表缩进空白，避免把顶层 4 空格缩进代码块误判为围栏代码块。
pub(super) fn strip_container_prefix(body: &str) -> usize {
    let mut pos = 0usize;
    let mut saw_quote = false;
    let bytes = body.as_bytes();
    while pos < bytes.len() {
        let ws = bytes[pos..]
            .iter()
            .take_while(|&&b| b == b' ')
            .count();
        if saw_quote && ws > 3 && bytes.get(pos + ws) != Some(&b'>') {
            // 引用内部允许嵌套列表续行产生任意数量的空格（如 `>      ```python`）。
            pos += ws;
            break;
        }
        if ws <= 3 && bytes.get(pos + ws) == Some(&b'>') {
            saw_quote = true;
            pos += ws + 1;
            if matches!(bytes.get(pos), Some(b' ' | b'\t')) {
                pos += 1;
            }
            continue;
        }
        if saw_quote {
            pos += ws;
        }
        break;
    }
    pos
}

/// 识别行首 0–3 空格（或剥离引用/列表前缀后）+ ≥3 个 `` ` `` / `~` / `·` 的围栏候选行。
fn parse_fence_candidate(
    rel_line: usize,
    abs_line: usize,
    rel_start: usize,
    body: &str,
) -> Option<FenceCandidate> {
    let prefix = strip_container_prefix(body);
    let after_prefix = &body[prefix..];
    let indent = if prefix > 0 {
        // 剥离引用前缀后允许嵌套列表的额外缩进空白。
        after_prefix.bytes().take_while(|&b| b == b' ').count()
    } else {
        let ws = after_prefix.bytes().take_while(|&b| b == b' ').count();
        if ws > 3 {
            return None;
        }
        ws
    };
    let rest = &after_prefix[indent..];
    let first = rest.chars().next()?;
    if !matches!(first, '`' | '~' | '·') {
        return None;
    }
    let count = rest.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let fence_bytes = count * first.len_utf8();
    let info = &rest[fence_bytes..];
    // CommonMark 规定反引号围栏的 info string 不能包含反引号（排除 ```code``` 行内代码）。
    if first == '`' && info.contains('`') {
        return None;
    }
    if first == '·' && info.contains('·') {
        return None;
    }
    let fence_start = rel_start + prefix + indent;
    let fence_end = fence_start + fence_bytes;
    let line_end = rel_start + body.len();
    Some(FenceCandidate {
        rel_line,
        abs_line,
        rel_start,
        body_len: body.len(),
        fence_rel: fence_start..fence_end,
        info_rel: fence_end..line_end,
        fence_char: first,
        count,
        info_empty: info.trim().is_empty(),
    })
}

/// 判断该行是否为潜在的 Setext 下划线行（剥离可选引用前缀与嵌套列表容器缩进后为全 `-` 或全 `=`）。
/// 返回 `(字符, 连续数量)`；带尾随空格/制表符的单个 `-`（如 `- ` / `  - ` / `    - `）属于空无序列表项，
/// 绝不视为 Setext 候选。
fn parse_setext_candidate(prev_body: Option<&str>, body: &str) -> Option<(u8, usize)> {
    let prefix = strip_container_prefix(body);
    let after_quote = &body[prefix..];
    let indent = after_quote.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 && prefix == 0 {
        // 顶层 4+ 空格只有在上一行本身是列表/引用或带缩进续行时，才可能作为列表内部 Setext 下划线出现。
        let prev_in_container = prev_body.is_some_and(|p| {
            crate::list::parse_prefix(p).is_some()
                || p.as_bytes().first().is_some_and(|b| matches!(b, b' ' | b'\t'))
        });
        if !prev_in_container {
            return None;
        }
    }
    let raw_tail = &after_quote[indent..];
    let trimmed = raw_tail.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return None;
    }
    let first = trimmed.as_bytes()[0];
    if !matches!(first, b'-' | b'=') {
        return None;
    }
    if !trimmed.bytes().all(|b| b == first) {
        return None;
    }
    // 单个 `-` 后紧跟空白（`- ` / `-\t`）是有效空无序列表项，绝不能当成 Setext 候选掩码为 `x `。
    if first == b'-' && trimmed.len() == 1 && raw_tail.len() > 1 {
        return None;
    }
    Some((first, trimmed.len()))
}

/// 判断该行是否为独占 `$$` 或 `\[` 围栏行（行首 0–3 空格 + 定界符 + 可选尾随空白）。
fn is_math_fence_line(body: &str) -> bool {
    let indent = body.bytes().take_while(|&b| b == b' ').count();
    indent <= 3 && matches!(body[indent..].trim_end_matches([' ', '\t']), "$$" | "\\[")
}

/// 判断该行是否为正在输入的空加粗编辑行（允许可选引用/列表前缀 + 0–3 空格 + `****` + 可选尾随空白）。
/// 返回行内剥离引用/列表前缀后的正文起始偏移，便于仅掩码正文中的 `*` 而不破坏列表标记 `* `。
fn empty_bold_content_offset(body: &str) -> Option<usize> {
    let content_offset = crate::list::parse_prefix(body).map_or(0, |p| p.content);
    let rest = &body[content_offset..];
    let indent = rest.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    (rest[indent..].trim_end_matches([' ', '\t']) == "****").then_some(content_offset)
}

/// 判断行首（剥离可选引用 `> ` 与已有带空白列表前缀后）是否为裸列表标记（无尾随空白的 `-`/`*`/`+`/`1.`/`1)`）。
/// 返回需要替换为 `,` 以阻止早产为列表项的标记字节偏移。
fn bare_list_marker_byte_offset(body: &str) -> Option<usize> {
    let mut pos = 0usize;
    loop {
        let rest = &body[pos..];
        let indent = rest.bytes().take_while(|&b| b == b' ').count();
        if indent > 3 {
            return None;
        }
        let after = &rest[indent..];
        if let Some(after_gt) = after.strip_prefix('>') {
            pos += indent + 1;
            if after_gt.starts_with([' ', '\t']) {
                pos += 1;
            }
            continue;
        }
        if let Some(first) = after.as_bytes().first().copied()
            && matches!(first, b'-' | b'*' | b'+')
            && after.as_bytes().get(1).is_some_and(|b| matches!(b, b' ' | b'\t'))
        {
            let ws = after[1..].bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
            pos += indent + 1 + ws;
            continue;
        }
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if (1..=9).contains(&digits)
            && after.as_bytes().get(digits).is_some_and(|b| matches!(b, b'.' | b')'))
            && after
                .as_bytes()
                .get(digits + 1)
                .is_some_and(|b| matches!(b, b' ' | b'\t'))
        {
            let ws = after[digits + 1..]
                .bytes()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count();
            pos += indent + digits + 1 + ws;
            continue;
        }
        break;
    }

    let rest = &body[pos..];
    let indent = rest.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let tail = &rest[indent..];
    if matches!(tail, "-" | "*" | "+") {
        return Some(pos + indent);
    }
    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&digits)
        && tail.len() == digits + 1
        && matches!(tail.as_bytes()[digits], b'.' | b')')
    {
        return Some(pos + indent + digits);
    }
    None
}

/// 判断该行是否为空加粗候选行（防止空行点击加粗插入 `****` 被早产为水平分割线）。
fn is_empty_bold_candidate(body: &str) -> bool {
    empty_bold_content_offset(body).is_some()
}

/// 判断当前编辑行是否需要启用编辑行守护（待提交围栏、孤立 `$$`、空加粗 `****` 或非空行下方 Setext 候选）。
pub fn needs_editing_line_guard(prev_line: Option<&str>, current_line: &str) -> bool {
    let body = current_line.trim_end_matches(['\r', '\n']);
    if parse_fence_candidate(0, 0, 0, body).is_some()
        || is_math_fence_line(body)
        || is_empty_bold_candidate(body)
    {
        return true;
    }
    if let Some(prev) = prev_line
        && !prev.trim().is_empty()
        && parse_setext_candidate(Some(prev.trim_end_matches(['\r', '\n'])), body).is_some()
    {
        return true;
    }
    false
}

/// 前置掩码：对 `&text[offset..]` 执行未闭合围栏隔离与编辑行守护。
///
/// `base_line` 是 `offset` 所在行号，`editing_line` 是当前正在编辑的绝对行号。
pub(super) fn prepare_fences_and_edit_line<'a>(
    text: &'a str,
    offset: usize,
    base_line: usize,
    editing_line: Option<usize>,
) -> GuardOutput<'a> {
    let source = &text[offset..];
    if source.is_empty() {
        return GuardOutput {
            masked: Cow::Borrowed(source),
            pending_fences: Vec::new(),
            skip_math_line: None,
            closed_code_ranges: Vec::new(),
        };
    }

    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut candidates: Vec<FenceCandidate> = Vec::new();
    let mut pos = 0;
    for (rel_line, raw) in source.split_inclusive('\n').enumerate() {
        let body = raw.trim_end_matches(['\r', '\n']);
        lines.push((pos, body));
        if let Some(cand) = parse_fence_candidate(rel_line, base_line + rel_line, pos, body) {
            candidates.push(cand);
        }
        pos += raw.len();
    }

    // 1. 配对围栏：区分已闭合代码块区间与孤立/编辑期围栏。
    let mut closed_code_ranges: Vec<(usize, usize)> = Vec::new();
    let mut pending_fences: Vec<PendingFence> = Vec::new();
    let mut mask_ranges: Vec<Span> = Vec::new();

    let mut i = 0;
    while i < candidates.len() {
        let cand = &candidates[i];
        if cand.fence_char == '·' {
            pending_fences.push(PendingFence {
                line: (offset + cand.rel_start)..(offset + cand.rel_start + cand.body_len),
                fence: (offset + cand.fence_rel.start)..(offset + cand.fence_rel.end),
                info: (offset + cand.info_rel.start)..(offset + cand.info_rel.end),
                fence_char: cand.fence_char,
            });
            i += 1;
            continue;
        }
        let is_editing = editing_line == Some(cand.abs_line);
        let closing_idx = if is_editing {
            None
        } else {
            ((i + 1)..candidates.len()).find(|&j| {
                let c = &candidates[j];
                c.fence_char == cand.fence_char
                    && c.count >= cand.count
                    && c.info_empty
                    && editing_line != Some(c.abs_line)
            })
        };
        if let Some(j) = closing_idx {
            closed_code_ranges.push((cand.rel_line, candidates[j].rel_line));
            i = j + 1;
        } else {
            pending_fences.push(PendingFence {
                line: (offset + cand.rel_start)..(offset + cand.rel_start + cand.body_len),
                fence: (offset + cand.fence_rel.start)..(offset + cand.fence_rel.end),
                info: (offset + cand.info_rel.start)..(offset + cand.info_rel.end),
                fence_char: cand.fence_char,
            });
            mask_ranges.push(cand.fence_rel.start..(cand.rel_start + cand.body_len));
            i += 1;
        }
    }

    let in_closed_code = |rel_line: usize| -> bool {
        closed_code_ranges
            .iter()
            .any(|&(open, close)| rel_line >= open && rel_line <= close)
    };

    // 2. Setext 标题防误触：
    //    - 段落下方正在编辑的 `-`/`--`/`---`/`===` 行不早产为 Setext 标题；
    //    - 非编辑态下单字符 `-` / `=` 也不触发 Setext（对齐 Typora 需 2 字符及以上）。
    let mut setext_mask_lines: Vec<usize> = Vec::new();
    for (rel_line, &(_, body)) in lines.iter().enumerate() {
        if rel_line == 0 || in_closed_code(rel_line) {
            continue;
        }
        let prev_body = lines[rel_line - 1].1;
        if prev_body.trim().is_empty() {
            continue;
        }
        if let Some((_, count)) = parse_setext_candidate(Some(prev_body), body) {
            let abs_line = base_line + rel_line;
            if editing_line == Some(abs_line) || count < 2 {
                setext_mask_lines.push(rel_line);
            }
        }
    }

    // 3. 孤立 `$$` 编辑行防劫持。
    let skip_math_line = editing_line.and_then(|edit_abs| {
        let rel_line = edit_abs.checked_sub(base_line)?;
        let &(_, body) = lines.get(rel_line)?;
        (!in_closed_code(rel_line) && is_math_fence_line(body)).then_some(rel_line)
    });

    // 4. 空加粗编辑行 `****` 防早产为水平分割线（仅掩码正文区 `*`，保留前缀中的 `* ` 列表标记）。
    let empty_bold_mask = editing_line.and_then(|edit_abs| {
        let rel_line = edit_abs.checked_sub(base_line)?;
        let &(_, body) = lines.get(rel_line)?;
        if in_closed_code(rel_line) {
            return None;
        }
        empty_bold_content_offset(body).map(|content_offset| (rel_line, content_offset))
    });

    // 5. 行首裸列表标记防早产（无尾随空白的 `-` / `*` / `+` / `1.` / `1)` 不触发列表圆点/编号）。
    let mut bare_list_masks: Vec<usize> = Vec::new();
    for (rel_line, &(rel_start, body)) in lines.iter().enumerate() {
        if in_closed_code(rel_line) || setext_mask_lines.contains(&rel_line) {
            continue;
        }
        if let Some(local_byte) = bare_list_marker_byte_offset(body) {
            bare_list_masks.push(rel_start + local_byte);
        }
    }

    if mask_ranges.is_empty()
        && setext_mask_lines.is_empty()
        && empty_bold_mask.is_none()
        && bare_list_masks.is_empty()
    {
        return GuardOutput {
            masked: Cow::Borrowed(source),
            pending_fences,
            skip_math_line,
            closed_code_ranges,
        };
    }

    let mut bytes = source.as_bytes().to_vec();
    for range in mask_ranges {
        // 仅将 ASCII 标点/围栏字节替换为等长 `x`，保留多字节 UTF-8 与空白，防止触发代码或行内样式。
        for b in &mut bytes[range] {
            if b.is_ascii_punctuation() {
                *b = b'x';
            }
        }
    }
    for rel_line in setext_mask_lines {
        let (rel_start, body) = lines[rel_line];
        for b in &mut bytes[rel_start..rel_start + body.len()] {
            if matches!(*b, b'-' | b'=') {
                *b = b'x';
            }
        }
    }
    if let Some((rel_line, content_offset)) = empty_bold_mask {
        let (rel_start, body) = lines[rel_line];
        for b in &mut bytes[rel_start + content_offset..rel_start + body.len()] {
            if *b == b'*' {
                *b = b'x';
            }
        }
    }
    for byte_offset in bare_list_masks {
        // 用非列表标点 `,` 替换，避免统计字数时将孤立 `-` 误算作英文单词。
        bytes[byte_offset] = b',';
    }

    GuardOutput {
        masked: Cow::Owned(String::from_utf8(bytes).expect("围栏与编辑行掩码必须保留 UTF-8")),
        pending_fences,
        skip_math_line,
        closed_code_ranges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlockKind, Markdown, MarkdownOptions, Style, is_in_literal_or_hr};

    #[test]
    fn empty_bold_guard_prevents_premature_rule_on_plain_quote_and_list_lines() {
        assert!(needs_editing_line_guard(None, "****"));
        assert!(needs_editing_line_guard(None, "  ****  "));
        assert!(needs_editing_line_guard(None, "> ****"));
        assert!(needs_editing_line_guard(None, "- ****"));
        assert!(needs_editing_line_guard(None, "* ****"));
        assert!(needs_editing_line_guard(None, "1. ****"));
        assert!(!needs_editing_line_guard(None, "    ****"));
        assert!(!needs_editing_line_guard(None, "**a**"));
        assert!(!needs_editing_line_guard(None, "---"));

        // 编辑行守护直接对正文区 `*` 做等长掩码，且保留列表/引用前缀（尤其是 `* `）。
        assert_eq!(
            prepare_fences_and_edit_line("****", 0, 0, Some(0)).masked.as_ref(),
            "xxxx"
        );
        assert_eq!(
            prepare_fences_and_edit_line("****", 0, 0, None).masked.as_ref(),
            "****"
        );
        assert_eq!(
            prepare_fences_and_edit_line("> ****", 0, 0, Some(0)).masked.as_ref(),
            "> xxxx"
        );
        assert_eq!(
            prepare_fences_and_edit_line("* ****", 0, 0, Some(0)).masked.as_ref(),
            "* xxxx"
        );
        assert_eq!(
            prepare_fences_and_edit_line("- ****", 0, 0, Some(0)).masked.as_ref(),
            "- xxxx"
        );

        // 空行编辑态 `****` 不应早产为水平分割线，也不应触发工具栏禁用。
        let guarded = Markdown::parse_live("****", MarkdownOptions::all(), Some(0));
        assert!(
            !guarded.blocks.iter().any(|b| b.kind == BlockKind::Rule),
            "编辑行守护开启时 `****` 不应解析为水平分割线"
        );
        assert!(!is_in_literal_or_hr("****", &guarded, 2));

        // 键入文字后正常解析为粗体。
        let typed = Markdown::parse_live("**加粗**", MarkdownOptions::all(), Some(0));
        assert!(
            typed.inline_spans.iter().any(|s| s.kind == Style::Strong),
            "键入正文后应正常解析为粗体"
        );

        // 引用行与列表行内输入 `****` 均不早产为水平分割线，且 `* ` 列表标记不被误掩码。
        for sample in ["> ****", "- ****", "* ****", "1. ****"] {
            let md = Markdown::parse_live(sample, MarkdownOptions::all(), Some(0));
            assert!(
                !md.blocks.iter().any(|b| b.kind == BlockKind::Rule),
                "`{sample}` 在编辑行守护下不应产生水平分割线"
            );
            assert!(!is_in_literal_or_hr(sample, &md, sample.len() - 2));
        }
        let star_list = Markdown::parse_live("* ****", MarkdownOptions::all(), Some(0));
        assert!(
            !star_list.item_marks.is_empty(),
            "`* ****` 的列表标记 `* ` 不应被空加粗掩码破坏"
        );
    }

    #[test]
    fn bare_list_markers_without_whitespace_do_not_trigger_list_rendering() {
        for bare in ["-", "  -", "*", "+", "1.", "1)", "> -", "-\n下文"] {
            let md = Markdown::parse_live(bare, MarkdownOptions::all(), Some(0));
            assert!(
                md.item_marks.is_empty(),
                "`{bare}` 无尾随空白不应生成列表标记"
            );
            assert!(
                !md.styles.iter().any(|s| s.style == Style::Bullet),
                "`{bare}` 无尾随空白不应生成圆点样式"
            );
            assert!(
                !md.blocks
                    .iter()
                    .any(|b| matches!(b.kind, BlockKind::List { .. } | BlockKind::ListItem { .. })),
                "`{bare}` 无尾随空白不应解析为列表块"
            );

            // 离开编辑行后同样不将裸符号渲染为列表圆点
            let settled = Markdown::parse_live(bare, MarkdownOptions::all(), None);
            assert!(settled.item_marks.is_empty());
            assert!(!settled.styles.iter().any(|s| s.style == Style::Bullet));
        }

        // 嵌套列表内单独输入的 `-` 也不应提前变成第二级圆点
        let nested = Markdown::parse_live("- -", MarkdownOptions::all(), Some(0));
        assert_eq!(nested.item_marks.len(), 1);

        // 带空格/制表符后立即正常解析为列表并渲染圆点/编号
        for valid in ["- ", "-\t", "* ", "+ ", "1. ", "1) ", "> - "] {
            let md = Markdown::parse_live(valid, MarkdownOptions::all(), Some(0));
            assert_eq!(md.item_marks.len(), 1, "`{valid}` 应正常生成列表标记");
        }

        // `--` / `---` 不受裸列表掩码影响，且字数统计不把孤立 `-` 当作单词
        let rule = Markdown::parse_live("---", MarkdownOptions::all(), Some(0));
        assert!(rule.blocks.iter().any(|b| b.kind == BlockKind::Rule));
        let stats = crate::count_doc_stats("-", MarkdownOptions::all());
        assert_eq!(stats.words, 0);
        assert_eq!(stats.chars, 1);
    }

    #[test]
    fn sentinel_preserves_multiline_inline_code_and_real_empty_items() {
        use crate::Style;

        for marker in ["* ", "+ ", "1. "] {
            let code = format!("`代码\n{marker}\n继续`");
            let text = format!("上文 {code} 结束\n\n- 列表\n- ");
            let md = Markdown::parse_live(&text, MarkdownOptions::all(), None);

            assert!(
                md.styles.iter().any(|style| {
                    style.style == Style::Code && text[style.range.clone()] == code
                }),
                "{marker:?}",
            );
            assert_eq!(md.item_marks.len(), 2, "{marker:?}");
            assert_eq!(md.item_marks[1].marker, text.len() - 2..text.len());
        }
    }

    #[test]
    fn empty_unordered_and_nested_list_items_never_become_literal_dash_or_setext_heading() {
        // 完整复现截图场景：1 级项下回车 `- `、2 级项下回车 `  - `、2 级项下再缩进 3 级 `    - `。
        let doc = concat!(
            "- 普通行内代码：`const version = \"1.14.9\";`\n",
            "- \n",
            "  - 包含反引号的行内代码：``使用 `双反引号` 包裹单反引号``\n",
            "  - \n",
            "  - CommonMark 空格裁剪规则：`` `code` `` 与 `` spaced ``\n",
            "  - \n",
            "  - 空反引号与特殊符号：`<div>&amp;</div>`\n",
            "    - "
        );

        for editing in [None, Some(1), Some(3), Some(5), Some(7)] {
            let md = Markdown::parse_live(doc, MarkdownOptions::all(), editing);
            assert!(
                md.headings.is_empty() && md.setext_lines.is_empty(),
                "空无序列表项绝不应触发 Setext 标题 (editing={editing:?}): headings={:?} setext={:?}",
                md.headings,
                md.setext_lines
            );
            assert_eq!(
                md.item_marks.len(),
                8,
                "8 行（含 4 个空列表项）均应解析为独立列表项 (editing={editing:?})"
            );

            // 验证每一行深度与标记隐藏区间精确无偏移。
            let expected_depths = [1usize, 1, 2, 2, 2, 2, 2, 3];
            let mut offset = 0usize;
            for (line_idx, raw_line) in doc.split_inclusive('\n').enumerate() {
                let body = raw_line.trim_end_matches('\n');
                assert_eq!(
                    md.item_depth_on_line(offset, body),
                    expected_depths[line_idx],
                    "第 {line_idx} 行 `{body}` 列表深度应为 {} (editing={editing:?})",
                    expected_depths[line_idx]
                );
                let mark = md
                    .item_mark_on_line(offset, body)
                    .unwrap_or_else(|| panic!("第 {line_idx} 行 `{body}` 缺少 ItemMark"));
                assert_eq!(
                    &doc[mark.marker.clone()],
                    "- ",
                    "第 {line_idx} 行标记切片应精确对应 `- `"
                );
                offset += raw_line.len();
            }
        }

        // 连续多层嵌套空子项（含 `- ` / `* ` / `+ ` / `1. ` / 引用内列表）均立即解析为对应层级。
        for (sample, expected_marks, last_depth) in [
            ("- a\n  - ", 2, 2),
            ("- a\n  * ", 2, 2),
            ("- a\n  + ", 2, 2),
            ("1. a\n   1. ", 2, 2),
            ("- a\n  - \n    - \n      - ", 4, 4),
            ("> - a\n>   - ", 2, 2),
            ("普通段落\n- ", 1, 1),
        ] {
            let md = Markdown::parse_live(sample, MarkdownOptions::all(), None);
            assert!(
                md.headings.is_empty() && md.setext_lines.is_empty(),
                "`{sample:?}` 不应触发 Setext 标题"
            );
            assert_eq!(
                md.item_marks.len(),
                expected_marks,
                "`{sample:?}` 应生成 {expected_marks} 个列表标记"
            );
            let last_start = sample.rfind('\n').map_or(0, |i| i + 1);
            assert_eq!(
                md.item_depth_on_line(last_start, &sample[last_start..]),
                last_depth,
                "`{sample:?}` 末行深度应为 {last_depth}"
            );
        }

        // 反向守护：空行后 4 空格 `    - ` 仍为缩进代码块；代码块内部 `- a\n  - ` 不受占位影响；
        // 裸单字符 `-` / `    -` 既不成列表也不成 Setext；真实 `标题\n---` 离开编辑行仍为 Setext H2。
        let indented_code = "段落\n\n    - ";
        let md_code = Markdown::parse_live(indented_code, MarkdownOptions::all(), None);
        assert!(md_code.item_marks.is_empty());
        assert!(
            md_code
                .blocks
                .iter()
                .any(|b| b.kind == BlockKind::Code)
        );

        let fenced = "```md\n- a\n  - \n```";
        let md_fence = Markdown::parse_live(fenced, MarkdownOptions::all(), None);
        assert!(md_fence.item_marks.is_empty());
        assert_eq!(md_fence.code_blocks.len(), 1);

        let nested_bare_dash = "- 一级\n  - 二级\n    -";
        let md_bare = Markdown::parse_live(nested_bare_dash, MarkdownOptions::all(), Some(2));
        assert!(md_bare.headings.is_empty());
        assert_eq!(md_bare.item_marks.len(), 2);
        let md_bare_settled = Markdown::parse_live(nested_bare_dash, MarkdownOptions::all(), None);
        assert!(md_bare_settled.headings.is_empty());
        assert_eq!(md_bare_settled.item_marks.len(), 2);

        let real_setext = "标题\n---";
        assert!(needs_editing_line_guard(Some("标题"), "---"));
        assert!(!needs_editing_line_guard(Some("- 项"), "- "));
        assert!(!needs_editing_line_guard(Some("  - 项"), "    - "));
        let md_setext_editing = Markdown::parse_live(real_setext, MarkdownOptions::all(), Some(1));
        assert!(md_setext_editing.headings.is_empty());
        let md_setext_done = Markdown::parse_live(real_setext, MarkdownOptions::all(), None);
        assert_eq!(md_setext_done.headings.len(), 1);
        assert_eq!(md_setext_done.headings[0].level, 2);
    }
}
