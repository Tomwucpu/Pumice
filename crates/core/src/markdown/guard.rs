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

/// 校验缩进超过 3 列的空/裸列表项是否归属有效祖先列表链（逐级满足 `parent.content_col <= child <= parent.content_col + 3` 直到 `<= 3`），
/// 允许跳过松散列表的单个空行，避免将 4 空格缩进代码块内的 `- ` 误识别为嵌套列表项。
fn has_valid_list_ancestor_chain(
    lines: &[(usize, &str)],
    rel_line: usize,
    quote: &str,
    mut target_cols: usize,
) -> bool {
    let mut scan = rel_line;
    while target_cols > 3 {
        let mut found_parent = false;
        let mut bare_blanks = 0usize;
        while scan > 0 {
            scan -= 1;
            let body = lines[scan].1;
            let rest = if quote.is_empty() {
                body
            } else if let Some(r) = body.strip_prefix(quote) {
                r
            } else if body.trim_end() == quote.trim_end() {
                ""
            } else {
                return false;
            };
            if rest.trim().is_empty() {
                if rest.is_empty() {
                    bare_blanks += 1;
                    if bare_blanks >= 2 {
                        return false;
                    }
                }
                continue;
            }
            bare_blanks = 0;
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
        let i = closed_code_ranges.partition_point(|&(_, close)| close < rel_line);
        closed_code_ranges
            .get(i)
            .is_some_and(|&(open, _)| open <= rel_line)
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

struct TableBreakPatch {
    /// 注入分隔串在扩展文本中的起始偏移。
    aug_start: usize,
    /// 注入点在原始输入中的锚点偏移。
    orig_pos: usize,
    /// 注入分隔串字节长度。
    ins_len: usize,
    /// 截至当前条目（含）的累计注入字节数。
    cum_ins: usize,
}

/// 表格收束哨兵偏移回映表（`O(log K)`），并维护原始行号平移以同步代码块闭区间与数学守护行。
pub(super) struct TableBreakMap {
    patches: Vec<TableBreakPatch>,
    /// 每个哨兵插入点所在的原始行号（严格递增，每处恰好插入 1 个 `\n`）。
    inserted_orig_lines: Vec<usize>,
}

impl TableBreakMap {
    pub(super) fn identity() -> Self {
        Self {
            patches: Vec::new(),
            inserted_orig_lines: Vec::new(),
        }
    }

    #[inline]
    pub(super) fn map_offset(&self, aug_off: usize) -> usize {
        if self.patches.is_empty() {
            return aug_off;
        }
        let idx = self
            .patches
            .partition_point(|e| e.aug_start + e.ins_len <= aug_off);
        let prev_cum = idx.checked_sub(1).map_or(0, |i| self.patches[i].cum_ins);
        if let Some(entry) = self.patches.get(idx)
            && aug_off > entry.aug_start
        {
            return entry.orig_pos;
        }
        aug_off.saturating_sub(prev_cum)
    }

    #[inline]
    pub(super) fn map_span(&self, aug_range: Span) -> Span {
        self.map_offset(aug_range.start)..self.map_offset(aug_range.end)
    }

    #[inline]
    pub(super) fn shift_line(&self, orig_line: usize) -> usize {
        if self.inserted_orig_lines.is_empty() {
            return orig_line;
        }
        orig_line
            + self
                .inserted_orig_lines
                .partition_point(|&ins_line| ins_line <= orig_line)
    }

    pub(super) fn shift_line_ranges<'a>(
        &self,
        ranges: &'a [(usize, usize)],
    ) -> Cow<'a, [(usize, usize)]> {
        if self.inserted_orig_lines.is_empty() || ranges.is_empty() {
            return Cow::Borrowed(ranges);
        }
        Cow::Owned(
            ranges
                .iter()
                .map(|&(open, close)| (self.shift_line(open), self.shift_line(close)))
                .collect(),
        )
    }
}

/// 为紧跟 GFM 表格且在行内代码/行内公式之外不含未转义 `|` 的续行注入隐形分隔哨兵：
/// - 顶层或列表内注入 `\n`；引用块同层内注入 `>...\n` 保持外层引用不断裂；
/// - 99% 无紧邻无竖线续行的文档直接走零拷贝快路径 `Cow::Borrowed`。
pub(super) fn inject_table_break_sentinels<'a>(
    input: &'a str,
    closed_code_ranges: &[(usize, usize)],
    options: Options,
    inline_math: bool,
) -> (Cow<'a, str>, TableBreakMap) {
    if !input.contains('|') || !input.contains('-') {
        return (Cow::Borrowed(input), TableBreakMap::identity());
    }

    let in_closed_code = |rel_line: usize| -> bool {
        let i = closed_code_ranges.partition_point(|&(_, close)| close < rel_line);
        closed_code_ranges
            .get(i)
            .is_some_and(|&(open, _)| open <= rel_line)
    };

    // 1. 轻量 O(N) 预扫描：仅当存在「分隔行之后紧跟非空且不含有效 `|` 的行」时才进入精确阶段。
    let mut line_starts: Vec<usize> = Vec::new();
    let mut lines: Vec<&str> = Vec::new();
    let mut pos = 0usize;
    for raw in input.split_inclusive('\n') {
        line_starts.push(pos);
        lines.push(raw.trim_end_matches(['\r', '\n']));
        pos += raw.len();
    }

    let mut has_candidate = false;
    let mut i = 1usize;
    while i < lines.len() {
        if !in_closed_code(i) && crate::table::is_table_delimiter_line(lines[i]) {
            let delim_trimmed = lines[i].trim_start_matches([' ', '\t']);
            let (_, qd) = crate::table::scan_delimiter_container_prefix(delim_trimmed);
            let mut j = i + 1;
            while j < lines.len() {
                if in_closed_code(j) {
                    break;
                }
                let body = lines[j].trim_start_matches([' ', '\t']);
                let prefix_len = crate::table::strip_row_container_prefix(body, qd);
                let stripped = &body[prefix_len..];
                if stripped.trim().is_empty() {
                    break;
                }
                if !crate::table::line_has_table_pipe(stripped, inline_math) {
                    has_candidate = true;
                    break;
                }
                j += 1;
            }
            if has_candidate {
                break;
            }
            i = j;
        }
        i += 1;
    }
    if !has_candidate {
        return (Cow::Borrowed(input), TableBreakMap::identity());
    }

    // 2. 精确阶段：借助 pulldown_cmark 定位真实 Tag::Table，并在首个无有效 `|` 的数据行前注入分隔哨兵。
    let mut insertions: Vec<(usize, String)> = Vec::new();
    let mut current: Cow<'a, str> = Cow::Borrowed(input);
    let mut map = TableBreakMap::identity();

    for _round in 0..8 {
        let mut new_ins: Vec<(usize, String)> = Vec::new();
        for (event, range) in Parser::new_ext(current.as_ref(), options).into_offset_iter() {
            if !matches!(event, Event::Start(Tag::Table(_))) {
                continue;
            }
            let Some(tbl_src) = current.get(range.clone()) else {
                continue;
            };
            let tbl_lines = crate::table::split_line_bounds(tbl_src);
            if tbl_lines.len() < 3 {
                continue;
            }
            let (l1_s, l1_e) = tbl_lines[1];
            let delim_line = &tbl_src[l1_s..l1_e];
            // 列表内嵌引用表格（如 `- > | A | B |\n  > | --- | --- |`）分隔行可能带有列表续行缩进，
            // 先剥离首个 `>` 前的水平缩进再统计引用层数，并在注入哨兵时原样保留该缩进。
            let delim_lead_ws = delim_line
                .bytes()
                .take_while(|&b| b == b' ' || b == b'\t')
                .count();
            let (_, table_qd) =
                crate::table::scan_delimiter_container_prefix(&delim_line[delim_lead_ws..]);

            for &(ls, le) in &tbl_lines[2..] {
                let row_line = &tbl_src[ls..le];
                let row_lead_ws = row_line
                    .bytes()
                    .take_while(|&b| b == b' ' || b == b'\t')
                    .count();
                let prefix_len = row_lead_ws
                    + crate::table::strip_row_container_prefix(&row_line[row_lead_ws..], table_qd);
                let stripped = &row_line[prefix_len..];
                if !crate::table::line_has_table_pipe(stripped, inline_math) {
                    let cur_pos = range.start + ls;
                    let orig_pos = map.map_offset(cur_pos);
                    let row_qd = crate::list::quote_depth_of(&row_line[row_lead_ws..]);
                    let shared_qd = table_qd.min(row_qd);
                    let sentinel = if shared_qd == 0 {
                        "\n".to_owned()
                    } else {
                        let list_indent = &row_line[..row_lead_ws];
                        let markers = std::iter::repeat_n(">", shared_qd)
                            .collect::<Vec<_>>()
                            .join(" ");
                        format!("{list_indent}{markers}\n")
                    };
                    new_ins.push((orig_pos, sentinel));
                    break;
                }
            }
        }

        if new_ins.is_empty() {
            break;
        }

        let prev_len = insertions.len();
        insertions.extend(new_ins);
        insertions.sort_by_key(|(p, _)| *p);
        insertions.dedup_by_key(|(p, _)| *p);
        if insertions.len() == prev_len {
            break;
        }

        let extra: usize = insertions.iter().map(|(_, s)| s.len()).sum();
        let mut rebuilt = String::with_capacity(input.len() + extra);
        let mut patches = Vec::with_capacity(insertions.len());
        let mut inserted_orig_lines = Vec::with_capacity(insertions.len());
        let mut prev = 0usize;
        let mut cum = 0usize;
        for (orig_pos, sentinel) in &insertions {
            rebuilt.push_str(&input[prev..*orig_pos]);
            let aug_start = rebuilt.len();
            rebuilt.push_str(sentinel);
            cum += sentinel.len();
            patches.push(TableBreakPatch {
                aug_start,
                orig_pos: *orig_pos,
                ins_len: sentinel.len(),
                cum_ins: cum,
            });
            let orig_line = line_starts
                .partition_point(|&ls| ls <= *orig_pos)
                .saturating_sub(1);
            inserted_orig_lines.push(orig_line);
            prev = *orig_pos;
        }
        rebuilt.push_str(&input[prev..]);
        current = Cow::Owned(rebuilt);
        map = TableBreakMap {
            patches,
            inserted_orig_lines,
        };
    }

    (current, map)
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

/// 校验缩进超过 3 列（或含 Tab）的围栏/数学行是否归属有效祖先列表链
/// （逐级满足 `parent.content_col <= child <= parent.content_col + 3` 直到 `<= 3`），
/// 允许跳过连续缩进空续行与至多 1 行裸空行（支持松散列表内代码块），避免误判顶层缩进代码块。
fn has_list_container_ancestor(
    lines: &[(usize, &str)],
    rel_line: usize,
    quote: &str,
    mut target_cols: usize,
) -> bool {
    let mut scan = rel_line;
    let mut need_at_least_one = target_cols > 0;
    while target_cols > 3 || need_at_least_one {
        let mut found_parent = false;
        let mut bare_blanks = 0usize;
        while scan > 0 {
            scan -= 1;
            let body = lines[scan].1;
            let rest = if quote.is_empty() {
                body
            } else if let Some(r) = body.strip_prefix(quote) {
                r
            } else if body.trim_end() == quote.trim_end() {
                ""
            } else {
                return false;
            };
            if rest.trim().is_empty() {
                if rest.is_empty() {
                    bare_blanks += 1;
                    if bare_blanks >= 2 {
                        return false;
                    }
                }
                continue;
            }
            bare_blanks = 0;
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
                        need_at_least_one = false;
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

/// 解析待提交/闭合围栏行（支持顶层 0–3 空格、列表项同行 `- ``` ` 及任意层级列表缩进续行）。
fn parse_fence_candidate(
    lines: &[(usize, &str)],
    rel_line: usize,
    abs_line: usize,
    rel_start: usize,
    body: &str,
) -> Option<FenceCandidate> {
    // 1. 列表项同行围栏（支持 `- ```rust`、`  1. ```py`、`> - ``` ` 以及混合嵌套 `- > ```rs` / `10. > ```rs` / `- > - ```rs`），仅在无任务复选框时触发。
    if let Some(pre) = crate::list::parse_prefix(body)
        && !pre.marker.is_empty()
        && pre.task.is_none()
    {
        let mut cursor = pre.content;
        loop {
            let inner_q = strip_container_prefix(&body[cursor..]);
            if inner_q > 0 {
                cursor += inner_q;
                continue;
            }
            if let Some(inner_pre) = crate::list::parse_prefix(&body[cursor..])
                && !inner_pre.marker.is_empty()
                && inner_pre.task.is_none()
            {
                cursor += inner_pre.content;
                continue;
            }
            break;
        }
        let after_marker = &body[cursor..];
        if after_marker.trim_start_matches(' ').starts_with(['`', '~', '·']) {
            let extra_ws = after_marker.bytes().take_while(|&b| b == b' ').count();
            if extra_ws <= 3 {
                let rest = &after_marker[extra_ws..];
                if let Some(first) = rest.chars().next()
                    && matches!(first, '`' | '~' | '·')
                {
                    let count = rest.chars().take_while(|&c| c == first).count();
                    if count >= 3 {
                        let fence_bytes = count * first.len_utf8();
                        let info = &rest[fence_bytes..];
                        let indent_cols = crate::list::indent_columns_cm(&pre.indent);
                        if !((first == '`' && info.contains('`'))
                            || (first == '·' && info.contains('·')))
                            && (indent_cols <= 3
                                || !pre.quote.is_empty()
                                || has_list_container_ancestor(lines, rel_line, &pre.quote, indent_cols))
                        {
                            let fence_start = rel_start + cursor + extra_ws;
                            let fence_end = fence_start + fence_bytes;
                            let line_end = rel_start + body.len();
                            return Some(FenceCandidate {
                                rel_line,
                                abs_line,
                                rel_start,
                                body_len: body.len(),
                                fence_rel: fence_start..fence_end,
                                info_rel: fence_end..line_end,
                                fence_char: first,
                                count,
                                info_empty: info.trim().is_empty(),
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. 顶层 / 引用内 / 任意层级列表缩进续行围栏（含 Tab 与 4+ 空格嵌套续行，以及宽列表内嵌引用 `    > ``` `）。
    let mut prefix = strip_container_prefix(body);
    if prefix == 0 {
        let lead_len = body
            .bytes()
            .take_while(|&b| matches!(b, b' ' | b'\t'))
            .count();
        let lead_cols = crate::list::indent_columns_cm(&body[..lead_len]);
        if lead_cols > 3
            && body.as_bytes().get(lead_len) == Some(&b'>')
            && has_list_container_ancestor(lines, rel_line, "", lead_cols)
        {
            prefix = lead_len + strip_container_prefix(&body[lead_len..]);
        }
    }
    let after_prefix = &body[prefix..];
    let ws_len = after_prefix
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let indent_str = &after_prefix[..ws_len];
    let indent_cols = crate::list::indent_columns_cm(indent_str);
    let quote_prefix = &body[..prefix];
    let rest = &after_prefix[ws_len..];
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
    // 普通缩进正文没有围栏符号，不能对其逐行回溯祖先列表。
    if prefix == 0
        && indent_cols > 3
        && !has_list_container_ancestor(lines, rel_line, quote_prefix, indent_cols)
    {
        return None;
    }
    let fence_start = rel_start + prefix + ws_len;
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

/// 判断该行是否为独占 `$$` 或 `\[` 围栏行（支持顶层 0–3 空格、列表同行 `- $$` 及任意层级列表缩进续行）。
fn is_math_fence_line(lines: &[(usize, &str)], rel_line: usize, body: &str) -> bool {
    if let Some(pre) = crate::list::parse_prefix(body)
        && !pre.marker.is_empty()
        && pre.task.is_none()
    {
        let after = &body[pre.content..];
        let extra_ws = after.bytes().take_while(|&b| b == b' ').count();
        if extra_ws <= 3 && matches!(after[extra_ws..].trim_end_matches([' ', '\t']), "$$" | "\\[")
        {
            return true;
        }
    }
    let prefix = strip_container_prefix(body);
    let after = &body[prefix..];
    let ws_len = after.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
    let indent_str = &after[..ws_len];
    let indent_cols = crate::list::indent_columns_cm(indent_str);
    let allowed = prefix > 0
        || (indent_cols <= 3 && !indent_str.contains('\t'))
        || has_list_container_ancestor(lines, rel_line, &body[..prefix], indent_cols);
    allowed && matches!(after[ws_len..].trim_end_matches([' ', '\t']), "$$" | "\\[")
}

/// 轻量级单行形态预判：用于 `needs_editing_line_guard` 快速决定是否对当前编辑行启用守护。
fn looks_like_editing_fence_or_math(prev_line: Option<&str>, body: &str) -> bool {
    let check_tail = |tail: &str| -> bool {
        let trimmed = tail.trim_end_matches([' ', '\t']);
        if matches!(trimmed, "$$" | "\\[") {
            return true;
        }
        let Some(first) = tail.chars().next() else {
            return false;
        };
        if !matches!(first, '`' | '~' | '·') {
            return false;
        }
        let count = tail.chars().take_while(|&c| c == first).count();
        if count < 3 {
            return false;
        }
        let info = &tail[count * first.len_utf8()..];
        !((first == '`' && info.contains('`')) || (first == '·' && info.contains('·')))
    };

    if let Some(pre) = crate::list::parse_prefix(body)
        && !pre.marker.is_empty()
        && pre.task.is_none()
    {
        let after = &body[pre.content..];
        let ws = after.bytes().take_while(|&b| b == b' ').count();
        if ws <= 3 && check_tail(&after[ws..]) {
            return true;
        }
    }

    let prefix = strip_container_prefix(body);
    let after = &body[prefix..];
    let ws = after.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
    let indent_str = &after[..ws];
    let indent_cols = crate::list::indent_columns_cm(indent_str);
    let prev_in_container = prev_line.is_some_and(|p| {
        let p = p.trim_end_matches(['\r', '\n']);
        crate::list::parse_prefix(p).is_some()
            || p.as_bytes().first().is_some_and(|b| matches!(b, b' ' | b'\t'))
    });
    if prefix > 0 || (indent_cols <= 3 && !indent_str.contains('\t')) || prev_in_container {
        return check_tail(&after[ws..]);
    }
    false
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

/// 判断切片（已剥离前导 0–3 空格）是否为 CommonMark ASCII 水平分割线（3+ 同款 `-`/`*`/`_`，中间仅允许空格或 Tab）。
pub(super) fn is_ascii_thematic_break(after_indent: &str) -> bool {
    let Some(&first) = after_indent.as_bytes().first() else {
        return false;
    };
    if !matches!(first, b'-' | b'*' | b'_') {
        return false;
    }
    let mut count = 0usize;
    for b in after_indent.bytes() {
        if b == first {
            count += 1;
        } else if !matches!(b, b' ' | b'\t') {
            return false;
        }
    }
    count >= 3
}

/// 判断行首（剥离可选引用 `> ` 与已有带空白列表前缀后，或处于有效祖先列表链的深缩进子项中）
/// 是否为裸列表标记（无尾随空白的 `-`/`*`/`+`/`1.`/`1)`）。
/// 返回需要替换为 `,` 以阻止早产为列表项的标记字节偏移。
fn bare_list_marker_byte_offset(
    lines: &[(usize, &str)],
    rel_line: usize,
    body: &str,
) -> Option<usize> {
    let mut pos = 0usize;
    let mut quote_end = 0usize;
    let mut saw_list_prefix = false;
    loop {
        let rest = &body[pos..];
        let indent = rest.bytes().take_while(|&b| b == b' ').count();
        if indent > 3 {
            break;
        }
        let after = &rest[indent..];
        if is_ascii_thematic_break(after) {
            return None;
        }
        if let Some(after_gt) = after.strip_prefix('>') {
            pos += indent + 1;
            if after_gt.starts_with([' ', '\t']) {
                pos += 1;
            }
            if !saw_list_prefix {
                quote_end = pos;
            }
            continue;
        }
        if let Some(first) = after.as_bytes().first().copied()
            && matches!(first, b'-' | b'*' | b'+')
            && after.as_bytes().get(1).is_some_and(|b| matches!(b, b' ' | b'\t'))
        {
            let ws = after[1..].bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
            pos += indent + 1 + ws;
            saw_list_prefix = true;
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
            saw_list_prefix = true;
            continue;
        }
        break;
    }

    let rest = &body[pos..];
    let ws_len = rest
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let ws_str = &rest[..ws_len];
    let indent_cols = crate::list::indent_columns_cm(ws_str);
    if indent_cols > 3 {
        if saw_list_prefix
            || !has_valid_list_ancestor_chain(lines, rel_line, &body[..quote_end], indent_cols)
        {
            return None;
        }
    } else if ws_str.contains('\t') {
        return None;
    }
    let tail = &rest[ws_len..];
    if matches!(tail, "-" | "*" | "+") {
        return Some(pos + ws_len);
    }
    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&digits)
        && tail.len() == digits + 1
        && matches!(tail.as_bytes()[digits], b'.' | b')')
    {
        return Some(pos + ws_len + digits);
    }
    None
}

/// 判断该行是否为空加粗候选行（防止空行点击加粗插入 `****` 被早产为水平分割线）。
fn is_empty_bold_candidate(body: &str) -> bool {
    empty_bold_content_offset(body).is_some()
}

/// 识别与无序列表标记同字符碰撞的紧连连续符号（如 `- --`、`* **`、`- ---`、`      - ---`、`> * ***`）。
/// - 长度 `== 2`：在临时副本中等长替换为 `,`，避免 CommonMark §4.1 把 3 个带空格的同款符号早产为裸 `<hr />`
///   （对标 Typora 保留列表项与字面 `--` / `**`）。
/// - 长度 `>= 3`：在临时副本中等长替换为 `_`，对标 Typora 解析为列表项内 `<hr />`（保留列表图标与缩进）。
/// 严格排除 `- - -` / `* * *` 等内部含空格的纯 CommonMark 分割线。
fn list_item_hr_mask_range(body: &str) -> Option<(Span, u8)> {
    let mut pos = 0usize;
    loop {
        let rest = &body[pos..];
        let indent = rest.bytes().take_while(|&b| b == b' ').count();
        if indent > 3 {
            break;
        }
        if let Some(after_gt) = rest[indent..].strip_prefix('>') {
            pos += indent + 1;
            if after_gt.starts_with([' ', '\t']) {
                pos += 1;
            }
            continue;
        }
        break;
    }
    let after_quote = &body[pos..];
    let lead_ws = after_quote
        .bytes()
        .take_while(|&b| matches!(b, b' ' | b'\t'))
        .count();
    let marker_pos = pos + lead_ws;
    let bytes = body.as_bytes();
    let marker = *bytes.get(marker_pos)?;
    if !matches!(marker, b'-' | b'*') {
        return None;
    }
    let after_marker = &body[marker_pos + 1..];
    let total_ws = after_marker
        .bytes()
        .take_while(|&b| matches!(b, b' ' | b'\t'))
        .count();
    if total_ws == 0 {
        return None;
    }
    let tail_start = marker_pos + 1 + total_ws;
    let tail = body[tail_start..].trim_end_matches([' ', '\t']);
    if !tail.bytes().all(|b| b == marker) {
        return None;
    }
    if tail.len() == 2 {
        return Some((tail_start..tail_start + tail.len(), b','));
    }
    let valid_hr_ws = (total_ws <= 4 && !after_marker[..total_ws].contains('\t'))
        || (after_marker.as_bytes()[0] == b'\t' && total_ws == 1);
    if valid_hr_ws && tail.len() >= 3 {
        Some((tail_start..tail_start + tail.len(), b'_'))
    } else {
        None
    }
}

/// 剥离可选引用前缀与 0–3 空格缩进后，若正文恰好是两个同款无序标记（`-`/`*`）加尾随空白（如 `* * ` / `- - `），
/// 返回第二个标记的字节偏移，避免在编辑/逐字符退格期间（如 `* * *` 删至 `* * `）将整行吞为二级空圆点。
fn nested_empty_bullet_mask_offset(body: &str) -> Option<usize> {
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
        break;
    }

    let rest = &body[pos..];
    let indent = rest.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let after = &rest[indent..];
    let first = after.as_bytes().first().copied()?;
    if !matches!(first, b'-' | b'*') {
        return None;
    }
    let ws1 = after[1..]
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    if ws1 == 0 {
        return None;
    }
    let second_rel = 1 + ws1;
    let tail = &after[second_rel..];
    if tail.as_bytes().first().copied() != Some(first) {
        return None;
    }
    let ws2 = tail[1..]
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    if ws2 == 0 || second_rel + 1 + ws2 != after.len() {
        return None;
    }
    Some(pos + indent + second_rel)
}

/// 判断当前编辑行是否需要启用编辑行守护（待提交围栏、孤立 `$$`、空加粗 `****`、双同款空列表标记 `* * `/` - - ` 或非空行下方 Setext 候选）。
pub fn needs_editing_line_guard(prev_line: Option<&str>, current_line: &str) -> bool {
    let body = current_line.trim_end_matches(['\r', '\n']);
    if looks_like_editing_fence_or_math(prev_line, body)
        || is_empty_bold_candidate(body)
        || nested_empty_bullet_mask_offset(body).is_some()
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
    let mut pos = 0;
    for raw in source.split_inclusive('\n') {
        let body = raw.trim_end_matches(['\r', '\n']);
        lines.push((pos, body));
        pos += raw.len();
    }
    let mut candidates: Vec<FenceCandidate> = Vec::new();
    for (rel_line, &(rel_start, body)) in lines.iter().enumerate() {
        if let Some(cand) =
            parse_fence_candidate(&lines, rel_line, base_line + rel_line, rel_start, body)
        {
            candidates.push(cand);
        }
    }

    // 嵌套围栏的闭合行应由实际语法容器决定，不能从正文空行反推祖先列表。
    let mut nested_closed = Vec::new();
    if candidates.iter().any(|c| c.fence_rel.start - c.rel_start > 0) {
        let mut events = Parser::new(source).into_offset_iter();
        while let Some((event, range)) = events.next() {
            if !matches!(
                event,
                Event::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(_)))
            ) {
                continue;
            }
            let open = lines.partition_point(|&(start, _)| start <= range.start) - 1;
            let close = lines.partition_point(|&(start, _)| start < range.end) - 1;
            if open == close || range.start == lines[open].0 {
                continue;
            }
            let Ok(index) = candidates.binary_search_by_key(&open, |c| c.rel_line) else {
                continue;
            };
            let candidate = &candidates[index];
            let tail = lines[close].1;
            let mut tail_skip = strip_container_prefix(tail);
            if tail_skip == 0 {
                let lead_len = tail
                    .bytes()
                    .take_while(|&b| matches!(b, b' ' | b'\t'))
                    .count();
                let lead_cols = crate::list::indent_columns_cm(&tail[..lead_len]);
                if lead_cols > 3
                    && tail.as_bytes().get(lead_len) == Some(&b'>')
                    && has_list_container_ancestor(&lines, close, "", lead_cols)
                {
                    tail_skip = lead_len + strip_container_prefix(&tail[lead_len..]);
                }
            }
            let fence = tail[tail_skip..].trim();
            if candidate.fence_rel.start != range.start
                || fence.len() < candidate.count
                || !fence.bytes().all(|b| b == candidate.fence_char as u8)
            {
                continue;
            }
            // 若解析器把末行反引号作为正文输出，它只是代码内的字面量。
            let mut body_end = 0;
            for (event, body) in events.by_ref() {
                match event {
                    Event::Text(_) => body_end = body.end,
                    Event::End(pulldown_cmark::TagEnd::CodeBlock) => break,
                    _ => {}
                }
            }
            if body_end <= lines[close].0 {
                nested_closed.push((open, close));
            }
        }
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
        if !is_editing
            && let Ok(index) = nested_closed.binary_search_by_key(&cand.rel_line, |&(open, _)| open)
        {
            let (_, close) = nested_closed[index];
            if editing_line != Some(base_line + close) {
                closed_code_ranges.push((cand.rel_line, close));
                i = candidates.partition_point(|c| c.rel_line <= close);
                continue;
            }
        }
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
        let i = closed_code_ranges.partition_point(|&(_, close)| close < rel_line);
        closed_code_ranges.get(i).is_some_and(|&(open, _)| open <= rel_line)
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
        (!in_closed_code(rel_line) && is_math_fence_line(&lines, rel_line, body))
            .then_some(rel_line)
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
    //    编辑态下的 `* * ` / `- - ` 也掩码第二个标记，避免从 `* * *` / `- - -` 逐字符退格时整行被吞为二级空圆点。
    let mut bare_list_masks: Vec<usize> = Vec::new();
    for (rel_line, &(rel_start, body)) in lines.iter().enumerate() {
        if in_closed_code(rel_line) || setext_mask_lines.binary_search(&rel_line).is_ok() {
            continue;
        }
        if let Some(local_byte) = bare_list_marker_byte_offset(&lines, rel_line, body).or_else(|| {
            (editing_line == Some(base_line + rel_line))
                .then(|| nested_empty_bullet_mask_offset(body))
                .flatten()
        }) {
            bare_list_masks.push(rel_start + local_byte);
        }
    }

    // 6. 与无序列表标记同字符碰撞的紧连连续符号（如 `- --`、`* **`、`- ---`、`      - ---`、`> * ***`）：
    //    在送入 pulldown-cmark 的临时副本中等长替换为 `,`（2 个）或 `_`（3+ 个），
    //    对标 Typora 保留列表图标与缩进，同时严格排除 `- - -` / `* * *` 等空格分隔纯 CommonMark 分割线。
    let mut list_hr_masks: Vec<(Span, u8)> = Vec::new();
    for (rel_line, &(rel_start, body)) in lines.iter().enumerate() {
        if in_closed_code(rel_line)
            || setext_mask_lines.binary_search(&rel_line).is_ok()
            || empty_bold_mask.is_some_and(|(l, _)| l == rel_line)
        {
            continue;
        }
        if let Some((tail, fill)) = list_item_hr_mask_range(body) {
            list_hr_masks.push(((rel_start + tail.start)..(rel_start + tail.end), fill));
        }
    }

    if mask_ranges.is_empty()
        && setext_mask_lines.is_empty()
        && empty_bold_mask.is_none()
        && bare_list_masks.is_empty()
        && list_hr_masks.is_empty()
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
    for (range, fill) in list_hr_masks {
        bytes[range].fill(fill);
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
    fn spaced_thematic_breaks_are_not_masked_as_nested_bare_lists() {
        for sample in [
            "---",
            "***",
            "___",
            "- - -",
            "- - - -",
            "* * *",
            "* * * *",
            "_ _ _",
            "  - - - -",
            "-\t-\t-",
            "-  -  -  ",
            "> - - - -",
            "> > * * * *",
            "1. - - -",
            "- * * *",
        ] {
            for editing in [None, Some(0)] {
                let md = Markdown::parse_live(sample, MarkdownOptions::all(), editing);
                assert!(
                    md.blocks.iter().any(|b| b.kind == BlockKind::Rule),
                    "`{sample}` 应解析为水平分割线 (editing={editing:?})"
                );
                assert!(
                    md.styles.iter().any(|s| s.style == Style::Rule),
                    "`{sample}` 应生成 Style::Rule (editing={editing:?})"
                );
                let expected_marks = usize::from(matches!(sample, "1. - - -" | "- * * *"));
                assert_eq!(
                    md.item_marks.len(),
                    expected_marks,
                    "`{sample}` 列表标记数量不符 (editing={editing:?})"
                );
                if expected_marks == 0 {
                    assert!(
                        !md.styles.iter().any(|s| s.style == Style::Bullet),
                        "`{sample}` 不应生成圆点样式 (editing={editing:?})"
                    );
                }
            }
        }

        // 反向边界：不足 3 个的 `- -` / `* *` 与混合符号 `- * -` 仍保持裸列表守护。
        for (sample, expected_marks) in [("- -", 1), ("* *", 1), ("- * -", 2)] {
            let md = Markdown::parse_live(sample, MarkdownOptions::all(), Some(0));
            assert!(
                !md.blocks.iter().any(|b| b.kind == BlockKind::Rule),
                "`{sample}` 不应解析为水平分割线"
            );
            assert_eq!(
                md.item_marks.len(),
                expected_marks,
                "`{sample}` 列表标记数量不符"
            );
        }

        // 4 空格缩进仍按代码块处理，不视为水平分割线。
        let indented = Markdown::parse_live("    - - - -", MarkdownOptions::all(), None);
        assert!(!indented.blocks.iter().any(|b| b.kind == BlockKind::Rule));
        assert!(indented.blocks.iter().any(|b| b.kind == BlockKind::Code));

        // 确认 HTML 导出也统一输出 <hr />，且 `+ + +` 保持 CommonMark 语义（不误判为分割线）。
        let html = crate::markdown_to_html("- - - -\n\n* * * *", MarkdownOptions::all());
        assert_eq!(html.matches("<hr />").count(), 2, "html={html:?}");
        let plus_md = Markdown::parse_live("+ + +", MarkdownOptions::all(), None);
        assert!(!plus_md.blocks.iter().any(|b| b.kind == BlockKind::Rule));
    }

    #[test]
    fn deleting_spaced_rule_character_by_character_never_swallows_nested_empty_bullet() {
        for (rule_line, ch) in [("* * * *", '*'), ("- - - -", '-')] {
            let mut text = rule_line.to_owned();
            while !text.is_empty() {
                let guard = needs_editing_line_guard(None, &text).then_some(0);
                let md = Markdown::parse_live(&text, MarkdownOptions::all(), guard);
                let expected_markers = usize::from((2..=4).contains(&text.len()));
                if text.len() >= 5 {
                    assert!(
                        md.blocks.iter().any(|b| b.kind == BlockKind::Rule),
                        "`{text}` 应保持水平分割线"
                    );
                } else {
                    assert_eq!(
                        md.item_marks.len(),
                        expected_markers,
                        "`{text}` 编辑退格期间不应被吞为二级空列表"
                    );
                    if text.len() >= 3 {
                        let visible_mark = md.item_marks[0].marker.clone();
                        assert!(
                            text[visible_mark.end..].contains(ch),
                            "`{text}` 的第二个 `{ch}` 必须保持可见正文"
                        );
                    }
                }
                text.pop();
            }
        }

        // 带正文的嵌套列表不受影响。
        let nested_with_text = Markdown::parse_live("* * item", MarkdownOptions::all(), Some(0));
        assert_eq!(nested_with_text.item_marks.len(), 2);
        let settled = Markdown::parse_live("* * ", MarkdownOptions::all(), None);
        assert_eq!(settled.item_marks.len(), 2);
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

    #[test]
    fn list_inline_and_nested_continuation_fences_and_math_are_guarded_without_hijacking_indented_code() {
        // 1. 空列表项同行围栏（`- ```rust` / `1. ```py` / `> - ``` `）识别为 pending_fence 且保留列表项标记。
        for (doc, edit_line, expect_marks) in [
            ("- ```rust", Some(0), 1),
            ("1. ```py", Some(0), 1),
            ("- a\n  - ```ts", Some(1), 2),
            ("> - ```go", Some(0), 1),
        ] {
            let md = Markdown::parse_live(doc, MarkdownOptions::all(), edit_line);
            assert_eq!(md.pending_fences.len(), 1, "doc={doc:?}");
            assert_eq!(md.item_marks.len(), expect_marks, "doc={doc:?}");
            assert!(md.code_blocks.is_empty(), "未闭合同行围栏不应生成代码块: {doc:?}");
        }

        // 2. 任意层级列表缩进续行（L1~L3、Tab、空项下首空续行）识别为 pending_fence 且不吞并下文。
        for (doc, edit_line) in [
            ("- \n  ```rust\n- next", Some(1)),
            ("- a\n  - b\n    ```py\n- next", Some(2)),
            ("- a\n  - b\n    - c\n      ···ts\n- next", Some(3)),
            ("- a\n\t```rs\n- next", Some(1)),
        ] {
            let md = Markdown::parse_live(doc, MarkdownOptions::all(), edit_line);
            assert_eq!(md.pending_fences.len(), 1, "doc={doc:?}");
            assert!(md.code_blocks.is_empty(), "未闭合续行围栏不应吞并下文: {doc:?}");
        }

        // 3. 已闭合的列表同行空代码块可被正确识别为单行空块。
        let closed_inline = "- ```rust\n  \n  ```";
        let md_closed = Markdown::parse_live(closed_inline, MarkdownOptions::all(), None);
        assert_eq!(md_closed.code_blocks.len(), 1);
        let block = &md_closed.code_blocks[0];
        assert!(md_closed.is_single_empty_code_body(block, &closed_inline[block.content.clone()]));
        assert_eq!(md_closed.item_marks.len(), 1);

        // 4. 顶层 4 空格缩进代码块绝不被误判为围栏候选。
        let top_indented = "普通段落\n\n    ```rust";
        let md_top = Markdown::parse_live(top_indented, MarkdownOptions::all(), Some(2));
        assert!(md_top.pending_fences.is_empty());
        assert_eq!(md_top.code_blocks.len(), 1);
        assert!(!md_top.code_blocks[0].fenced);

        // 5. L2+ 列表同行/缩进数学块 `$$` 同样触发编辑守护。
        assert!(needs_editing_line_guard(Some("- a"), "- $$"));
        assert!(needs_editing_line_guard(Some("  - b"), "    $$"));
    }

    #[test]
    fn nested_fence_stays_closed_after_bare_blank_body_lines() {
        let text = "- a\n  - b\n    ```rust\n    foo\n\n\n    ```";
        let md = Markdown::parse(text);
        assert!(md.pending_fences.is_empty());
        assert_eq!(md.code_blocks.len(), 1);
        assert_eq!(md.code_blocks[0].language.as_deref(), Some("rust"));
        assert!(md.code_blocks[0].close_line.is_some());
    }

    #[test]
    fn loose_list_nested_empty_and_bare_markers_respect_ancestor_chain() {
        // 1. 宽松列表 2 空格续段后紧跟空 4 空格子项：跨单空行回溯有效祖先链，注入占位并生成二级 ItemMark。
        let empty_sub = "- 宽松项\n\n  续段\n    - ";
        let md_empty = Markdown::parse_live(empty_sub, MarkdownOptions::all(), Some(3));
        let ls = empty_sub.rfind('\n').unwrap() + 1;
        assert_eq!(md_empty.item_marks.len(), 2);
        assert_eq!(md_empty.item_depth_on_line(ls, &empty_sub[ls..]), 2);
        assert_eq!(&empty_sub[md_empty.item_marks[1].marker.clone()], "- ");

        // 2. 宽松列表 2 空格续段后的 4 空格裸 `-`（无尾随空格）：不触发二级列表项或圆点。
        let bare_sub = "- 宽松项\n\n  续段\n\n    -";
        let md_bare = Markdown::parse_live(bare_sub, MarkdownOptions::all(), Some(4));
        let bare_ls = bare_sub.rfind('\n').unwrap() + 1;
        assert_eq!(md_bare.item_marks.len(), 1);
        assert_eq!(md_bare.item_depth_on_line(bare_ls, &bare_sub[bare_ls..]), 1);
        assert!(md_bare.code_blocks.is_empty());

        // 3. 顶层 4 空格 `    -` 与 `- ` 下 6 空格 `      -` 不归属有效列表祖先链，保持缩进代码块。
        let top_code = "段落\n\n    -";
        let md_top_code = Markdown::parse_live(top_code, MarkdownOptions::all(), None);
        assert_eq!(md_top_code.code_blocks.len(), 1);
        assert!(md_top_code.item_marks.is_empty());

        let six_code = "- 宽松项\n\n  续段\n\n      -";
        let md_six_code = Markdown::parse_live(six_code, MarkdownOptions::all(), None);
        assert_eq!(md_six_code.code_blocks.len(), 1);
        assert_eq!(md_six_code.item_marks.len(), 1);
    }

    #[test]
    fn list_item_colliding_hr_preserves_bullet_and_depth_while_excluding_spaced_rules() {
        // 1. 4 层嵌套列表内的 `      - ---` 保留第 4 级深度、ItemMark、Bullet 与 Rule，且不改写源码。
        let deep = "- 第 1 级\n  - 第 2 级\n    - 第 3 级\n      - 第 4 级\n      - ---";
        let md_deep = Markdown::parse_live(deep, MarkdownOptions::all(), None);
        let ls = deep.rfind('\n').unwrap() + 1;
        assert_eq!(md_deep.item_depth_on_line(ls, &deep[ls..]), 4);
        assert!(md_deep.item_mark_on_line(ls, &deep[ls..]).is_some());
        assert!(
            md_deep
                .styles
                .iter()
                .any(|s| s.style == Style::Bullet && s.range.start >= ls)
        );
        assert!(
            md_deep
                .styles
                .iter()
                .any(|s| s.style == Style::Rule && s.range.start >= ls)
        );
        assert!(
            md_deep
                .blocks
                .iter()
                .any(|b| b.kind == BlockKind::Rule && b.range.start >= ls)
        );

        // 2. 顶层与引用内的同字符碰撞分割线（`- ---` / `- ----` / `* ***` / `> - ---` / `> > * ***`）。
        for doc in ["- ---", "- ----", "* ***", "> - ---", "> > * ***"] {
            let md = Markdown::parse_live(doc, MarkdownOptions::all(), None);
            assert!(
                md.item_mark_on_line(0, doc).is_some(),
                "`{doc}` 应保留 ItemMark"
            );
            assert_eq!(md.item_depth_on_line(0, doc), 1, "`{doc}` 应保留列表深度 1");
            assert!(
                md.styles.iter().any(|s| s.style == Style::Bullet),
                "`{doc}` 应保留 Style::Bullet"
            );
            assert!(
                md.styles.iter().any(|s| s.style == Style::Rule),
                "`{doc}` 应生成 Style::Rule"
            );
            assert!(
                md.empty_pairs.is_empty(),
                "`{doc}` 不应误报 empty_pairs"
            );
        }

        // 3. 负例：空格分隔纯 CommonMark 分割线（`- - -` / `* * *` / `- - - -` / `* * * *`）不触发列表项。
        for doc in ["- - -", "* * *", "- - - -", "* * * *"] {
            let md = Markdown::parse_live(doc, MarkdownOptions::all(), None);
            assert!(
                md.item_mark_on_line(0, doc).is_none(),
                "`{doc}` 应保持纯分割线（无 ItemMark）"
            );
            assert_eq!(md.item_depth_on_line(0, doc), 0);
            assert!(md.blocks.iter().any(|b| b.kind == BlockKind::Rule));
        }

        // 4. 负例：`-     ---`（5 空格）不被改写为列表项，遵循 CommonMark §4.1 保持纯分割线；
        //    顶层 4 空格 `    - ---` 保持缩进代码块。
        let wide_space = "-     ---";
        let md_wide = Markdown::parse_live(wide_space, MarkdownOptions::all(), None);
        assert!(md_wide.item_mark_on_line(0, wide_space).is_none());
        assert_eq!(md_wide.item_depth_on_line(0, wide_space), 0);
        assert!(md_wide.blocks.iter().any(|b| b.kind == BlockKind::Rule));

        let indented_code = "段落\n\n    - ---";
        let md_code = Markdown::parse_live(indented_code, MarkdownOptions::all(), None);
        assert_eq!(md_code.code_blocks.len(), 1);
        assert!(!md_code.blocks.iter().any(|b| b.kind == BlockKind::Rule));

        // 5. `* ****` 编辑态保留空加粗占位，非编辑态变为带列表标记的分割线。
        let star_four = "* ****";
        let md_edit = Markdown::parse_live(star_four, MarkdownOptions::all(), Some(0));
        assert!(!md_edit.blocks.iter().any(|b| b.kind == BlockKind::Rule));
        assert!(md_edit.empty_pairs.contains(&(2..6)));

        let md_done = Markdown::parse_live(star_four, MarkdownOptions::all(), None);
        assert!(md_done.item_mark_on_line(0, star_four).is_some());
        assert!(md_done.blocks.iter().any(|b| b.kind == BlockKind::Rule));
        assert!(md_done.styles.iter().any(|s| s.style == Style::Rule));
        assert!(md_done.empty_pairs.is_empty());
    }

    #[test]
    fn typing_double_dash_or_star_char_by_char_across_all_contexts() {
        // 模拟编辑器 `compute_editing_guard_line` + `Markdown::parse_live` 逐字输入校验。
        let parse_typing = |doc: &str| -> Markdown {
            let last_start = doc.rfind('\n').map_or(0, |i| i + 1);
            let cur_line = &doc[last_start..];
            let prev_line = last_start.checked_sub(1).map(|nl| {
                let before = &doc[..nl];
                let p_start = before.rfind('\n').map_or(0, |i| i + 1);
                &before[p_start..]
            });
            let line_idx = doc.bytes().filter(|&b| b == b'\n').count();
            let guard = needs_editing_line_guard(prev_line, cur_line).then_some(line_idx);
            Markdown::parse_live(doc, MarkdownOptions::all(), guard)
        };
        let assert_plain_no_rule_or_heading = |prefix: &str, doc: &str| {
            let md = parse_typing(doc);
            let allow_atx = prefix.starts_with('#');
            assert!(
                md.setext_lines.is_empty()
                    && md.headings.iter().all(|h| allow_atx && h.underline.is_none()),
                "`{doc:?}` 编辑态不应变成 Setext/Heading: headings={:?}",
                md.headings
            );
            assert!(
                !md.blocks.iter().any(|b| b.kind == BlockKind::Rule)
                    && !md.styles.iter().any(|s| s.style == Style::Rule),
                "`{doc:?}` 编辑态不应变成水平分割线: blocks={:?}",
                md.blocks
            );
            assert!(
                md.replacements.is_empty(),
                "`{doc:?}` 不应产生 smart dash 替换: {:?}",
                md.replacements
            );
        };

        // 1. 顶层、段落后、标题后、引用内、Alert 内、嵌套引用内、列表续行内、任务列表内、CRLF 下逐字输入 `-` / `--` / `-- ` / `  --` / `=` / `==`。
        for prefix in [
            "",
            "文字\n",
            "文字\r\n",
            "# 标题\n",
            "> 文字\n> ",
            "> [!NOTE] 提示\n> ",
            "> > 文字\n> > ",
            "- 项\n  ",
            "- 项\n\n  ",
            "1. 项\n   ",
            "- [ ] 项\n  ",
            "文字\n  ",
            "文字\r\n  ",
        ] {
            for typed in ["-", "--", "-- ", "  -", "  --", "=", "=="] {
                if typed.starts_with(' ')
                    && (prefix.ends_with(' ') || prefix.is_empty())
                {
                    continue;
                }
                let doc = format!("{prefix}{typed}");
                assert_plain_no_rule_or_heading(prefix, &doc);
            }
        }

        // 2. 无序列表内逐字输入 `-` / `--` / `-- ` / `  --` / `=` / `==`（含顶层、兄弟后、4 级嵌套、引用内、Tab/双空格）：
        //    始终保留列表图标与对应深度，绝不早产为裸 `<hr />` 或丢失圆点。
        for (prefix, expected_depth) in [
            ("- ", 1usize),
            ("- 项\n- ", 1),
            ("- 1\n  - 2\n    - 3\n      - 4\n      - ", 4),
            ("> - ", 1),
            ("> - 项\n> - ", 1),
            ("> > - ", 1),
            ("-\t", 1),
            ("-  ", 1),
            ("文字\n- ", 1),
            ("1. 项\n   - ", 2),
        ] {
            for typed in ["-", "--", "-- ", "  --", "=", "=="] {
                let doc = format!("{prefix}{typed}");
                let md = parse_typing(&doc);
                let ls = doc.rfind('\n').map_or(0, |i| i + 1);
                assert!(
                    md.headings.is_empty() && md.setext_lines.is_empty(),
                    "`{doc:?}` 不应触发标题"
                );
                assert!(
                    !md.blocks.iter().any(|b| b.kind == BlockKind::Rule)
                        && !md.styles.iter().any(|s| s.style == Style::Rule),
                    "`{doc:?}` 不应早产为分割线"
                );
                assert_eq!(
                    md.item_depth_on_line(ls, &doc[ls..]),
                    expected_depth,
                    "`{doc:?}` 应保留列表深度 {expected_depth}"
                );
                assert!(
                    md.item_mark_on_line(ls, &doc[ls..]).is_some(),
                    "`{doc:?}` 应保留 ItemMark"
                );
                assert!(
                    md.styles
                        .iter()
                        .any(|s| s.style == Style::Bullet && s.range.start >= ls),
                    "`{doc:?}` 应保留 Style::Bullet"
                );
                assert!(md.replacements.is_empty(), "`{doc:?}` 不应产生替换");
            }
        }

        // 3. `* ` 列表内逐字输入 `*` / `**` / `** `：同样保留列表图标与深度，绝不变成 `<hr />`。
        for (prefix, expected_depth) in [("* ", 1usize), ("> * ", 1), ("- a\n  * ", 2)] {
            for typed in ["*", "**", "** "] {
                let doc = format!("{prefix}{typed}");
                let md = parse_typing(&doc);
                let ls = doc.rfind('\n').map_or(0, |i| i + 1);
                assert!(
                    !md.blocks.iter().any(|b| b.kind == BlockKind::Rule),
                    "`{doc:?}` 不应早产为分割线"
                );
                assert_eq!(md.item_depth_on_line(ls, &doc[ls..]), expected_depth);
                assert!(md.item_mark_on_line(ls, &doc[ls..]).is_some());
            }
        }

        // 4. `+ ` / `1. ` / `- [ ] ` 列表内输入 `--` 与行内 `文字--` / `文字--结尾` 同样无异常解析或替换。
        for doc in [
            "+ --",
            "1. --",
            "- [ ] --",
            "文字-",
            "文字--",
            "文字---",
            "文字--结尾",
            "- --",
            "* **",
        ] {
            let md = Markdown::parse_live(doc, MarkdownOptions::all(), None);
            assert!(
                !md.blocks.iter().any(|b| b.kind == BlockKind::Rule),
                "`{doc:?}` 离开编辑行后也不应误解析为分割线"
            );
            assert!(md.headings.is_empty(), "`{doc:?}` 不应误解析为标题");
            assert!(md.replacements.is_empty(), "`{doc:?}` 不应产生替换");
        }
        for doc in ["- --", "* **", "      - --"] {
            if doc.starts_with(' ') {
                let deep = format!("- 1\n  - 2\n    - 3\n      - 4\n{doc}");
                let md = Markdown::parse_live(&deep, MarkdownOptions::all(), None);
                let ls = deep.rfind('\n').unwrap() + 1;
                assert_eq!(md.item_depth_on_line(ls, &deep[ls..]), 4);
                assert!(md.item_mark_on_line(ls, &deep[ls..]).is_some());
                assert!(!md.blocks.iter().any(|b| b.kind == BlockKind::Rule));
            } else {
                let md = Markdown::parse_live(doc, MarkdownOptions::all(), None);
                assert_eq!(md.item_depth_on_line(0, doc), 1);
                assert!(md.item_mark_on_line(0, doc).is_some());
                assert!(!md.blocks.iter().any(|b| b.kind == BlockKind::Rule));
            }
        }

        // 5. 列表内输入第 3 个 `-`（`- ---`）后立即保留列表图标并识别为列表内 Rule（不丢失圆点）。
        for (doc, expected_depth) in [
            ("- ---", 1usize),
            ("- 1\n  - 2\n    - 3\n      - 4\n      - ---", 4),
            ("* ***", 1),
            ("> - ---", 1),
        ] {
            let md = parse_typing(doc);
            let ls = doc.rfind('\n').map_or(0, |i| i + 1);
            assert_eq!(md.item_depth_on_line(ls, &doc[ls..]), expected_depth);
            assert!(md.item_mark_on_line(ls, &doc[ls..]).is_some());
            assert!(md.blocks.iter().any(|b| b.kind == BlockKind::Rule));
        }

        // 6. 顶层/引用内非空行下方离开编辑行后，`文字\n--` 仍遵循 CommonMark/Typora 解析为 Setext H2。
        let settled_setext = Markdown::parse_live("文字\n--", MarkdownOptions::all(), None);
        assert_eq!(settled_setext.headings.len(), 1);
        assert_eq!(settled_setext.headings[0].level, 2);
    }
}
