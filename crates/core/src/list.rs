//! 列表与引用的行首结构，以及回车续写、编号重排、缩进调整这类纯文本规则。
//!
//! 这些规则只依赖一行源文，与渲染和窗口无关，因此放在 core 里单测。
//! 桌面层只负责把结果落成一次编辑（`replace_with_selection`），不重复实现语法判断。

use std::collections::BTreeMap;
use std::ops::Range;

use crate::document::Selection;
use crate::markdown::{OrderedListStyle, UnorderedListStyle};

type Span = Range<usize>;

/// 默认缩进大小（严格对齐 Typora 1.14.9 `indentSize`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IndentSize {
    Auto,
    #[default]
    Spaces2,
    Spaces3,
    Spaces4,
    Spaces5,
    Tab,
}

impl IndentSize {
    /// 返回用于标记对齐与缩进计算的有效列宽。
    pub const fn effective_width(self) -> usize {
        match self {
            Self::Auto | Self::Spaces2 | Self::Tab => 2,
            Self::Spaces3 => 3,
            Self::Spaces4 => 4,
            Self::Spaces5 => 5,
        }
    }

    /// 是否使用制表符缩进。
    pub const fn is_tab(self) -> bool {
        matches!(self, Self::Tab)
    }
}

/// 缩进与对齐选项（对齐 Typora `indentSize` + `prettyIndent`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndentOptions {
    pub size: IndentSize,
    pub pretty: bool,
}

/// 生成引用前缀（对齐 Typora `frame.js`：`pretty` 开启且非 `Tab` 时 `>` 后补 `clamp(n - 1, 1, 4)` 空格）。
pub fn format_quote_prefix(opts: IndentOptions) -> String {
    let spaces = if opts.pretty && !opts.size.is_tab() {
        opts.size.effective_width().saturating_sub(1).clamp(1, 4)
    } else {
        1
    };
    format!(">{}", " ".repeat(spaces))
}

/// 生成无序列表前缀（默认 `-`）。
pub fn format_ul_prefix(opts: IndentOptions) -> String {
    format_ul_prefix_with(UnorderedListStyle::Dash, opts)
}

/// 按指定无序列表标记样式（`-` / `+` / `*`）生成前缀（对齐 Typora `frame.js`）。
pub fn format_ul_prefix_with(style: UnorderedListStyle, opts: IndentOptions) -> String {
    let spaces = if opts.pretty && !opts.size.is_tab() {
        opts.size.effective_width().saturating_sub(1).clamp(1, 4)
    } else {
        1
    };
    format!("{}{}", style.as_char(), " ".repeat(spaces))
}

/// 生成有序列表前缀（对齐 Typora `frame.js`：`pretty` 开启且非 `Tab` 时标记后补 `clamp(n - 2, 1, 4)` 空格）。
pub fn format_ol_prefix(num: u64, delimiter: char, opts: IndentOptions) -> String {
    let spaces = if opts.pretty && !opts.size.is_tab() {
        opts.size.effective_width().saturating_sub(2).clamp(1, 4)
    } else {
        1
    };
    format!("{num}{delimiter}{}", " ".repeat(spaces))
}

/// 生成任务列表前缀（默认 `-`）。
pub fn format_task_prefix(checked: bool, opts: IndentOptions) -> String {
    format_task_prefix_with(checked, UnorderedListStyle::Dash, opts)
}

/// 按指定无序列表标记样式生成任务列表前缀。
pub fn format_task_prefix_with(
    checked: bool,
    style: UnorderedListStyle,
    opts: IndentOptions,
) -> String {
    format!(
        "{}[{}] ",
        format_ul_prefix_with(style, opts),
        if checked { 'x' } else { ' ' }
    )
}

/// 缩进设置等宽实时预览文案（逐字复刻本地 Typora 1.14.9 `Preferences.js` 的 9 组样例）。
pub fn indent_preview_text(size: IndentSize, pretty: bool) -> &'static str {
    if size.is_tab() {
        return "> Quote\n- List item\n\t1. sub-bullet\n\t\tline2";
    }
    let idx = size.effective_width().clamp(2, 5) - 2;
    const NORMAL: [&str; 4] = [
        "> Quote\n- List item\n  1. sub-bullet\n     line2",
        "> Quote\n- List item\n   1. sub-bullet\n      line2",
        "> Quote\n- List item\n    1. sub-bullet\n        line2",
        "> Quote\n- List item\n     1. sub-bullet\n          line2",
    ];
    const PRETTY: [&str; 4] = [
        "> Quote\n- List item\n  1. sub-bullet\n     line2",
        ">  Quote\n-  List item\n   1. sub-bullet\n      line2",
        ">   Quote\n-   List item\n    1.  sub-bullet\n        line2",
        ">    Quote\n-    List item\n     1.   sub-bullet\n          line2",
    ];
    if pretty { PRETTY[idx] } else { NORMAL[idx] }
}

/// 一行开头的引用/缩进/列表标记结构。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinePrefix {
    /// `> ` 序列（可多级），已包含每级后的空白。
    pub quote: String,
    /// 列表标记前的缩进空白。
    pub indent: String,
    /// `- ` / `* ` / `+ ` / `1. ` / `1) `，含尾随空白；纯引用行为空串。
    pub marker: String,
    pub ordered: bool,
    pub number: Option<u64>,
    pub delimiter: char,
    /// 正文起点（相对行首的字节偏移）。
    pub content: usize,
    /// 标记之后是否还有非空白内容。
    pub has_content: bool,
}

/// 回车后的行为。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Continuation {
    /// 继续同一层级：插入换行后接该前缀。
    Prefix(String),
    /// 空项回车：整行替换成该前缀，即退出列表但保留引用。
    Exit(String),
}

/// 解析行首的引用与列表标记。普通段落返回 `None`。
pub fn parse_prefix(line: &str) -> Option<LinePrefix> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut quote = String::new();
    loop {
        let start = i;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'>' {
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            quote.push_str(&line[start..i]);
            continue;
        }
        // 不是引用行：这段空白属于列表缩进，退回到空白起点。
        i = start;
        break;
    }

    let indent_start = i;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let indent = line[indent_start..i].to_owned();

    let marker_start = i;
    let mut ordered = false;
    let mut number = None;
    let mut delimiter = '.';
    if i < bytes.len() {
        let bullet = matches!(bytes[i], b'-' | b'*' | b'+')
            && bytes
                .get(i + 1)
                .is_some_and(|b| matches!(b, b' ' | b'\t'));
        if bullet {
            i += 1;
            if bytes[i] == b'\t' {
                i += 1;
            } else {
                let spaces = bytes[i..].iter().take(4).take_while(|&&b| b == b' ').count();
                i += spaces;
            }
        } else if bytes[i].is_ascii_digit() {
            let digits = bytes[i..].iter().take_while(|b| b.is_ascii_digit()).count();
            let delimiter_at = bytes.get(i + digits).copied();
            let trailing = bytes
                .get(i + digits + 1)
                .is_some_and(|b| matches!(b, b' ' | b'\t'));
            if let Some(ch @ (b'.' | b')')) = delimiter_at
                && trailing
            {
                number = line[i..i + digits].parse().ok();
                ordered = true;
                delimiter = ch as char;
                i += digits + 1;
                if bytes[i] == b'\t' {
                    i += 1;
                } else {
                    let spaces = bytes[i..].iter().take(4).take_while(|&&b| b == b' ').count();
                    i += spaces;
                }
            }
        }
    }
    let marker = line[marker_start..i].to_owned();
    if quote.is_empty() && marker.is_empty() {
        return None;
    }
    let has_content = !line[i..].trim().is_empty();
    Some(LinePrefix {
        quote,
        indent,
        marker,
        ordered,
        number,
        delimiter,
        content: i,
        has_content,
    })
}

/// 回车后应插入的前缀（使用默认 2 空格非对齐选项）。
pub fn continuation(line: &str) -> Option<Continuation> {
    continuation_with(line, IndentOptions::default())
}

/// 按给定缩进选项计算回车后应插入的列表/引用前缀（有序列表默认递增编号）。
pub fn continuation_with(line: &str, opts: IndentOptions) -> Option<Continuation> {
    continuation_with_style(line, opts, OrderedListStyle::Increment)
}

/// 按给定缩进选项与有序列表编号策略计算回车后应插入的列表/引用前缀。
pub fn continuation_with_style(
    line: &str,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
) -> Option<Continuation> {
    let prefix = parse_prefix(line)?;
    if !prefix.has_content {
        return Some(Continuation::Exit(prefix.quote));
    }
    let marker = if prefix.ordered {
        let next_num = match ol_style {
            OrderedListStyle::Increment => prefix.number.unwrap_or(1).saturating_add(1),
            OrderedListStyle::FixedOne => 1,
        };
        if opts.pretty && !opts.size.is_tab() {
            format_ol_prefix(next_num, prefix.delimiter, opts)
        } else {
            let pad = prefix
                .marker
                .len()
                .saturating_sub(prefix.marker.trim_end().len())
                .max(1);
            format!("{next_num}{}{}", prefix.delimiter, " ".repeat(pad))
        }
    } else {
        prefix.marker.clone()
    };
    Some(Continuation::Prefix(format!(
        "{}{}{}",
        prefix.quote, prefix.indent, marker
    )))
}

/// 列表缩进步长：等于该行标记的显示宽度（`- ` 为 2，`1. ` 为 3）。
pub fn indent_step(line: &str) -> usize {
    parse_prefix(line)
        .filter(|prefix| !prefix.marker.is_empty())
        .map_or(2, |prefix| prefix.marker.len().max(2))
}

/// 按给定缩进选项计算当前行反缩进时应移除的空格步长。
pub fn indent_step_with(line: &str, opts: IndentOptions) -> usize {
    match opts.size {
        IndentSize::Auto => indent_step(line),
        IndentSize::Tab => 2,
        _ => opts.size.effective_width(),
    }
}

/// Tab：在引用前缀之后插入缩进，返回插入位置与文本。
pub fn indent_line(line: &str, line_start: usize, step: usize) -> Option<(usize, String)> {
    let prefix = parse_prefix(line)?;
    if prefix.marker.is_empty() {
        return None;
    }
    Some((line_start + prefix.quote.len(), " ".repeat(step)))
}

/// Tab：按给定缩进选项在引用前缀之后插入制表符或空格缩进。
pub fn indent_line_with(
    line: &str,
    line_start: usize,
    opts: IndentOptions,
) -> Option<(usize, String)> {
    let prefix = parse_prefix(line)?;
    if prefix.marker.is_empty() {
        return None;
    }
    let inserted = if opts.size.is_tab() {
        "\t".to_owned()
    } else {
        let width = match opts.size {
            IndentSize::Auto => indent_step(line),
            _ => opts.size.effective_width(),
        };
        " ".repeat(width)
    };
    Some((line_start + prefix.quote.len(), inserted))
}

pub(crate) fn trim_indent_step(indent: &str, step: usize) -> usize {
    if indent.starts_with('\t') {
        1
    } else {
        indent
            .bytes()
            .take(step)
            .take_while(|b| *b == b' ')
            .count()
    }
}

/// Shift+Tab：删除引用前缀之后最多 `step` 个前导空白，返回删除起点与长度。
pub fn dedent_line(line: &str, line_start: usize, step: usize) -> Option<(usize, usize)> {
    let prefix = parse_prefix(line)?;
    if prefix.marker.is_empty() {
        return None;
    }
    let removed = trim_indent_step(&prefix.indent, step);
    (removed > 0).then_some((line_start + prefix.quote.len(), removed))
}

/// Shift+Tab：按给定缩进选项移除引用前缀之后的缩进（制表符删 1 字节，空格按步长移除）。
pub fn dedent_line_with(
    line: &str,
    line_start: usize,
    opts: IndentOptions,
) -> Option<(usize, usize)> {
    dedent_line(line, line_start, indent_step_with(line, opts))
}

fn line_index_at(text: &str, at: usize) -> usize {
    text[..at.min(text.len())].bytes().filter(|b| *b == b'\n').count()
}

fn line_bounds(text: &str, line: usize) -> Span {
    let mut start = 0;
    for _ in 0..line {
        match text[start..].find('\n') {
            Some(index) => start += index + 1,
            None => return text.len()..text.len(),
        }
    }
    let end = text[start..]
        .find('\n')
        .map_or(text.len(), |index| start + index);
    start..end
}

fn renumber_span(
    text: &str,
    first_line: usize,
    last_line: usize,
    first: &LinePrefix,
    start_number: u64,
) -> Option<(Span, String)> {
    let first_indent_cols = indent_columns_cm(&first.indent);
    let same = |prefix: &LinePrefix| {
        prefix.ordered
            && prefix.quote == first.quote
            && indent_columns_cm(&prefix.indent) == first_indent_cols
            && prefix.delimiter == first.delimiter
    };
    let start = line_bounds(text, first_line).start;
    let end = line_bounds(text, last_line).end;
    let newline = if text[end..].starts_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut rebuilt = String::with_capacity(end - start + 16);
    let mut number = Some(start_number);
    let mut changed = false;
    let mut active_subtree_pad = 0usize;

    // 预计算各行边界，便于在编号进位变宽时前瞻当前项子树以补齐子项缩进。
    let line_slices: Vec<&str> = (first_line..=last_line)
        .map(|i| &text[line_bounds(text, i)])
        .collect();

    for (rel_idx, &line_text) in line_slices.iter().enumerate() {
        if rel_idx > 0 {
            rebuilt.push_str(newline);
        }
        let body_no_cr = line_text.trim_end_matches('\r');
        let Some(prefix) = parse_prefix(body_no_cr).filter(|prefix| same(prefix)) else {
            // 嵌套项与续行：若父项因编号进位（如 9. → 10.）变宽，同步补齐所需空格以保持嵌套归属。
            if active_subtree_pad > 0 && !body_no_cr.trim().is_empty() {
                let q_len = first.quote.len();
                if line_text.starts_with(&first.quote) {
                    rebuilt.push_str(&line_text[..q_len]);
                    for _ in 0..active_subtree_pad {
                        rebuilt.push(' ');
                    }
                    rebuilt.push_str(&line_text[q_len..]);
                    changed = true;
                    continue;
                }
            }
            rebuilt.push_str(line_text);
            continue;
        };
        active_subtree_pad = 0;
        let digits_start = prefix.quote.len() + prefix.indent.len();
        // 标记去掉尾随空白后是「数字 + 分隔符」，只替换数字部分。
        let digits = prefix.marker.trim_end().len().saturating_sub(1);
        let current = prefix.number.unwrap_or(1);
        let Some(value) = number else {
            rebuilt.push_str(line_text);
            continue;
        };
        if current != value {
            changed = true;
        }
        let val_str = value.to_string();
        rebuilt.push_str(&line_text[..digits_start]);
        rebuilt.push_str(&val_str);
        rebuilt.push_str(&line_text[digits_start + digits..]);

        // 检查编号数字位数增长是否导致父项正文列右移，若是则按差值补齐子树最小缩进。
        if val_str.len() > digits {
            let new_marker = format!("{}{}", val_str, &prefix.marker[digits..]);
            let new_content_col = indent_columns_cm_from(first_indent_cols, &new_marker);
            let mut min_child_cols: Option<usize> = None;
            for &child_raw in &line_slices[rel_idx + 1..] {
                let child_no_cr = child_raw.trim_end_matches('\r');
                if child_no_cr.trim().is_empty() {
                    continue;
                }
                if let Some(cp) = parse_prefix(child_no_cr) {
                    if same(&cp) {
                        break;
                    }
                    if cp.quote != first.quote {
                        break;
                    }
                    let c_cols = indent_columns_cm(&cp.indent);
                    if c_cols <= first_indent_cols {
                        break;
                    }
                    min_child_cols = Some(min_child_cols.map_or(c_cols, |m| m.min(c_cols)));
                } else if first.quote.is_empty() {
                    let ws_len = child_no_cr
                        .bytes()
                        .take_while(|b| matches!(b, b' ' | b'\t'))
                        .count();
                    let c_cols = indent_columns_cm(&child_no_cr[..ws_len]);
                    if c_cols <= first_indent_cols {
                        break;
                    }
                    min_child_cols = Some(min_child_cols.map_or(c_cols, |m| m.min(c_cols)));
                } else {
                    break;
                }
            }
            if let Some(min_cols) = min_child_cols
                && min_cols < new_content_col
            {
                active_subtree_pad = new_content_col - min_cols;
            }
        }
        number = Some(value.saturating_add(1));
    }
    changed.then_some((start..end, rebuilt))
}

fn is_renumber_subtree_line(line_text: &str, first: &LinePrefix, first_indent_cols: usize) -> bool {
    if line_text.trim().is_empty() {
        return false;
    }
    if let Some(prefix) = parse_prefix(line_text) {
        prefix.quote == first.quote && indent_columns_cm(&prefix.indent) > first_indent_cols
    } else if first.quote.is_empty() {
        let ws_len = line_text
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        indent_columns_cm(&line_text[..ws_len]) > first_indent_cols
    } else {
        false
    }
}

/// 从 `line_end` 之后的下一行起重排同级有序列表，首项编号为 `start_number`。
pub fn renumber_following(
    text: &str,
    line_end: usize,
    first: &LinePrefix,
    start_number: u64,
) -> Option<(Span, String)> {
    if !first.ordered {
        return None;
    }
    let next_line = line_index_at(text, line_end) + 1;
    let total = text.bytes().filter(|b| *b == b'\n').count() + 1;
    if next_line >= total {
        return None;
    }
    let first_indent_cols = indent_columns_cm(&first.indent);
    let same = |prefix: &LinePrefix| {
        prefix.ordered
            && prefix.quote == first.quote
            && indent_columns_cm(&prefix.indent) == first_indent_cols
            && prefix.delimiter == first.delimiter
    };
    let head_bounds = line_bounds(text, next_line);
    let head_str = text[head_bounds].trim_end_matches('\r');
    let head_ok = parse_prefix(head_str).is_some_and(|p| same(&p))
        || is_renumber_subtree_line(head_str, first, first_indent_cols);
    if !head_ok {
        return None;
    }
    let mut last_line = next_line;
    while last_line + 1 < total {
        let bounds = line_bounds(text, last_line + 1);
        let next_str = text[bounds].trim_end_matches('\r');
        if parse_prefix(next_str).is_some_and(|p| same(&p))
            || is_renumber_subtree_line(next_str, first, first_indent_cols)
        {
            last_line += 1;
        } else {
            break;
        }
    }
    renumber_span(text, next_line, last_line, first, start_number)
}

/// 把 `caret` 所在的同级有序列表项重新编号，返回被替换的整段区间与新文本。
///
/// Typora 在有序列表中间插入一项后会把后续编号顺延。这里只处理「同级、同分隔符、
/// 连续行」的项，跨级或中间夹空行就停住，避免误改其它列表。
pub fn renumber(text: &str, caret: usize) -> Option<(Span, String)> {
    let line = line_index_at(text, caret);
    let head = line_bounds(text, line);
    let first = parse_prefix(text[head.clone()].trim_end_matches('\r'))?;
    if !first.ordered {
        return None;
    }
    let first_indent_cols = indent_columns_cm(&first.indent);
    let same = |prefix: &LinePrefix| {
        prefix.ordered
            && prefix.quote == first.quote
            && indent_columns_cm(&prefix.indent) == first_indent_cols
            && prefix.delimiter == first.delimiter
    };

    let mut first_line = line;
    while first_line > 0 {
        let bounds = line_bounds(text, first_line - 1);
        let prev_str = text[bounds].trim_end_matches('\r');
        if parse_prefix(prev_str).is_some_and(|p| same(&p)) {
            first_line -= 1;
        } else {
            break;
        }
    }
    let total = text.bytes().filter(|b| *b == b'\n').count() + 1;
    let mut last_line = line;
    while last_line + 1 < total {
        let bounds = line_bounds(text, last_line + 1);
        let next_str = text[bounds].trim_end_matches('\r');
        if parse_prefix(next_str).is_some_and(|p| same(&p))
            || is_renumber_subtree_line(next_str, &first, first_indent_cols)
        {
            last_line += 1;
        } else {
            break;
        }
    }

    let start_number =
        parse_prefix(text[line_bounds(text, first_line)].trim_end_matches('\r'))
            .and_then(|p| p.number)?;
    renumber_span(text, first_line, last_line, &first, start_number)
}

/// 列表项语义类型（区分无序、有序与任务列表）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListItemKind {
    Unordered,
    Ordered,
    Task,
}

/// 文档级列表缩进/反缩进编辑结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListEdit {
    pub range: Span,
    pub replacement: String,
    pub selection: Selection,
}

/// 列表项在当前层级中的位置分类（供退格级联决定：退出/上移还是转为前驱续段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ListItemPosition {
    TopFirst,
    NestedFirst,
    NonFirst { prev_content_indent: String },
}

#[derive(Clone, Debug)]
struct DocLine {
    /// 行首绝对字节偏移。
    start: usize,
    /// 不含 `\r`/`\n` 的内容结束字节偏移。
    end: usize,
    /// 含可选 `\r`、不含 `\n` 的结束字节偏移。
    raw_end: usize,
    /// 位于围栏代码块或 YAML Front Matter 内部。
    in_literal: bool,
    is_blank: bool,
    /// 行首引用前缀（含每级后的空白）。
    quote: String,
    /// 引用前缀之后、列表标记之前的缩进串。
    indent_str: String,
    /// 缩进的视觉列宽（按 tab_width 展开）。
    indent_cols: usize,
    /// 列表标记（含尾随空白），非列表行为空。
    marker: String,
    kind: Option<ListItemKind>,
    ordered_num: Option<u64>,
    delimiter: char,
    /// 标记正文起点（相对行首字节偏移，不含任务复选框）。
    content_byte: usize,
    /// 列表内容起点相对引用前缀后的视觉列宽（供续段对齐）。
    content_col: usize,
    is_heading_or_rule: bool,
}

impl DocLine {
    fn is_item(&self) -> bool {
        self.kind.is_some()
    }
}

/// 按 CommonMark 4 列制表位规则，从起始列 `cols` 推进计算字符串 `s` 结束后的列号。
fn indent_columns_cm_from(mut cols: usize, s: &str) -> usize {
    for b in s.bytes() {
        if b == b'\t' {
            cols += 4 - (cols % 4);
        } else {
            cols += 1;
        }
    }
    cols
}

/// 按 CommonMark 4 列制表位规范计算前导缩进列宽。
pub(crate) fn indent_columns_cm(s: &str) -> usize {
    indent_columns_cm_from(0, s)
}

/// 为父项 `parent` 计算合法的 CommonMark 直接子项缩进，保证 `parent.content_col <= cols <= parent.content_col + 3`。
fn compute_child_indent(parent: &DocLine, opts: IndentOptions) -> (String, usize) {
    let max_c = parent.content_col + 3;
    if opts.size.is_tab() {
        let mut s = format!("{}\t", parent.indent_str);
        let mut c = indent_columns_cm(&s);
        while c < parent.content_col {
            let next_tab_c = c + (4 - (c % 4));
            if next_tab_c <= max_c {
                s.push('\t');
                c = next_tab_c;
            } else {
                s.push_str(&" ".repeat(parent.content_col - c));
                c = parent.content_col;
            }
        }
        (s, c)
    } else {
        let marker_cols = parent.content_col.saturating_sub(parent.indent_cols);
        let step = match opts.size {
            IndentSize::Auto => marker_cols.max(2),
            _ => marker_cols.max(opts.size.effective_width()),
        };
        let c = (parent.indent_cols + step).clamp(parent.content_col, max_c);
        (" ".repeat(c), c)
    }
}

fn is_task_body(body: &str) -> bool {
    body.starts_with("[ ] ")
        || body.starts_with("[x] ")
        || body.starts_with("[X] ")
        || matches!(body, "[ ]" | "[x]" | "[X]")
}

fn is_heading_or_rule_line(s: &str) -> bool {
    let t = s.trim_start_matches([' ', '\t']);
    if t.is_empty() {
        return false;
    }
    let hashes = t.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes)
        && t.as_bytes()
            .get(hashes)
            .is_none_or(|b| matches!(b, b' ' | b'\t'))
    {
        return true;
    }
    let trimmed = t.trim_end_matches([' ', '\t']);
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    if matches!(first, b'-' | b'*' | b'_') {
        let mut count = 0usize;
        for b in trimmed.bytes() {
            if b == first {
                count += 1;
            } else if !matches!(b, b' ' | b'\t') {
                return false;
            }
        }
        return count >= 3;
    }
    false
}

/// 按 CommonMark 4 列制表位剥离行首至多 `target_cols` 个视觉列的前导空白。
fn strip_leading_cols(indent: &str, target_cols: usize) -> usize {
    let mut removed_bytes = 0usize;
    let mut removed_cols = 0usize;
    for (idx, ch) in indent.char_indices() {
        if removed_cols >= target_cols {
            break;
        }
        if ch == '\t' {
            removed_cols += 4 - (removed_cols % 4);
            removed_bytes = idx + 1;
        } else if ch == ' ' {
            removed_cols += 1;
            removed_bytes = idx + 1;
        } else {
            break;
        }
    }
    removed_bytes
}

/// 按目标列宽变化量 `delta`（可正可负）改写一行缩进，尽可能保留原有 `\t` 风格。
fn adjust_indent_by_delta(
    indent: &str,
    old_cols: usize,
    delta: isize,
    added_tab_prefix: Option<&str>,
) -> String {
    if delta == 0 {
        return indent.to_owned();
    }
    if delta > 0 {
        if let Some(prefix) = added_tab_prefix {
            let candidate = format!("{prefix}{indent}");
            let target_cols = (old_cols as isize + delta) as usize;
            if indent_columns_cm(&candidate) >= target_cols {
                return candidate;
            }
        }
        return format!("{}{}", " ".repeat(delta as usize), indent);
    }
    let target_cols = old_cols.saturating_sub(delta.unsigned_abs());
    let removed = strip_leading_cols(indent, delta.unsigned_abs());
    let rest = &indent[removed..];
    if indent_columns_cm(rest) == target_cols {
        rest.to_owned()
    } else {
        " ".repeat(target_cols)
    }
}

fn parse_doc_lines(text: &str, _opts: IndentOptions) -> Vec<DocLine> {
    let fm_end_line = crate::markdown::front_matter_bounds(text).map(|(_, close_start)| {
        text[..close_start].bytes().filter(|&b| b == b'\n').count()
    });
    let mut lines = Vec::new();
    let mut pos = 0usize;
    let mut in_fence: Option<(char, usize)> = None;
    let mut line_idx = 0usize;

    for raw in text.split_inclusive('\n') {
        let no_nl = raw.strip_suffix('\n').unwrap_or(raw);
        let no_cr = no_nl.strip_suffix('\r').unwrap_or(no_nl);
        let raw_end = pos + no_nl.len();
        let end = pos + no_cr.len();
        let in_fm = fm_end_line.is_some_and(|e| line_idx <= e);
        let mut in_literal = in_fm;

        if !in_fm {
            let trimmed = no_cr.trim_start_matches([' ', '\t']);
            let lead_ws = no_cr.len() - trimmed.len();
            let fence_ch = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
            if let Some(ch) = fence_ch
                && lead_ws <= 3
            {
                let count = trimmed.chars().take_while(|&c| c == ch).count();
                if count >= 3 {
                    in_literal = true;
                    match in_fence {
                        None => in_fence = Some((ch, count)),
                        Some((open_ch, open_count))
                            if open_ch == ch
                                && count >= open_count
                                && trimmed[count..].trim().is_empty() =>
                        {
                            in_fence = None;
                        }
                        _ => {}
                    }
                } else if in_fence.is_some() {
                    in_literal = true;
                }
            } else if in_fence.is_some() {
                in_literal = true;
            }
        }

        let is_blank = no_cr.trim().is_empty();
        let (quote, indent_str, indent_cols, marker, kind, ordered_num, delimiter, content_byte, content_col, is_hr) =
            if in_literal || is_blank {
                (String::new(), String::new(), 0, String::new(), None, None, '.', 0, 0, false)
            } else if let Some(pre) = parse_prefix(no_cr) {
                let cols = indent_columns_cm(&pre.indent);
                if !pre.marker.is_empty() {
                    let body = &no_cr[pre.content..];
                    let k = if pre.ordered {
                        ListItemKind::Ordered
                    } else if is_task_body(body) {
                        ListItemKind::Task
                    } else {
                        ListItemKind::Unordered
                    };
                    let content_col = indent_columns_cm_from(cols, &pre.marker);
                    (
                        pre.quote,
                        pre.indent,
                        cols,
                        pre.marker,
                        Some(k),
                        pre.number,
                        pre.delimiter,
                        pre.content,
                        content_col,
                        false,
                    )
                } else {
                    // 纯引用行：检查引用前缀后是否有缩进空白（用于引用内续行）
                    let after_q = &no_cr[pre.quote.len()..];
                    let ws_len = after_q
                        .bytes()
                        .take_while(|b| matches!(b, b' ' | b'\t'))
                        .count();
                    let ws_str = after_q[..ws_len].to_owned();
                    let ws_cols = indent_columns_cm(&ws_str);
                    let hr = is_heading_or_rule_line(&after_q[ws_len..]);
                    (
                        pre.quote,
                        ws_str,
                        ws_cols,
                        String::new(),
                        None,
                        None,
                        '.',
                        pre.content,
                        ws_cols,
                        hr,
                    )
                }
            } else {
                let ws_len = no_cr
                    .bytes()
                    .take_while(|b| matches!(b, b' ' | b'\t'))
                    .count();
                let ws_str = no_cr[..ws_len].to_owned();
                let ws_cols = indent_columns_cm(&ws_str);
                let hr = is_heading_or_rule_line(&no_cr[ws_len..]);
                (
                    String::new(),
                    ws_str,
                    ws_cols,
                    String::new(),
                    None,
                    None,
                    '.',
                    ws_len,
                    ws_cols,
                    hr,
                )
            };

        lines.push(DocLine {
            start: pos,
            end,
            raw_end,
            in_literal,
            is_blank,
            quote,
            indent_str,
            indent_cols,
            marker,
            kind,
            ordered_num,
            delimiter,
            content_byte,
            content_col,
            is_heading_or_rule: is_hr,
        });
        pos += raw.len();
        line_idx += 1;
    }

    if text.is_empty() || text.ends_with('\n') {
        lines.push(DocLine {
            start: text.len(),
            end: text.len(),
            raw_end: text.len(),
            in_literal: in_fence.is_some(),
            is_blank: true,
            quote: String::new(),
            indent_str: String::new(),
            indent_cols: 0,
            marker: String::new(),
            kind: None,
            ordered_num: None,
            delimiter: '.',
            content_byte: 0,
            content_col: 0,
            is_heading_or_rule: false,
        });
    }
    lines
}

fn line_at_offset(lines: &[DocLine], offset: usize) -> usize {
    lines
        .partition_point(|l| l.start <= offset)
        .saturating_sub(1)
        .min(lines.len().saturating_sub(1))
}

/// 判断某个非空行是否属于 `parent_line` 所在列表项的子树。
fn is_subtree_member(parent: &DocLine, cand: &DocLine) -> bool {
    if cand.in_literal || cand.is_blank || cand.quote != parent.quote {
        return false;
    }
    if cand.is_item() {
        cand.indent_cols > parent.indent_cols
    } else {
        // 续行缩进需严格大于父项缩进（且不低于常见内容列或至少 > parent.indent_cols）
        cand.indent_cols > parent.indent_cols
    }
}

/// 返回列表项 `item` 的子树末行索引（含嵌套子列表、续行与夹带的空行）。
fn subtree_end(lines: &[DocLine], item: usize) -> usize {
    let parent = &lines[item];
    let mut last = item;
    let mut i = item + 1;
    while i < lines.len() {
        let cur = &lines[i];
        if cur.in_literal {
            break;
        }
        if cur.is_blank {
            // 仅当空行之后存在仍属于该子树的非空行时才把空行并入子树。
            let mut j = i + 1;
            while j < lines.len() && lines[j].is_blank {
                j += 1;
            }
            if j < lines.len() && is_subtree_member(parent, &lines[j]) {
                last = j;
                i = j + 1;
                continue;
            }
            break;
        }
        if is_subtree_member(parent, cur) {
            last = i;
            i += 1;
        } else {
            break;
        }
    }
    last
}

/// 查找与 `item` 同 `quote`、同 `indent_cols` 的前驱兄弟列表项。
fn find_prev_sibling(lines: &[DocLine], item: usize) -> Option<usize> {
    let cur = &lines[item];
    let mut i = item;
    while i > 0 {
        i -= 1;
        let prev = &lines[i];
        if prev.in_literal {
            return None;
        }
        if prev.is_blank {
            continue;
        }
        if prev.quote != cur.quote {
            return None;
        }
        if prev.indent_cols > cur.indent_cols {
            continue;
        }
        if prev.indent_cols < cur.indent_cols {
            return None;
        }
        if prev.is_item() {
            return Some(i);
        }
        // 同级普通段落/标题/分割线打断列表兄弟关系
        return None;
    }
    None
}

/// 查找包裹 `item` 的最近父级列表项（同 `quote` 且 `indent_cols < item.indent_cols`）。
fn find_parent_item(lines: &[DocLine], item: usize) -> Option<usize> {
    let cur = &lines[item];
    if cur.indent_cols == 0 {
        return None;
    }
    let mut i = item;
    while i > 0 {
        i -= 1;
        let prev = &lines[i];
        if prev.in_literal {
            return None;
        }
        if prev.is_blank {
            continue;
        }
        if prev.quote != cur.quote {
            return None;
        }
        if prev.indent_cols < cur.indent_cols {
            if prev.is_item() {
                return Some(i);
            }
            return None;
        }
    }
    None
}

/// 查找前驱兄弟 `prev_sib` 子树末尾的直接子列表尾段信息：`(缩进串, 缩进列宽, 列表类型, 分隔符, 末项编号)`。
fn tail_direct_sublist(
    lines: &[DocLine],
    prev_sib: usize,
) -> Option<(String, usize, ListItemKind, char, Option<u64>)> {
    let sub_end = subtree_end(lines, prev_sib);
    if sub_end <= prev_sib {
        return None;
    }
    let parent_cols = lines[prev_sib].indent_cols;
    // 找直接子项的最小缩进列宽
    let min_child_cols = lines[prev_sib + 1..=sub_end]
        .iter()
        .filter(|l| l.is_item() && l.quote == lines[prev_sib].quote && l.indent_cols > parent_cols)
        .map(|l| l.indent_cols)
        .min()?;
    let mut last_item: Option<&DocLine> = None;
    for l in &lines[prev_sib + 1..=sub_end] {
        if l.is_blank {
            continue;
        }
        if l.quote == lines[prev_sib].quote && l.indent_cols == min_child_cols {
            if l.is_item() {
                last_item = Some(l);
            } else {
                // 尾部是非列表续行段落，不视作末尾子列表
                last_item = None;
            }
        }
    }
    let item = last_item?;
    Some((
        item.indent_str.clone(),
        item.indent_cols,
        item.kind?,
        item.delimiter,
        item.ordered_num,
    ))
}

/// 判定给定行首偏移的列表项在当前层级中的位置（供退格级联规则使用）。
pub(crate) fn classify_list_item_position(
    text: &str,
    line_start: usize,
    opts: IndentOptions,
) -> Option<ListItemPosition> {
    let lines = parse_doc_lines(text, opts);
    let idx = line_at_offset(&lines, line_start);
    let line = lines.get(idx)?;
    if line.in_literal || !line.is_item() {
        return None;
    }
    if let Some(prev) = find_prev_sibling(&lines, idx) {
        let prev_content_indent = if opts.size.is_tab() && lines[prev].indent_str.contains('\t') {
            compute_child_indent(&lines[prev], opts).0
        } else {
            " ".repeat(lines[prev].content_col)
        };
        Some(ListItemPosition::NonFirst {
            prev_content_indent,
        })
    } else if find_parent_item(&lines, idx).is_some() {
        Some(ListItemPosition::NestedFirst)
    } else {
        Some(ListItemPosition::TopFirst)
    }
}

/// 单行前缀改写记录：把 `line.start..line.start + old_prefix_len` 替换为 `new_prefix`。
#[derive(Clone, Debug)]
struct PrefixRewrite {
    old_prefix_len: usize,
    new_prefix: String,
}

fn format_ordered_marker(
    num: u64,
    delimiter: char,
    existing_marker: &str,
    opts: IndentOptions,
) -> String {
    if opts.pretty && !opts.size.is_tab() {
        format_ol_prefix(num, delimiter, opts)
    } else {
        let pad = existing_marker
            .len()
            .saturating_sub(existing_marker.trim_end().len())
            .max(1);
        format!("{num}{delimiter}{}", " ".repeat(pad))
    }
}

fn apply_prefix_rewrites(
    text: &str,
    lines: &[DocLine],
    sel: Selection,
    rewrites: &BTreeMap<usize, PrefixRewrite>,
) -> Option<ListEdit> {
    if rewrites.is_empty() {
        return None;
    }
    let first = *rewrites.keys().next()?;
    let last = *rewrites.keys().next_back()?;
    let span_start = lines[first].start;
    let span_end = lines[last].raw_end;

    let mut out = String::with_capacity(span_end - span_start + 16);
    let mut changed = false;
    let map_offset = |off: usize,
                          out_so_far: usize,
                          line: &DocLine,
                          rw: Option<&PrefixRewrite>,
                          mapped: &mut Option<usize>| {
        if mapped.is_some() || off < line.start || off > line.raw_end {
            return;
        }
        let rel = off - line.start;
        if let Some(rw) = rw {
            let new_rel = if rel >= rw.old_prefix_len {
                rel - rw.old_prefix_len + rw.new_prefix.len()
            } else {
                rel.min(rw.new_prefix.len())
            };
            *mapped = Some(span_start + out_so_far + new_rel);
        } else {
            *mapped = Some(span_start + out_so_far + rel);
        }
    };

    let mut new_anchor: Option<usize> = None;
    let mut new_head: Option<usize> = None;
    let mut total_delta: isize = 0;

    for idx in first..=last {
        if idx > first {
            out.push('\n');
        }
        let line = &lines[idx];
        let out_so_far = out.len();
        let rw = rewrites.get(&idx);
        map_offset(sel.anchor, out_so_far, line, rw, &mut new_anchor);
        map_offset(sel.head, out_so_far, line, rw, &mut new_head);
        let orig = &text[line.start..line.raw_end];
        if let Some(rw) = rw {
            let new_line_len = rw.new_prefix.len() + orig.len().saturating_sub(rw.old_prefix_len);
            if rw.new_prefix != orig[..rw.old_prefix_len] {
                changed = true;
            }
            out.push_str(&rw.new_prefix);
            out.push_str(&orig[rw.old_prefix_len..]);
            total_delta += new_line_len as isize - orig.len() as isize;
        } else {
            out.push_str(orig);
        }
    }

    if !changed {
        return None;
    }

    let finalize = |off: usize, mapped: Option<usize>| -> usize {
        if let Some(m) = mapped {
            m
        } else if off < span_start {
            off
        } else {
            (off as isize + total_delta).max(span_start as isize) as usize
        }
    };

    Some(ListEdit {
        range: span_start..span_end,
        replacement: out,
        selection: Selection {
            anchor: finalize(sel.anchor, new_anchor),
            head: finalize(sel.head, new_head),
        },
    })
}

fn collect_target_list_items(lines: &[DocLine], first: usize, last: usize) -> Vec<usize> {
    let mut targets = Vec::new();
    let mut covered_until: Option<usize> = None;
    for idx in first..=last {
        if let Some(end) = covered_until {
            if idx <= end {
                continue;
            }
            covered_until = None;
        }
        if !lines[idx].in_literal && lines[idx].is_item() {
            targets.push(idx);
            covered_until = Some(subtree_end(lines, idx));
        }
    }
    targets
}

/// 当有序列表项因编号进位（如 `9. → 10.`）导致正文列右移时，
/// 检查其子树最小缩进列；若小于新的 `new_content_col`，按差值补齐整棵子树缩进，防止子项脱离父级。
fn pad_subtree_if_needed(
    lines: &[DocLine],
    item_idx: usize,
    new_content_col: usize,
    rewrites: &mut BTreeMap<usize, PrefixRewrite>,
) {
    let sub_end = subtree_end(lines, item_idx);
    if sub_end <= item_idx {
        return;
    }
    let parent = &lines[item_idx];
    let min_child_cols = lines[(item_idx + 1)..=sub_end]
        .iter()
        .filter(|l| !l.is_blank && !l.in_literal && l.quote == parent.quote)
        .map(|l| l.indent_cols)
        .min();
    let Some(min_cols) = min_child_cols else {
        return;
    };
    if min_cols >= new_content_col {
        return;
    }
    let pad = new_content_col - min_cols;
    let pad_str = " ".repeat(pad);
    for k in (item_idx + 1)..=sub_end {
        let child = &lines[k];
        if child.is_blank || child.in_literal || child.quote != parent.quote {
            continue;
        }
        if let Some(existing) = rewrites.get_mut(&k) {
            let q_len = child.quote.len();
            if existing.new_prefix.len() >= q_len {
                existing.new_prefix.insert_str(q_len, &pad_str);
            }
        } else {
            rewrites.insert(
                k,
                PrefixRewrite {
                    old_prefix_len: child.quote.len(),
                    new_prefix: format!("{}{}", child.quote, pad_str),
                },
            );
        }
    }
}

/// 规划文档级列表缩进（对齐 Typora 1.14.9 模块 `60` `moreIndent`）。
///
/// - 列表首项（无前驱兄弟）返回 `Some(空编辑)`，阻止调用方回退插入空格把首项变成代码块；
/// - 缩进宽度按 CommonMark 4 列制表位与 `parent.content_col <= cols <= parent.content_col + 3` 计算；
/// - 前驱子树末尾为同类子列表时合并并续接编号，为异类子列表时保留自身类型独立起号；
/// - 光标仅停在带子项的条目单行按 `Tab` 时，仅缩进当前项（及其非列表续行），原直接子列表留在原层级成为其兄弟（同类有序列表顺延编号）；
/// - 框选包含子项时，被选中的子项连带其子树同步右移，保持父子关系；
/// - 外层后续有序兄弟自动顺延重排，若数字进位变宽同步补齐其子项缩进；
/// - 紧随列表的普通段落按 `Tab` 时缩进到上一列表项内容列成为子段落。
pub fn plan_list_indent(
    text: &str,
    sel: Selection,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
    _ul_style: UnorderedListStyle,
) -> Option<ListEdit> {
    let lines = parse_doc_lines(text, opts);
    if lines.is_empty() {
        return None;
    }
    let r = sel.range();
    let first = line_at_offset(&lines, r.start);
    let mut last = line_at_offset(&lines, r.end);
    if last > first && r.end == lines[last].start {
        last -= 1;
    }
    if lines[first].in_literal {
        return None;
    }

    let targets = collect_target_list_items(&lines, first, last);
    if targets.is_empty() {
        // 紧随列表之后的普通段落按 Tab：缩进至前驱列表项内容列，纳入子段落。
        let cur = &lines[first];
        if cur.is_blank || cur.is_heading_or_rule || cur.in_literal {
            return None;
        }
        let mut probe = first;
        let mut blank_seen = 0usize;
        let prev_item = loop {
            if probe == 0 {
                break None;
            }
            probe -= 1;
            let p = &lines[probe];
            if p.in_literal {
                break None;
            }
            if p.is_blank {
                blank_seen += 1;
                if blank_seen > 1 {
                    break None;
                }
                continue;
            }
            if p.quote != cur.quote {
                break None;
            }
            if p.is_item() {
                break Some(probe);
            }
            if p.indent_cols > 0 && find_parent_item(&lines, probe).is_some() {
                break find_parent_item(&lines, probe);
            }
            break None;
        }?;
        let p = &lines[prev_item];
        if cur.indent_cols >= p.content_col {
            return None;
        }
        let target_indent = if opts.size.is_tab() {
            compute_child_indent(p, opts).0
        } else {
            " ".repeat(p.content_col)
        };
        let mut rewrites = BTreeMap::new();
        for idx in first..=last {
            let l = &lines[idx];
            if l.is_blank || l.in_literal || l.quote != cur.quote {
                continue;
            }
            let old_prefix_len = l.quote.len() + l.indent_str.len();
            rewrites.insert(
                idx,
                PrefixRewrite {
                    old_prefix_len,
                    new_prefix: format!("{}{}", l.quote, target_indent),
                },
            );
        }
        return apply_prefix_rewrites(text, &lines, sel, &rewrites);
    }

    let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
    let mut moved_any = false;
    // 用于多选连续缩进时追踪上一个刚缩进的项与其目标子缩进/编号
    let mut last_prev_sib: Option<(usize, String, usize, ListItemKind, char, Option<u64>)> = None;

    for &item_idx in &targets {
        let cur = &lines[item_idx];
        let Some(prev_sib) = find_prev_sibling(&lines, item_idx) else {
            continue;
        };
        // 若上一个被缩进的项正是当前项的直接前驱兄弟，则直接跟随它的新子列表。
        let (target_indent, target_cols, next_ord_num, next_delim) =
            if let Some((prev_id, ref prev_ind, prev_cols, prev_kind, prev_delim, prev_num)) =
                last_prev_sib
                && prev_id == prev_sib
                && Some(prev_kind) == cur.kind
            {
                let num = if prev_kind == ListItemKind::Ordered {
                    match ol_style {
                        OrderedListStyle::Increment => prev_num.unwrap_or(1).saturating_add(1),
                        OrderedListStyle::FixedOne => 1,
                    }
                } else {
                    1
                };
                (prev_ind.clone(), prev_cols, num, prev_delim)
            } else if let Some((tail_ind, tail_cols, tail_kind, tail_delim, tail_last_num)) =
                tail_direct_sublist(&lines, prev_sib)
                && Some(tail_kind) == cur.kind
            {
                let num = if tail_kind == ListItemKind::Ordered {
                    match ol_style {
                        OrderedListStyle::Increment => {
                            tail_last_num.unwrap_or(1).saturating_add(1)
                        }
                        OrderedListStyle::FixedOne => 1,
                    }
                } else {
                    1
                };
                (tail_ind, tail_cols, num, tail_delim)
            } else {
                // 无子列表或末尾子列表类型不同：保留当前项自身类型独立成子列表。
                let (ind, cols) = compute_child_indent(&lines[prev_sib], opts);
                (ind, cols, 1, cur.delimiter)
            };

        let delta_cols = target_cols.saturating_sub(cur.indent_cols);
        let added_tab_prefix = if opts.size.is_tab() && target_indent.contains('\t') {
            target_indent
                .strip_prefix(&cur.indent_str)
                .filter(|s| !s.is_empty())
                .or(Some("\t"))
        } else {
            None
        };
        let sub_end = subtree_end(&lines, item_idx);

        // 改写当前项行（缩进 + 必要的有序列表新编号/分隔符）
        let old_prefix_len = cur.quote.len() + cur.indent_str.len() + cur.marker.len();
        let new_marker = if cur.kind == Some(ListItemKind::Ordered) {
            format_ordered_marker(next_ord_num, next_delim, &cur.marker, opts)
        } else {
            cur.marker.clone()
        };
        let new_item_content_col = indent_columns_cm_from(target_cols, &new_marker);
        rewrites.insert(
            item_idx,
            PrefixRewrite {
                old_prefix_len,
                new_prefix: format!("{}{}{}", cur.quote, target_indent, new_marker),
            },
        );

        // 处理当前项的子树：
        // 1. 位于首个子列表项之前的非列表续行段落随当前项同步右移；
        // 2. 直接子列表项若落在选区 [first..=last] 内则整棵子树同步右移；
        //    若未被选区覆盖（如单行光标按 Tab），则按 Typora 模块 60 留在原层级成为当前项兄弟。
        let mut k = item_idx + 1;
        let mut sibling_ord_num = next_ord_num.saturating_add(1);
        let mut can_continue_sibling_ord =
            cur.kind == Some(ListItemKind::Ordered) && ol_style == OrderedListStyle::Increment;

        while k <= sub_end {
            let child = &lines[k];
            if child.is_blank || child.in_literal {
                k += 1;
                continue;
            }
            if !child.is_item() {
                // 非列表续行段落：随当前项同步右移，并确保缩进不小于新正文列。
                let shift_delta = (delta_cols as isize)
                    .max(new_item_content_col as isize - child.indent_cols as isize);
                let c_new_indent = adjust_indent_by_delta(
                    &child.indent_str,
                    child.indent_cols,
                    shift_delta,
                    added_tab_prefix,
                );
                rewrites.insert(
                    k,
                    PrefixRewrite {
                        old_prefix_len: child.quote.len() + child.indent_str.len(),
                        new_prefix: format!("{}{}", child.quote, c_new_indent),
                    },
                );
                k += 1;
                continue;
            }

            let c_end = subtree_end(&lines, k);
            if k <= last {
                // 选区包含该直接子项：整棵子树同步右移，保持父子关系。
                can_continue_sibling_ord = false;
                let shift_delta = (delta_cols as isize)
                    .max(new_item_content_col as isize - child.indent_cols as isize);
                for m in k..=c_end {
                    let desc = &lines[m];
                    if desc.is_blank || desc.in_literal {
                        continue;
                    }
                    let d_new_indent = adjust_indent_by_delta(
                        &desc.indent_str,
                        desc.indent_cols,
                        shift_delta,
                        added_tab_prefix,
                    );
                    rewrites.insert(
                        m,
                        PrefixRewrite {
                            old_prefix_len: desc.quote.len() + desc.indent_str.len(),
                            new_prefix: format!("{}{}", desc.quote, d_new_indent),
                        },
                    );
                }
            } else {
                // 未选中该直接子项：留在当前项新层级（target_cols）成为其同级兄弟。
                let align_delta = target_cols as isize - child.indent_cols as isize;
                let renumber_child = can_continue_sibling_ord
                    && child.kind == Some(ListItemKind::Ordered)
                    && child.delimiter == next_delim;
                let child_new_marker = if renumber_child {
                    let m = format_ordered_marker(sibling_ord_num, next_delim, &child.marker, opts);
                    sibling_ord_num = sibling_ord_num.saturating_add(1);
                    Some(m)
                } else {
                    can_continue_sibling_ord = false;
                    None
                };

                if align_delta != 0 || child_new_marker.as_deref() != Some(child.marker.as_str()) {
                    let marker_to_use = child_new_marker
                        .as_deref()
                        .unwrap_or(child.marker.as_str());
                    if align_delta != 0 || marker_to_use != child.marker {
                        let c_indent = if align_delta == 0 {
                            child.indent_str.clone()
                        } else {
                            target_indent.clone()
                        };
                        rewrites.insert(
                            k,
                            PrefixRewrite {
                                old_prefix_len: child.quote.len()
                                    + child.indent_str.len()
                                    + child.marker.len(),
                                new_prefix: format!("{}{}{}", child.quote, c_indent, marker_to_use),
                            },
                        );
                    }
                }
                let child_new_content_col = indent_columns_cm_from(
                    target_cols,
                    child_new_marker.as_deref().unwrap_or(child.marker.as_str()),
                );
                // 若子项自身列对齐发生变化或编号进位变宽，同步微调其后代以保持合法嵌套。
                let min_desc_cols = lines[(k + 1)..=c_end]
                    .iter()
                    .filter(|l| !l.is_blank && !l.in_literal && l.quote == child.quote)
                    .map(|l| l.indent_cols)
                    .min();
                let desc_delta = if let Some(min_d) = min_desc_cols {
                    let shifted_min = (min_d as isize + align_delta).max(0) as usize;
                    let extra_pad = child_new_content_col.saturating_sub(shifted_min) as isize;
                    align_delta + extra_pad
                } else {
                    align_delta
                };
                if desc_delta != 0 {
                    for m in (k + 1)..=c_end {
                        let desc = &lines[m];
                        if desc.is_blank || desc.in_literal || desc.quote != child.quote {
                            continue;
                        }
                        let d_new_indent = adjust_indent_by_delta(
                            &desc.indent_str,
                            desc.indent_cols,
                            desc_delta,
                            None,
                        );
                        rewrites.insert(
                            m,
                            PrefixRewrite {
                                old_prefix_len: desc.quote.len() + desc.indent_str.len(),
                                new_prefix: format!("{}{}", desc.quote, d_new_indent),
                            },
                        );
                    }
                }
            }
            k = c_end + 1;
        }

        // 外层剩余同级有序兄弟重排（含进位变宽时的子项缩进补齐）
        if cur.kind == Some(ListItemKind::Ordered) && ol_style == OrderedListStyle::Increment {
            let start_num = if lines[prev_sib].kind == Some(ListItemKind::Ordered)
                && lines[prev_sib].delimiter == cur.delimiter
            {
                lines[prev_sib].ordered_num.unwrap_or(1).saturating_add(1)
            } else {
                1
            };
            let mut next_n = start_num;
            let mut j = sub_end + 1;
            while j < lines.len() {
                let sib = &lines[j];
                if sib.in_literal {
                    break;
                }
                if sib.is_blank {
                    j += 1;
                    continue;
                }
                if sib.quote != cur.quote || sib.indent_cols < cur.indent_cols {
                    break;
                }
                if sib.indent_cols > cur.indent_cols {
                    j += 1;
                    continue;
                }
                if sib.kind != Some(ListItemKind::Ordered) || sib.delimiter != cur.delimiter {
                    break;
                }
                if targets.contains(&j) {
                    // 该兄弟自身也将被缩进，跳过它不推进编号
                    j = subtree_end(&lines, j) + 1;
                    continue;
                }
                let s_old_len = sib.quote.len() + sib.indent_str.len() + sib.marker.len();
                let s_new_marker = format_ordered_marker(next_n, sib.delimiter, &sib.marker, opts);
                if s_new_marker != sib.marker {
                    let s_new_content_col =
                        indent_columns_cm_from(sib.indent_cols, &s_new_marker);
                    rewrites.insert(
                        j,
                        PrefixRewrite {
                            old_prefix_len: s_old_len,
                            new_prefix: format!("{}{}{}", sib.quote, sib.indent_str, s_new_marker),
                        },
                    );
                    if s_new_content_col > sib.content_col {
                        pad_subtree_if_needed(&lines, j, s_new_content_col, &mut rewrites);
                    }
                }
                next_n = next_n.saturating_add(1);
                j += 1;
            }
        }

        last_prev_sib = Some((
            item_idx,
            target_indent,
            target_cols,
            cur.kind.unwrap(),
            next_delim,
            Some(next_ord_num),
        ));
        moved_any = true;
    }

    if !moved_any {
        // 全部目标项均是首项：显式返回空编辑，拦截 Tab 回退插空格变成代码块。
        return Some(ListEdit {
            range: sel.head..sel.head,
            replacement: String::new(),
            selection: sel,
        });
    }

    apply_prefix_rewrites(text, &lines, sel, &rewrites)
}

fn strip_task_prefix_len(body: &str) -> usize {
    if body.starts_with("[ ] ") || body.starts_with("[x] ") || body.starts_with("[X] ") {
        4
    } else if matches!(body, "[ ]" | "[x]" | "[X]") {
        3
    } else {
        0
    }
}

/// 规划文档级列表反缩进（对齐 Typora 1.14.9 模块 `60` `lessIndent`）。
///
/// - 嵌套列表项连带自有子树左移至父项层级；原排在其后的同级兄弟自然成为子项并从 `1.` 起重排有序编号；
/// - 顶层列表项剥离标记（含任务框）退回普通段落，并同步左移自有子项、重排后续顶层有序兄弟；
/// - 引用行剥离最内层一层 `>` 前缀；
/// - 普通段落/标题带前导 `\t` 或 1–2 空格时剥离一层。
pub fn plan_list_outdent(
    text: &str,
    sel: Selection,
    opts: IndentOptions,
    ol_style: OrderedListStyle,
) -> Option<ListEdit> {
    let lines = parse_doc_lines(text, opts);
    if lines.is_empty() {
        return None;
    }
    let r = sel.range();
    let first = line_at_offset(&lines, r.start);
    let mut last = line_at_offset(&lines, r.end);
    if last > first && r.end == lines[last].start {
        last -= 1;
    }
    if lines[first].in_literal {
        return None;
    }

    let targets = collect_target_list_items(&lines, first, last);
    if !targets.is_empty() {
        let mut rewrites: BTreeMap<usize, PrefixRewrite> = BTreeMap::new();
        for &item_idx in &targets {
            let cur = &lines[item_idx];
            let sub_end = subtree_end(&lines, item_idx);
            if let Some(parent_idx) = find_parent_item(&lines, item_idx) {
                let parent = &lines[parent_idx];
                let delta_cols = cur.indent_cols.saturating_sub(parent.indent_cols);
                let new_num = if cur.kind == Some(ListItemKind::Ordered)
                    && ol_style == OrderedListStyle::Increment
                {
                    if parent.kind == Some(ListItemKind::Ordered)
                        && parent.delimiter == cur.delimiter
                    {
                        parent.ordered_num.unwrap_or(1).saturating_add(1)
                    } else {
                        1
                    }
                } else {
                    cur.ordered_num.unwrap_or(1)
                };
                let old_prefix_len = cur.quote.len() + cur.indent_str.len() + cur.marker.len();
                let new_marker = if cur.kind == Some(ListItemKind::Ordered) {
                    format_ordered_marker(new_num, cur.delimiter, &cur.marker, opts)
                } else {
                    cur.marker.clone()
                };
                let new_cur_content_col =
                    indent_columns_cm_from(parent.indent_cols, &new_marker);
                rewrites.insert(
                    item_idx,
                    PrefixRewrite {
                        old_prefix_len,
                        new_prefix: format!("{}{}{}", cur.quote, parent.indent_str, new_marker),
                    },
                );
                // 自有子树同步左移，并确保左移后最小缩进不低于新正文列（防 9. → 10. 导致子项脱离）
                let min_own_child = lines[(item_idx + 1)..=sub_end]
                    .iter()
                    .filter(|l| !l.is_blank && !l.in_literal && l.quote == cur.quote)
                    .map(|l| l.indent_cols)
                    .min();
                let own_shift = match min_own_child {
                    Some(min_c) => delta_cols.min(min_c.saturating_sub(new_cur_content_col)),
                    None => delta_cols,
                };
                for k in (item_idx + 1)..=sub_end {
                    let child = &lines[k];
                    if child.is_blank || child.in_literal {
                        continue;
                    }
                    let c_new_indent = adjust_indent_by_delta(
                        &child.indent_str,
                        child.indent_cols,
                        -(own_shift as isize),
                        None,
                    );
                    if c_new_indent != child.indent_str {
                        rewrites.insert(
                            k,
                            PrefixRewrite {
                                old_prefix_len: child.quote.len() + child.indent_str.len(),
                                new_prefix: format!("{}{}", child.quote, c_new_indent),
                            },
                        );
                    }
                }
                // 原排在 cur 之后的同级兄弟留在原缩进，自然成为 cur 的子列表；
                // 若 cur 进位后正文列宽于 cur.indent_cols，同步补齐这些新子项缩进；若为有序列表则从 1. 重排。
                let trailing_pad = new_cur_content_col.saturating_sub(cur.indent_cols);
                let mut child_num = 1u64;
                let mut j = sub_end + 1;
                while j < lines.len() {
                    let sib = &lines[j];
                    if sib.in_literal {
                        break;
                    }
                    if sib.is_blank {
                        j += 1;
                        continue;
                    }
                    if sib.quote != cur.quote || sib.indent_cols < cur.indent_cols {
                        break;
                    }
                    if sib.indent_cols > cur.indent_cols {
                        if trailing_pad > 0 {
                            let padded = format!("{}{}", " ".repeat(trailing_pad), sib.indent_str);
                            rewrites.insert(
                                j,
                                PrefixRewrite {
                                    old_prefix_len: sib.quote.len() + sib.indent_str.len(),
                                    new_prefix: format!("{}{}", sib.quote, padded),
                                },
                            );
                        }
                        j += 1;
                        continue;
                    }
                    if targets.contains(&j) {
                        break;
                    }
                    if ol_style == OrderedListStyle::Increment
                        && sib.kind == Some(ListItemKind::Ordered)
                    {
                        let s_old_len = sib.quote.len() + sib.indent_str.len() + sib.marker.len();
                        let s_new_marker =
                            format_ordered_marker(child_num, sib.delimiter, &sib.marker, opts);
                        let s_new_indent = if trailing_pad > 0 {
                            format!("{}{}", " ".repeat(trailing_pad), sib.indent_str)
                        } else {
                            sib.indent_str.clone()
                        };
                        let s_new_content_col = indent_columns_cm_from(
                            sib.indent_cols + trailing_pad,
                            &s_new_marker,
                        );
                        if s_new_marker != sib.marker || trailing_pad > 0 {
                            rewrites.insert(
                                j,
                                PrefixRewrite {
                                    old_prefix_len: s_old_len,
                                    new_prefix: format!(
                                        "{}{}{}",
                                        sib.quote, s_new_indent, s_new_marker
                                    ),
                                },
                            );
                        }
                        if s_new_content_col > sib.content_col + trailing_pad {
                            pad_subtree_if_needed(&lines, j, s_new_content_col, &mut rewrites);
                        }
                        child_num = child_num.saturating_add(1);
                    } else if trailing_pad > 0 {
                        let padded = format!("{}{}", " ".repeat(trailing_pad), sib.indent_str);
                        rewrites.insert(
                            j,
                            PrefixRewrite {
                                old_prefix_len: sib.quote.len() + sib.indent_str.len(),
                                new_prefix: format!("{}{}", sib.quote, padded),
                            },
                        );
                    }
                    j += 1;
                }
                // 若父级同为有序列表，顺延重排父级后续兄弟（含 9. → 10. 子项缩进保护）
                if ol_style == OrderedListStyle::Increment
                    && cur.kind == Some(ListItemKind::Ordered)
                    && parent.kind == Some(ListItemKind::Ordered)
                    && parent.delimiter == cur.delimiter
                {
                    let mut outer_n = new_num.saturating_add(1);
                    let mut k = j;
                    while k < lines.len() {
                        let outer = &lines[k];
                        if outer.in_literal {
                            break;
                        }
                        if outer.is_blank {
                            k += 1;
                            continue;
                        }
                        if outer.quote != parent.quote
                            || outer.indent_cols < parent.indent_cols
                        {
                            break;
                        }
                        if outer.indent_cols > parent.indent_cols {
                            k += 1;
                            continue;
                        }
                        if outer.kind != Some(ListItemKind::Ordered)
                            || outer.delimiter != cur.delimiter
                        {
                            break;
                        }
                        let o_old_len =
                            outer.quote.len() + outer.indent_str.len() + outer.marker.len();
                        let o_new_marker = format_ordered_marker(
                            outer_n,
                            outer.delimiter,
                            &outer.marker,
                            opts,
                        );
                        if o_new_marker != outer.marker {
                            let o_new_content_col =
                                indent_columns_cm_from(outer.indent_cols, &o_new_marker);
                            rewrites.insert(
                                k,
                                PrefixRewrite {
                                    old_prefix_len: o_old_len,
                                    new_prefix: format!(
                                        "{}{}{}",
                                        outer.quote, outer.indent_str, o_new_marker
                                    ),
                                },
                            );
                            if o_new_content_col > outer.content_col {
                                pad_subtree_if_needed(&lines, k, o_new_content_col, &mut rewrites);
                            }
                        }
                        outer_n = outer_n.saturating_add(1);
                        k += 1;
                    }
                }
            } else {
                // 顶层列表项：剥离标记与任务框退回普通段落；自有子项同步左移
                let body = &text[cur.start + cur.content_byte..cur.end];
                let task_len = if cur.kind == Some(ListItemKind::Task) {
                    strip_task_prefix_len(body)
                } else {
                    0
                };
                let old_prefix_len = cur.content_byte + task_len;
                rewrites.insert(
                    item_idx,
                    PrefixRewrite {
                        old_prefix_len,
                        new_prefix: cur.quote.clone(),
                    },
                );
                let shift_cols = cur.content_col.saturating_sub(cur.indent_cols);
                for k in (item_idx + 1)..=sub_end {
                    let child = &lines[k];
                    if child.is_blank || child.in_literal {
                        continue;
                    }
                    let c_new_indent = adjust_indent_by_delta(
                        &child.indent_str,
                        child.indent_cols,
                        -(shift_cols as isize),
                        None,
                    );
                    if c_new_indent != child.indent_str {
                        rewrites.insert(
                            k,
                            PrefixRewrite {
                                old_prefix_len: child.quote.len() + child.indent_str.len(),
                                new_prefix: format!("{}{}", child.quote, c_new_indent),
                            },
                        );
                    }
                }
                // 顶层有序项退回段落后，后续剩余有序项形成新列表，从 1. 重新编号
                if cur.kind == Some(ListItemKind::Ordered) && ol_style == OrderedListStyle::Increment
                {
                    let mut next_n = 1u64;
                    let mut j = sub_end + 1;
                    while j < lines.len() {
                        let sib = &lines[j];
                        if sib.in_literal {
                            break;
                        }
                        if sib.is_blank {
                            j += 1;
                            continue;
                        }
                        if sib.quote != cur.quote || sib.indent_cols < cur.indent_cols {
                            break;
                        }
                        if sib.indent_cols > cur.indent_cols {
                            j += 1;
                            continue;
                        }
                        if sib.kind != Some(ListItemKind::Ordered)
                            || sib.delimiter != cur.delimiter
                        {
                            break;
                        }
                        let s_old_len = sib.quote.len() + sib.indent_str.len() + sib.marker.len();
                        let s_new_marker =
                            format_ordered_marker(next_n, sib.delimiter, &sib.marker, opts);
                        if s_new_marker != sib.marker {
                            let s_new_content_col =
                                indent_columns_cm_from(sib.indent_cols, &s_new_marker);
                            rewrites.insert(
                                j,
                                PrefixRewrite {
                                    old_prefix_len: s_old_len,
                                    new_prefix: format!(
                                        "{}{}{}",
                                        sib.quote, sib.indent_str, s_new_marker
                                    ),
                                },
                            );
                            if s_new_content_col > sib.content_col {
                                pad_subtree_if_needed(&lines, j, s_new_content_col, &mut rewrites);
                            }
                        }
                        next_n = next_n.saturating_add(1);
                        j += 1;
                    }
                }
            }
        }
        return apply_prefix_rewrites(text, &lines, sel, &rewrites);
    }

    // 引用行反缩进：剥离最内层 `>` 前缀（支持多行）
    let mut rewrites = BTreeMap::new();
    let any_quoted = (first..=last).any(|i| !lines[i].in_literal && !lines[i].quote.is_empty());
    if any_quoted {
        for idx in first..=last {
            let l = &lines[idx];
            if l.in_literal || l.quote.is_empty() {
                continue;
            }
            let orig = &text[l.start..l.end];
            if let Some(gt_rel) = orig[..l.quote.len()].rfind('>') {
                let mut strip_end = gt_rel + 1;
                if strip_end < l.quote.len() {
                    let ws = orig[strip_end..l.quote.len()]
                        .bytes()
                        .take_while(|b| matches!(b, b' ' | b'\t'))
                        .count();
                    strip_end += ws;
                }
                rewrites.insert(
                    idx,
                    PrefixRewrite {
                        old_prefix_len: strip_end,
                        new_prefix: orig[..gt_rel].to_owned(),
                    },
                );
            }
        }
        return apply_prefix_rewrites(text, &lines, sel, &rewrites);
    }

    // 普通段落/标题前导空白反缩进（剥离 1 个 `\t` 或至多 2 个空格）
    for idx in first..=last {
        let l = &lines[idx];
        if l.in_literal || l.is_blank {
            continue;
        }
        let orig = &text[l.start..l.end];
        let removed = if orig.starts_with('\t') {
            1
        } else {
            orig.bytes().take(2).take_while(|&b| b == b' ').count()
        };
        if removed > 0 {
            rewrites.insert(
                idx,
                PrefixRewrite {
                    old_prefix_len: removed,
                    new_prefix: String::new(),
                },
            );
        }
    }
    apply_prefix_rewrites(text, &lines, sel, &rewrites)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quote_indent_and_markers() {
        let bullet = parse_prefix("- 甲").unwrap();
        assert_eq!(bullet.marker, "- ");
        assert_eq!(bullet.content, 2);
        assert!(!bullet.ordered);
        assert!(bullet.has_content);

        let ordered = parse_prefix("  12) 乙").unwrap();
        assert_eq!(ordered.indent, "  ");
        assert_eq!(ordered.marker, "12) ");
        assert!(ordered.ordered);
        assert_eq!(ordered.number, Some(12));
        assert_eq!(ordered.delimiter, ')');

        let quote = parse_prefix("> > - 丙").unwrap();
        assert_eq!(quote.quote, "> > ");
        assert_eq!(quote.marker, "- ");
        assert_eq!(quote.content, 6);

        assert!(parse_prefix("普通段落").is_none());
        assert!(parse_prefix("    ").is_none());
    }

    #[test]
    fn continuation_keeps_level_and_bumps_ordered_number() {
        assert_eq!(
            continuation("- 甲"),
            Some(Continuation::Prefix("- ".into()))
        );
        assert_eq!(
            continuation("1. 甲"),
            Some(Continuation::Prefix("2. ".into()))
        );
        assert_eq!(
            continuation("> 9) 甲"),
            Some(Continuation::Prefix("> 10) ".into()))
        );
        // 引用内的列表要同时保留引用前缀。
        assert_eq!(
            continuation("> - 甲"),
            Some(Continuation::Prefix("> - ".into()))
        );
    }

    #[test]
    fn empty_item_exits_list_but_keeps_quote() {
        assert_eq!(continuation("- "), Some(Continuation::Exit(String::new())));
        assert_eq!(continuation("1. "), Some(Continuation::Exit(String::new())));
        assert_eq!(
            continuation("> > "),
            Some(Continuation::Exit("> > ".into()))
        );
        assert_eq!(continuation("普通段落"), None);
    }

    #[test]
    fn indent_helpers_only_touch_list_lines() {
        assert_eq!(indent_step("- 甲"), 2);
        assert_eq!(indent_step("1. 甲"), 3);
        assert_eq!(indent_line("- 甲", 100, 2), Some((100, "  ".into())));
        // 引用前缀之后的缩进才是列表层级，不能插到 `>` 前面。
        assert_eq!(indent_line("> - 甲", 0, 2), Some((2, "  ".into())));
        assert_eq!(dedent_line("  - 甲", 0, 2), Some((0, 2)));
        assert_eq!(dedent_line("- 甲", 0, 2), None);
        assert_eq!(indent_line("普通段落", 0, 2), None);
    }

    #[test]
    fn renumber_rewrites_following_siblings_only() {
        let text = "1. 甲\n1. 乙\n1. 丙\n\n1. 丁\n";
        let (span, rebuilt) = renumber(text, 0).expect("应重排连续项");
        assert_eq!(&text[span], "1. 甲\n1. 乙\n1. 丙");
        assert_eq!(rebuilt, "1. 甲\n2. 乙\n3. 丙");

        // 已经连续时不做改动。
        assert_eq!(renumber("1. 甲\n2. 乙\n", 0), None);
        // 无序列表不重排。
        assert_eq!(renumber("- 甲\n- 乙\n", 0), None);
    }

    #[test]
    fn renumber_stops_at_nesting_change() {
        let text = "1. 甲\n   1. 子\n1. 乙\n";
        let (span, rebuilt) = renumber(text, 0).unwrap();
        // 只改同级项，嵌套子项原样保留。
        assert_eq!(&text[span.clone()], text.trim_end());
        assert_eq!(rebuilt, "1. 甲\n   1. 子\n2. 乙");
    }

    #[test]
    fn indent_preview_matches_typora_matrix_verbatim() {
        // 9 组预览样例逐字对齐本地 Typora 1.14.9 Preferences.js。
        assert_eq!(
            indent_preview_text(IndentSize::Tab, false),
            "> Quote\n- List item\n\t1. sub-bullet\n\t\tline2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Tab, true),
            "> Quote\n- List item\n\t1. sub-bullet\n\t\tline2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Auto, false),
            "> Quote\n- List item\n  1. sub-bullet\n     line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Spaces2, false),
            "> Quote\n- List item\n  1. sub-bullet\n     line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Spaces3, false),
            "> Quote\n- List item\n   1. sub-bullet\n      line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Spaces4, false),
            "> Quote\n- List item\n    1. sub-bullet\n        line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Spaces5, false),
            "> Quote\n- List item\n     1. sub-bullet\n          line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Auto, true),
            "> Quote\n- List item\n  1. sub-bullet\n     line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Spaces2, true),
            "> Quote\n- List item\n  1. sub-bullet\n     line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Spaces3, true),
            ">  Quote\n-  List item\n   1. sub-bullet\n      line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Spaces4, true),
            ">   Quote\n-   List item\n    1.  sub-bullet\n        line2"
        );
        assert_eq!(
            indent_preview_text(IndentSize::Spaces5, true),
            ">    Quote\n-    List item\n     1.   sub-bullet\n          line2"
        );
    }

    #[test]
    fn indent_options_format_prefixes_tab_and_pretty_continuation() {
        let s4_pretty = IndentOptions {
            size: IndentSize::Spaces4,
            pretty: true,
        };
        assert_eq!(format_quote_prefix(s4_pretty), ">   ");
        assert_eq!(format_ul_prefix(s4_pretty), "-   ");
        assert_eq!(format_ol_prefix(1, '.', s4_pretty), "1.  ");
        assert_eq!(format_task_prefix(false, s4_pretty), "-   [ ] ");
        assert_eq!(format_task_prefix(true, s4_pretty), "-   [x] ");

        let tab_opts = IndentOptions {
            size: IndentSize::Tab,
            pretty: true,
        };
        assert_eq!(format_quote_prefix(tab_opts), "> ");
        assert_eq!(format_ul_prefix(tab_opts), "- ");
        assert_eq!(format_ol_prefix(1, '.', tab_opts), "1. ");
        assert_eq!(indent_line_with("- 甲", 0, tab_opts), Some((0, "\t".into())));
        assert_eq!(dedent_line_with("\t- 甲", 0, tab_opts), Some((0, 1)));
        assert_eq!(indent_line_with("> - 甲", 0, s4_pretty), Some((2, "    ".into())));
        assert_eq!(dedent_line_with(">     - 甲", 0, s4_pretty), Some((2, 4)));

        // parse_prefix 支持 pretty_indent 的多空格引用与列表标记；列表前仅消费 `>` 后单空格以保证缩进可逆。
        let pretty_q = parse_prefix(">   -   [ ] 任务").unwrap();
        assert_eq!(pretty_q.quote, "> ");
        assert_eq!(pretty_q.indent, "  ");
        assert_eq!(pretty_q.marker, "-   ");
        assert_eq!(&">   -   [ ] 任务"[pretty_q.content..], "[ ] 任务");
        let pretty_plain_q = parse_prefix(">   引用").unwrap();
        assert_eq!(pretty_plain_q.quote, "> ");
        assert_eq!(pretty_plain_q.indent, "  ");
        assert_eq!(&">   引用"[pretty_plain_q.content..], "引用");

        assert_eq!(
            continuation_with("1.  首项", s4_pretty),
            Some(Continuation::Prefix("2.  ".into()))
        );
        assert_eq!(
            continuation_with("-   首项", s4_pretty),
            Some(Continuation::Prefix("-   ".into()))
        );
    }

    #[test]
    fn plan_list_indent_guards_first_item_and_adapts_parent_marker_width() {
        let opts = IndentOptions::default(); // Spaces2
        // 首项按 Tab 返回空编辑，绝不插入空格变成代码块
        let first_ul = "- 甲";
        let edit = plan_list_indent(
            first_ul,
            Selection::caret(2),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        assert_eq!(edit.replacement, "");
        assert_eq!(edit.selection, Selection::caret(2));

        // Spaces2 设置下对 `2. 乙` 按 Tab 自动缩进 3 空格，并重排 `3. 丙` 为 `2. 丙`
        let ol = "1. 甲\n2. 乙\n3. 丙";
        let at_b = ol.find('乙').unwrap();
        let edit = plan_list_indent(
            ol,
            Selection::caret(at_b),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut applied = ol.to_owned();
        applied.replace_range(edit.range, &edit.replacement);
        assert_eq!(applied, "1. 甲\n   1. 乙\n2. 丙");

        // `10. ` 宽 4 列时自动缩进 4 空格
        let ol10 = "10. 十\n11. 十一";
        let at_11 = ol10.find("十一").unwrap();
        let edit = plan_list_indent(
            ol10,
            Selection::caret(at_11),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut applied10 = ol10.to_owned();
        applied10.replace_range(edit.range, &edit.replacement);
        assert_eq!(applied10, "10. 十\n    1. 十一");
    }

    #[test]
    fn plan_list_indent_single_line_promotes_direct_children_and_selection_moves_subtree() {
        let opts = IndentOptions::default();
        // 1. 单行光标停在带子项的条目按 Tab（对齐 Typora 1.14.9 模块 60）：
        //    仅缩进当前项，原直接子列表留在原层级成为其兄弟。
        let single_ul = "- a\n- b\n  - sub";
        let at_b = single_ul.find('b').unwrap();
        let edit_ul = plan_list_indent(
            single_ul,
            Selection::caret(at_b),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_ul = single_ul.to_owned();
        out_ul.replace_range(edit_ul.range, &edit_ul.replacement);
        assert_eq!(out_ul, "- a\n  - b\n  - sub");

        // 同类有序直接子项留在原层级成为兄弟时自动顺延编号
        let single_ol = "1. 父\n   1. 子一\n2. 待缩进\n   1. 原孙一\n   2. 原孙二\n3. 后续";
        let at_ol = single_ol.find("待缩进").unwrap();
        let edit_ol = plan_list_indent(
            single_ol,
            Selection::caret(at_ol),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_ol = single_ol.to_owned();
        out_ol.replace_range(edit_ol.range, &edit_ol.replacement);
        assert_eq!(
            out_ol,
            "1. 父\n   1. 子一\n   2. 待缩进\n   3. 原孙一\n   4. 原孙二\n2. 后续"
        );

        // 2. 框选跨越当前项与子项按 Tab：整棵子树同步右移，保持父子关系。
        let same = "1. 父\n   1. 子一\n2. 待缩进\n   - 孙子\n3. 后续";
        let sel_start = same.find("待缩进").unwrap();
        let sel_end = same.find("孙子").unwrap() + "孙子".len();
        let edit = plan_list_indent(
            same,
            Selection {
                anchor: sel_start,
                head: sel_end,
            },
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out = same.to_owned();
        out.replace_range(edit.range, &edit.replacement);
        assert_eq!(out, "1. 父\n   1. 子一\n   2. 待缩进\n      - 孙子\n2. 后续");

        // 异类子列表（父下已有有序子项，当前为无序项）：保留自身类型独立成子列表
        let mixed = "- 父\n  1. 有序子\n- 无序兄弟";
        let at_m = mixed.find("无序兄弟").unwrap();
        let edit = plan_list_indent(
            mixed,
            Selection::caret(at_m),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_m = mixed.to_owned();
        out_m.replace_range(edit.range, &edit.replacement);
        assert_eq!(out_m, "- 父\n  1. 有序子\n  - 无序兄弟");

        // 任务与普通无序混排保持独立类型
        let task_mixed = "- 父\n  - 普通子\n- [ ] 任务兄弟";
        let at_t = task_mixed.find("任务兄弟").unwrap();
        let edit = plan_list_indent(
            task_mixed,
            Selection::caret(at_t),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_t = task_mixed.to_owned();
        out_t.replace_range(edit.range, &edit.replacement);
        assert_eq!(out_t, "- 父\n  - 普通子\n  - [ ] 任务兄弟");
    }

    #[test]
    fn renumber_widening_9_to_10_pads_child_indents_and_commonmark_tab_clamps() {
        // 1. 有序列表进位 9. → 10. 时同步补齐其子项缩进，防止子项脱离父级
        let mut src = String::new();
        for i in 1..=9 {
            src.push_str(&format!("{i}. item {i}\n"));
        }
        src.push_str("   - child of 9\n     - grand of 9\n");
        let (span, rebuilt) = renumber_following(
            &format!("1. inserted\n{src}"),
            "1. inserted".len(),
            &parse_prefix("1. inserted").unwrap(),
            2,
        )
        .expect("应重排 2..=10 并补齐第 10 项子项缩进");
        let full = format!("1. inserted\n{src}");
        let mut applied = full.clone();
        applied.replace_range(span, &rebuilt);
        assert!(applied.contains("10. item 9\n    - child of 9\n      - grand of 9"));
        let md = crate::Markdown::parse(&applied);
        let child_pos = applied.find("- child of 9").unwrap();
        assert_eq!(md.item_depth(child_pos), 2, "进位后子项仍须保持 2 级嵌套");

        // 2. Tab 模式下大编号父项（100. 内容列 5）：单 \t 仅 4 列不足，应补齐为 \t\t（8 列 <= 5+3）
        let tab_opts = IndentOptions {
            size: IndentSize::Tab,
            pretty: false,
        };
        let ol100 = "100. 百\n101. 下一项";
        let at_next = ol100.find("下一项").unwrap();
        let edit = plan_list_indent(
            ol100,
            Selection::caret(at_next),
            tab_opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out100 = ol100.to_owned();
        out100.replace_range(edit.range, &edit.replacement);
        assert_eq!(out100, "100. 百\n\t\t1. 下一项");
        let md100 = crate::Markdown::parse(&out100);
        assert_eq!(md100.item_depth(out100.find("1. 下一项").unwrap()), 2);

        // 3. Spaces5 下 `- ` 内容列为 2，子项缩进钳制在 5 列（<= 2+3），不会变成缩进代码块
        let s5 = IndentOptions {
            size: IndentSize::Spaces5,
            pretty: false,
        };
        let ul = "- a\n- b";
        let edit5 = plan_list_indent(
            ul,
            Selection::caret(ul.find('b').unwrap()),
            s5,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out5 = ul.to_owned();
        out5.replace_range(edit5.range, &edit5.replacement);
        assert_eq!(out5, "- a\n     - b");
        let md5 = crate::Markdown::parse(&out5);
        assert!(md5.code_blocks.is_empty(), "Spaces5 缩进不得误成缩进代码块");
        assert_eq!(md5.item_depth(out5.find("- b").unwrap()), 2);
    }

    #[test]
    fn deep_empty_list_and_empty_task_items_indent_and_outdent_cleanly() {
        let opts = IndentOptions::default();
        // 构造 8 层空任务项（含无尾随空格与带尾随空格），往返 Tab / Shift+Tab 保持光标在标记之后。
        let mut doc = String::from("- [ ] root\n");
        for depth in 1..=7 {
            doc.push_str(&"  ".repeat(depth));
            doc.push_str(&format!("- [ ] L{depth}\n"));
        }
        doc.push_str(&"  ".repeat(7));
        doc.push_str("- [ ] ");
        let caret = doc.len();
        let ind = plan_list_indent(
            &doc,
            Selection::caret(caret),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut after_ind = doc.clone();
        after_ind.replace_range(ind.range, &ind.replacement);
        assert!(after_ind.ends_with(&format!("{}- [ ] ", "  ".repeat(8))));
        assert_eq!(ind.selection.head, after_ind.len());

        let out = plan_list_outdent(&after_ind, ind.selection, opts, OrderedListStyle::Increment)
            .unwrap();
        let mut back = after_ind.clone();
        back.replace_range(out.range, &out.replacement);
        assert_eq!(back, doc);
        assert_eq!(out.selection.head, back.len());

        // 无尾随空格的空任务项 `- [ ]` 同样支持 Tab / Shift+Tab
        let bare = "- [ ] a\n- [ ]";
        let ind_bare = plan_list_indent(
            bare,
            Selection::caret(bare.len()),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_bare = bare.to_owned();
        out_bare.replace_range(ind_bare.range, &ind_bare.replacement);
        assert_eq!(out_bare, "- [ ] a\n  - [ ]");
        assert_eq!(ind_bare.selection.head, out_bare.len());
    }

    #[test]
    fn plan_list_indent_paragraph_after_list_becomes_continuation() {
        let opts = IndentOptions::default();
        let text = "1. 第一项\n\n续段正文";
        let at = text.find("续段").unwrap();
        let edit = plan_list_indent(
            text,
            Selection::caret(at),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out = text.to_owned();
        out.replace_range(edit.range, &edit.replacement);
        assert_eq!(out, "1. 第一项\n\n   续段正文");
    }

    #[test]
    fn plan_list_outdent_lifts_subtree_renumbers_and_exits_top_level() {
        let opts = IndentOptions::default();
        // 嵌套有序项 Shift+Tab：抬升至父级并接续编号，原后续同级兄弟成为其子项从 1. 起算
        let nested = "1. 父\n   1. 子一\n      - 孙子\n   2. 子二\n2. 外层二";
        let at = nested.find("子一").unwrap();
        let edit = plan_list_outdent(
            nested,
            Selection::caret(at),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out = nested.to_owned();
        out.replace_range(edit.range, &edit.replacement);
        assert_eq!(out, "1. 父\n2. 子一\n   - 孙子\n   1. 子二\n3. 外层二");

        // 顶层任务项 Shift+Tab：剥离标记与复选框退回普通段落
        let top_task = "- [ ] 任务项\n  - 子项";
        let edit = plan_list_outdent(
            top_task,
            Selection::caret(6),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out_top = top_task.to_owned();
        out_top.replace_range(edit.range, &edit.replacement);
        assert_eq!(out_top, "任务项\n- 子项");

        // 纯引用行 Shift+Tab：剥离一层 `> `
        let quote = "> 引用正文";
        let edit = plan_list_outdent(
            quote,
            Selection::caret(2),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out_q = quote.to_owned();
        out_q.replace_range(edit.range, &edit.replacement);
        assert_eq!(out_q, "引用正文");
    }
}
