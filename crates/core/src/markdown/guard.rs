//! 解析前置围栏隔离与编辑行早产守护（严格保持 UTF-8 字节长度与行号不变）。
//!
//! 在 `math::prepare` 与 `pulldown_cmark` 之前执行，确保：
//! 1. 孤立未闭合围栏行（```` ``` ```` / `~~~` / `···`）绝不吞并下文或触发内联代码样式；
//! 2. 编辑行上的围栏行绝不劫持下文已有代码块；
//! 3. 段落下方正在输入 `-` / `--` / `---` / `===` 时不早产 Setext 标题，且单字符 `-`/`=` 不误成 Setext；
//! 4. 正在输入孤立 `$$` 时不劫持下文已有块级公式；
//! 5. 当前编辑行仅含空加粗占位 `****`（可带引用/列表前缀）时不早产为水平分割线。

use std::borrow::Cow;

use super::model::{PendingFence, Span};

pub(super) struct GuardOutput<'a> {
    pub masked: Cow<'a, str>,
    pub pending_fences: Vec<PendingFence>,
    pub skip_math_line: Option<usize>,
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

/// 识别行首 0–3 空格 + ≥3 个 `` ` `` / `~` / `·` 的围栏候选行。
fn parse_fence_candidate(
    rel_line: usize,
    abs_line: usize,
    rel_start: usize,
    body: &str,
) -> Option<FenceCandidate> {
    let indent = body.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &body[indent..];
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
    let fence_start = rel_start + indent;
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

/// 判断该行是否为潜在的 Setext 下划线行（行首 0–3 空格 + 全 `-` 或全 `=` + 可选尾随空白）。
/// 返回 `(字符, 连续数量)`。
fn parse_setext_candidate(body: &str) -> Option<(u8, usize)> {
    let indent = body.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let trimmed = body[indent..].trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return None;
    }
    let first = trimmed.as_bytes()[0];
    if !matches!(first, b'-' | b'=') {
        return None;
    }
    if trimmed.bytes().all(|b| b == first) {
        Some((first, trimmed.len()))
    } else {
        None
    }
}

/// 判断该行是否为独占 `$$` 行（行首 0–3 空格 + `$$` + 可选尾随空白）。
fn is_math_fence_line(body: &str) -> bool {
    let indent = body.bytes().take_while(|&b| b == b' ').count();
    indent <= 3 && body[indent..].trim_end_matches([' ', '\t']) == "$$"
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
        && parse_setext_candidate(body).is_some()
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
            mask_ranges.push(cand.rel_start..(cand.rel_start + cand.body_len));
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
        if let Some((_, count)) = parse_setext_candidate(body) {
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

    if mask_ranges.is_empty() && setext_mask_lines.is_empty() && empty_bold_mask.is_none() {
        return GuardOutput {
            masked: Cow::Borrowed(source),
            pending_fences,
            skip_math_line,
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

    GuardOutput {
        masked: Cow::Owned(String::from_utf8(bytes).expect("围栏与编辑行掩码必须保留 UTF-8")),
        pending_fences,
        skip_math_line,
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
}
