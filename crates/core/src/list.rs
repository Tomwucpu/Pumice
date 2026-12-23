//! 列表与引用的行首结构，以及回车续写、编号重排、缩进调整这类纯文本规则。
//!
//! 这些规则只依赖一行源文，与渲染和窗口无关，因此放在 core 里单测。
//! 桌面层只负责把结果落成一次编辑（`replace_with_selection`），不重复实现语法判断。

use std::ops::Range;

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
    let same = |prefix: &LinePrefix| {
        prefix.ordered
            && prefix.quote == first.quote
            && prefix.indent == first.indent
            && prefix.delimiter == first.delimiter
    };
    let start = line_bounds(text, first_line).start;
    let end = line_bounds(text, last_line).end;
    let newline = if text[end..].starts_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut rebuilt = String::with_capacity(end - start);
    let mut number = Some(start_number);
    let mut changed = false;
    for index in first_line..=last_line {
        if index > first_line {
            rebuilt.push_str(newline);
        }
        let bounds = line_bounds(text, index);
        let line_text = &text[bounds.clone()];
        let Some(prefix) = parse_prefix(line_text).filter(|prefix| same(prefix)) else {
            // 嵌套项、其它层级与普通文本原样保留，也不推进编号。
            rebuilt.push_str(line_text);
            continue;
        };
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
        rebuilt.push_str(&line_text[..digits_start]);
        rebuilt.push_str(&value.to_string());
        rebuilt.push_str(&line_text[digits_start + digits..]);
        number = Some(value.saturating_add(1));
    }
    changed.then_some((start..end, rebuilt))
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
    let same = |prefix: &LinePrefix| {
        prefix.ordered
            && prefix.quote == first.quote
            && prefix.indent == first.indent
            && prefix.delimiter == first.delimiter
    };
    let nested = |prefix: &LinePrefix| {
        prefix.quote == first.quote && prefix.indent.len() > first.indent.len()
    };
    let head_bounds = line_bounds(text, next_line);
    match parse_prefix(text[head_bounds].trim_end_matches('\r')) {
        Some(prefix) if same(&prefix) || nested(&prefix) => {}
        _ => return None,
    }
    let mut last_line = next_line;
    while last_line + 1 < total {
        let bounds = line_bounds(text, last_line + 1);
        match parse_prefix(text[bounds].trim_end_matches('\r')) {
            Some(prefix) if same(&prefix) || nested(&prefix) => last_line += 1,
            _ => break,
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
    let first = parse_prefix(&text[head.clone()])?;
    if !first.ordered {
        return None;
    }
    let same = |prefix: &LinePrefix| {
        prefix.ordered
            && prefix.quote == first.quote
            && prefix.indent == first.indent
            && prefix.delimiter == first.delimiter
    };
    // 更深的项属于父项的子树：跟着父项纳入替换区间，但不参与父级编号。
    let nested = |prefix: &LinePrefix| {
        prefix.quote == first.quote && prefix.indent.len() > first.indent.len()
    };

    let mut first_line = line;
    while first_line > 0 {
        let bounds = line_bounds(text, first_line - 1);
        match parse_prefix(&text[bounds]) {
            Some(prefix) if same(&prefix) => first_line -= 1,
            _ => break,
        }
    }
    let total = text.bytes().filter(|b| *b == b'\n').count() + 1;
    let mut last_line = line;
    while last_line + 1 < total {
        let bounds = line_bounds(text, last_line + 1);
        match parse_prefix(&text[bounds]) {
            Some(prefix) if same(&prefix) => last_line += 1,
            Some(prefix) if nested(&prefix) => last_line += 1,
            _ => break,
        }
    }

    let start_number = parse_prefix(&text[line_bounds(text, first_line)]).and_then(|p| p.number)?;
    renumber_span(text, first_line, last_line, &first, start_number)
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
}
