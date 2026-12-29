//! 列表与引用的单一规范行模型、任务复选框解析、CommonMark 列宽计算与文档结构索引。

use std::collections::BTreeMap;
use std::ops::Range;

use crate::document::Selection;
use crate::markdown::{OrderedListStyle, UnorderedListStyle};

pub(crate) type Span = Range<usize>;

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

/// 任务列表复选框元数据（`[ ] ` / `[x] ` / `[X] ` 或裸 `[ ]` / `[x]` / `[X]`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskMarker {
    /// 是否为已勾选态（`[x]` / `[X]`）。
    pub checked: bool,
    /// 复选框后是否紧跟空白分隔（有空白时 `byte_len == 4`，裸复选框为 `3`）。
    pub has_trailing_space: bool,
    /// 相对 `LinePrefix::content` 的字节长度（3 或 4）。
    pub byte_len: usize,
}

/// 解析位于无序列表标记之后的任务复选框（`[ ] ` / `[x] ` / `[X] ` / 裸 `[ ]` / `[x]` / `[X]`）。
pub fn parse_task_marker(body: &str) -> Option<TaskMarker> {
    let bytes = body.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'[' || bytes[2] != b']' {
        return None;
    }
    let checked = match bytes[1] {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    if bytes.len() == 3 {
        return Some(TaskMarker {
            checked,
            has_trailing_space: false,
            byte_len: 3,
        });
    }
    if matches!(bytes[3], b' ' | b'\t') {
        return Some(TaskMarker {
            checked,
            has_trailing_space: true,
            byte_len: 4,
        });
    }
    None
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
    /// 列表/引用标记之后的正文起点（相对行首字节偏移，不含任务复选框，保持 API 向后兼容）。
    pub content: usize,
    /// 标记之后是否还有非空白内容。
    pub has_content: bool,
    /// 若为无序任务列表项，携带一等公民任务复选框信息。
    pub task: Option<TaskMarker>,
}

impl LinePrefix {
    /// 返回跳过任务复选框后的真实正文起始字节偏移（相对行首）。
    #[inline]
    pub fn body_start(&self) -> usize {
        self.content + self.task.map_or(0, |t| t.byte_len)
    }

    /// 判断当前列表项正文是否为空（含空任务项 `- [ ] ` / `- [ ]`）。
    #[inline]
    pub fn is_empty_item(&self, line: &str) -> bool {
        !self.marker.is_empty()
            && line
                .get(self.body_start()..)
                .is_none_or(|rest| rest.trim().is_empty())
    }

    /// 返回行首引用层级数（`>` 字符个数）。
    #[inline]
    pub fn quote_depth(&self) -> usize {
        quote_depth_of(&self.quote)
    }

    /// 用 CommonMark 展开列表标记中的 Tab，将续行对齐到正文起始列。
    pub fn item_continuation_indent(&self, opts: IndentOptions) -> String {
        let quote_col = indent_columns_cm(&self.quote);
        let indent_col = indent_columns_cm_from(quote_col, &self.indent);
        let content_col = indent_columns_cm_from(indent_col, &self.marker);
        let mut continuation = format!("{}{}", self.quote, self.indent);
        let tab_col = indent_columns_cm_from(indent_col, "\t");
        if opts.size.is_tab() && self.indent.contains('\t') && tab_col <= content_col {
            continuation.push('\t');
            continuation.push_str(&" ".repeat(content_col - tab_col));
        } else {
            continuation.push_str(&" ".repeat(content_col - indent_col));
        }
        continuation
    }

    /// 返回列表项语义类型（纯引用行返回 `None`）。
    #[inline]
    pub fn item_kind(&self) -> Option<ListItemKind> {
        if self.marker.is_empty() {
            None
        } else if self.ordered {
            Some(ListItemKind::Ordered)
        } else if self.task.is_some() {
            Some(ListItemKind::Task)
        } else {
            Some(ListItemKind::Unordered)
        }
    }
}

/// 回车后的行为。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Continuation {
    /// 继续同一层级：插入换行后接该前缀。
    Prefix(String),
    /// 空项回车：整行替换成该前缀，即退出列表但保留引用。
    Exit(String),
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

/// 列表项在当前层级中的位置分类（供退格级联决定：前驱空兄弟删除、解包或转前驱子段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ListItemPosition {
    TopFirst,
    NestedFirst,
    NonFirst {
        prev_content_indent: String,
        /// 前驱同级兄弟是否为无子树的空列表项（对齐 Typora `v()` 优先删除空兄弟项）。
        prev_is_empty_leaf: bool,
    },
}

/// 计算字符串中 `>` 引用标记的层数。
#[inline]
pub fn quote_depth_of(s: &str) -> usize {
    s.bytes().filter(|&b| b == b'>').count()
}

/// 判断一行（不含换行符）是否为纯引用空行（至少含一个 `>` 且其余全为空白）。
#[inline]
pub fn is_pure_quote_blank_line(line: &str) -> bool {
    let mut has_gt = false;
    for b in line.bytes() {
        if b == b'>' {
            has_gt = true;
        } else if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            return false;
        }
    }
    has_gt
}

/// 剥离行首至多 `n` 层 `>` 引用前缀（用于检测引用内的围栏代码等结构）。
fn strip_leading_quotes(line: &str) -> (usize, &str) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut depth = 0;
    loop {
        let start = i;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'>' {
            depth += 1;
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            continue;
        }
        return (depth, &line[start..]);
    }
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
    let rest = &line[i..];
    let task = if !marker.is_empty() && !ordered {
        parse_task_marker(rest)
    } else {
        None
    };
    let has_content = !rest.trim().is_empty();
    Some(LinePrefix {
        quote,
        indent,
        marker,
        ordered,
        number,
        delimiter,
        content: i,
        has_content,
        task,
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
    if !prefix.has_content || prefix.is_empty_item(line) {
        return Some(Continuation::Exit(prefix.quote));
    }
    let marker = if prefix.ordered {
        let next_num = match ol_style {
            OrderedListStyle::Increment => prefix.number.unwrap_or(1).saturating_add(1),
            OrderedListStyle::FixedOne => 1,
        };
        format_ordered_marker(next_num, prefix.delimiter, &prefix.marker, opts)
    } else {
        prefix.marker.clone()
    };
    Some(Continuation::Prefix(format!(
        "{}{}{}",
        prefix.quote, prefix.indent, marker
    )))
}

/// 按给定编号、分隔符与既有标记格式化新的有序列表标记。
pub(crate) fn format_ordered_marker(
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

/// 按 CommonMark 4 列制表位规则，从起始列 `cols` 推进计算字符串 `s` 结束后的列号。
pub(crate) fn indent_columns_cm_from(mut cols: usize, s: &str) -> usize {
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
pub fn indent_columns_cm(s: &str) -> usize {
    indent_columns_cm_from(0, s)
}

/// 为父项 `parent` 计算合法的 CommonMark 直接子项缩进，保证 `parent.content_col <= cols <= parent.content_col + 3`。
pub(crate) fn compute_child_indent(parent: &DocLine, opts: IndentOptions) -> (String, usize) {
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

/// 按 CommonMark 4 列制表位剥离行首至多 `target_cols` 个视觉列的前导空白。
pub(crate) fn strip_leading_cols(indent: &str, target_cols: usize) -> usize {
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
pub(crate) fn adjust_indent_by_delta(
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

/// 判断去掉首尾空白后的行是否为 ATX 标题或水平分割线。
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

/// 规范化的单行文档模型（供重排、缩进、结构操作与可见性规整共用）。
#[derive(Clone, Debug)]
pub(crate) struct DocLine {
    /// 行首绝对字节偏移。
    pub(crate) start: usize,
    /// 不含 `\r`/`\n` 的内容结束字节偏移。
    pub(crate) end: usize,
    /// 含可选 `\r`、不含 `\n` 的结束字节偏移。
    pub(crate) raw_end: usize,
    /// 位于围栏代码块或 YAML Front Matter 内部。
    pub(crate) in_literal: bool,
    /// 顶层裸空白行（`quote_depth == 0` 且无缩进内容）。
    pub(crate) is_blank: bool,
    /// 引用内裸空白分隔行（`quote_depth > 0` 且 `>` 后无缩进内容）。
    pub(crate) is_quote_blank: bool,
    /// 列表项内的纯缩进空续行/空子段（如 `"  "` 或 `">   "`），归属列表项内部而非顶层块间隔。
    pub(crate) is_indented_blank: bool,
    /// 行首引用前缀（含每级后的空白）。
    pub(crate) quote: String,
    /// 行首引用层数（`>` 个数）。
    pub(crate) quote_depth: usize,
    /// 引用前缀之后、列表标记之前的缩进串。
    pub(crate) indent_str: String,
    /// 缩进的 CommonMark 视觉列宽。
    pub(crate) indent_cols: usize,
    /// 列表标记（含尾随空白），非列表行为空。
    pub(crate) marker: String,
    pub(crate) kind: Option<ListItemKind>,
    pub(crate) task: Option<TaskMarker>,
    pub(crate) ordered_num: Option<u64>,
    pub(crate) delimiter: char,
    /// 跳过任务复选框后的真实正文起点（相对行首字节偏移）。
    pub(crate) body_byte: usize,
    /// 列表内容起点相对引用前缀后的视觉列宽（供续段与子项对齐）。
    pub(crate) content_col: usize,
    pub(crate) is_heading_or_rule: bool,
}

impl DocLine {
    #[inline]
    pub(crate) fn is_item(&self) -> bool {
        self.kind.is_some()
    }

    /// 判断列表项正文是否为空（含空任务项）。
    #[inline]
    pub(crate) fn is_empty_item(&self, text: &str) -> bool {
        self.is_item()
            && text
                .get(self.start + self.body_byte..self.end)
                .is_none_or(|rest| rest.trim().is_empty())
    }

    /// 判断本行在指定 `quote_depth` 下是否属于空行/引用分隔空行。
    #[inline]
    pub(crate) fn is_gap_for(&self, quote_depth: usize) -> bool {
        if quote_depth == 0 {
            self.is_blank
        } else {
            self.is_quote_blank && self.quote_depth == quote_depth
        }
    }

    /// 判断两行是否处于同一引用层级。
    #[inline]
    pub(crate) fn same_quote(&self, other: &DocLine) -> bool {
        self.quote_depth == other.quote_depth
    }

    /// 返回按 `quote` 字段规范化后的引用行前缀（确保尾部有空格，供可见空引用行使用）。
    pub(crate) fn normalized_quote_prefix(&self) -> String {
        normalize_quote_prefix(&self.quote)
    }

    /// 返回按 `quote` 字段生成的纯引用分隔行（去掉尾随空格，如 `"> "` -> `">"`）。
    pub(crate) fn quote_sep(&self) -> String {
        self.quote.trim_end().to_owned()
    }
}

/// 将引用前缀规整为适合可见空引用行的前缀（确保末尾至少带一个空格）。
pub(crate) fn normalize_quote_prefix(quote: &str) -> String {
    if quote.is_empty() {
        return String::new();
    }
    if quote.ends_with([' ', '\t']) {
        quote.to_owned()
    } else {
        format!("{quote} ")
    }
}

/// 从多级引用前缀剥离最内层一层 `>`（如 `"> > "` → `"> "`，`"> "` → `""`）。
pub(crate) fn strip_innermost_quote(quote: &str) -> String {
    let Some(last_gt) = quote.rfind('>') else {
        return String::new();
    };
    let outer = &quote[..last_gt];
    if outer.trim().is_empty() {
        String::new()
    } else {
        normalize_quote_prefix(outer)
    }
}

/// 文档级列表结构视图：解析全文档行表并提供松散列表感知的树形查询原语。
pub(crate) struct ListDoc<'a> {
    pub(crate) text: &'a str,
    pub(crate) lines: Vec<DocLine>,
}

/// 判断单行（不含换行）是否为顶层 0 缩进非列表、非引用、非空白的硬块边界（如标题、普通段落、表格、分割线）。
#[inline]
fn is_hard_list_window_boundary(line: &str) -> bool {
    let trimmed_cr = line.strip_suffix('\r').unwrap_or(line);
    let Some(&first) = trimmed_cr.as_bytes().first() else {
        return false;
    };
    if matches!(first, b' ' | b'\t' | b'>' | b'`' | b'~') {
        return false;
    }
    parse_prefix(trimmed_cr).is_none()
}

/// 零堆分配扫描 `text[..limit]` 的 FrontMatter 与围栏代码块状态，供局部窗口精确继承 `in_literal`。
fn track_literal_state_prefix(
    text: &str,
    limit: usize,
) -> (Option<usize>, usize, Option<(usize, char, usize)>) {
    let fm_end_line = crate::markdown::front_matter_bounds(text).map(|(_, close_start)| {
        text[..close_start].bytes().filter(|&b| b == b'\n').count()
    });
    let mut in_fence: Option<(usize, char, usize)> = None;
    let mut line_idx = 0usize;
    for raw in text[..limit].split_inclusive('\n') {
        let in_fm = fm_end_line.is_some_and(|e| line_idx <= e);
        if !in_fm {
            let no_nl = raw.strip_suffix('\n').unwrap_or(raw);
            let no_cr = no_nl.strip_suffix('\r').unwrap_or(no_nl);
            let bytes = no_cr.as_bytes();
            if in_fence.is_some()
                || matches!(bytes.first(), Some(b'`' | b'~' | b' ' | b'\t' | b'>'))
            {
                let (q_depth, after_q) = strip_leading_quotes(no_cr);
                if let Some((f_qdepth, _, _)) = in_fence
                    && f_qdepth > 0
                    && q_depth < f_qdepth
                {
                    in_fence = None;
                }
                let trimmed = after_q.trim_start_matches([' ', '\t']);
                if let Some(ch) = trimmed.chars().next().filter(|c| matches!(c, '`' | '~')) {
                    let lead_ws = indent_columns_cm(&after_q[..after_q.len() - trimmed.len()]);
                    if lead_ws <= 3 {
                        let count = trimmed.chars().take_while(|&c| c == ch).count();
                        if count >= 3 {
                            match in_fence {
                                None => in_fence = Some((q_depth, ch, count)),
                                Some((f_qdepth, open_ch, open_count))
                                    if f_qdepth == q_depth
                                        && open_ch == ch
                                        && count >= open_count
                                        && trimmed[count..].trim().is_empty() =>
                                {
                                    in_fence = None;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        line_idx += 1;
    }
    (fm_end_line, line_idx, in_fence)
}

impl<'a> ListDoc<'a> {
    /// 解析文档行表（识别 FrontMatter、顶层与引用内围栏代码块、引用层与列表/任务前缀）。
    pub(crate) fn parse(text: &'a str) -> Self {
        let fm_end_line = crate::markdown::front_matter_bounds(text).map(|(_, close_start)| {
            text[..close_start].bytes().filter(|&b| b == b'\n').count()
        });
        Self::parse_slice_from(text, 0, text.len(), fm_end_line, 0, None)
    }

    /// 局部窗口解析：在大文档中仅围绕 `focus` 向上/向下扩展至当前连续列表/引用块边界，
    /// 保留与全量 `parse` 完全一致的绝对字节偏移和围栏/FrontMatter 状态，消除大文档数万行 `DocLine` 分配。
    pub(crate) fn parse_around(text: &'a str, focus: Range<usize>) -> Self {
        const WINDOW_THRESHOLD_BYTES: usize = 8 * 1024;
        if text.len() <= WINDOW_THRESHOLD_BYTES {
            return Self::parse(text);
        }
        let bytes = text.as_bytes();
        let focus_start = focus.start.min(text.len());
        let focus_end = focus.end.clamp(focus_start, text.len());

        let first_line_start = bytes[..focus_start]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |p| p + 1);
        let last_line_end = bytes[focus_end..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(text.len(), |p| focus_end + p + 1);

        let mut win_start = first_line_start;
        let mut blank_run = 0usize;
        while win_start > 0 {
            let prev_end = win_start - 1;
            let prev_start = bytes[..prev_end]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |p| p + 1);
            let line = &text[prev_start..prev_end];
            win_start = prev_start;
            if line.trim().is_empty() {
                blank_run += 1;
                if blank_run >= 4 {
                    break;
                }
            } else {
                blank_run = 0;
                if is_hard_list_window_boundary(line) {
                    break;
                }
            }
        }

        let mut win_end = last_line_end;
        let mut fwd_blanks = 0usize;
        while win_end < text.len() {
            let next_nl = bytes[win_end..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(text.len(), |p| win_end + p);
            let line = &text[win_end..next_nl];
            win_end = if next_nl < text.len() {
                next_nl + 1
            } else {
                text.len()
            };
            if line.trim().is_empty() {
                fwd_blanks += 1;
                if fwd_blanks >= 4 {
                    break;
                }
            } else {
                fwd_blanks = 0;
                if is_hard_list_window_boundary(line) {
                    break;
                }
            }
        }

        let (fm_end_line, start_line_idx, in_fence) = track_literal_state_prefix(text, win_start);
        Self::parse_slice_from(
            text,
            win_start,
            win_end,
            fm_end_line,
            start_line_idx,
            in_fence,
        )
    }

    fn parse_slice_from(
        text: &'a str,
        win_start: usize,
        win_end: usize,
        fm_end_line: Option<usize>,
        start_line_idx: usize,
        mut in_fence: Option<(usize, char, usize)>,
    ) -> Self {
        let mut lines = Vec::new();
        let mut pos = win_start;
        let mut line_idx = start_line_idx;

        for raw in text[win_start..win_end].split_inclusive('\n') {
            let no_nl = raw.strip_suffix('\n').unwrap_or(raw);
            let no_cr = no_nl.strip_suffix('\r').unwrap_or(no_nl);
            let raw_end = pos + no_nl.len();
            let end = pos + no_cr.len();
            let in_fm = fm_end_line.is_some_and(|e| line_idx <= e);
            let mut in_literal = in_fm;

            if !in_fm {
                let (q_depth, after_q) = strip_leading_quotes(no_cr);
                // 若正在引用内围栏代码块中，遇到更浅引用层或空行时自动闭合围栏。
                if let Some((f_qdepth, _, _)) = in_fence
                    && f_qdepth > 0
                    && q_depth < f_qdepth
                {
                    in_fence = None;
                }
                let trimmed = after_q.trim_start_matches([' ', '\t']);
                let lead_ws = indent_columns_cm(&after_q[..after_q.len() - trimmed.len()]);
                let fence_ch = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
                if let Some(ch) = fence_ch
                    && lead_ws <= 3
                {
                    let count = trimmed.chars().take_while(|&c| c == ch).count();
                    if count >= 3 {
                        match in_fence {
                            None => {
                                in_literal = true;
                                in_fence = Some((q_depth, ch, count));
                            }
                            Some((f_qdepth, open_ch, open_count))
                                if f_qdepth == q_depth
                                    && open_ch == ch
                                    && count >= open_count
                                    && trimmed[count..].trim().is_empty() =>
                            {
                                in_literal = true;
                                in_fence = None;
                            }
                            _ => {
                                in_literal = true;
                            }
                        }
                    } else if in_fence.is_some() {
                        in_literal = true;
                    }
                } else if in_fence.is_some() {
                    in_literal = true;
                }
            }

            let is_blank = no_cr.is_empty();
            let is_top_indented_blank =
                !in_literal && !is_blank && no_cr.bytes().all(|b| b == b' ' || b == b'\t');
            let line = if in_literal || is_blank {
                DocLine {
                    start: pos,
                    end,
                    raw_end,
                    in_literal,
                    is_blank,
                    is_quote_blank: false,
                    is_indented_blank: false,
                    quote: String::new(),
                    quote_depth: 0,
                    indent_str: String::new(),
                    indent_cols: 0,
                    marker: String::new(),
                    kind: None,
                    task: None,
                    ordered_num: None,
                    delimiter: '.',
                    body_byte: 0,
                    content_col: 0,
                    is_heading_or_rule: false,
                }
            } else if is_top_indented_blank {
                let ws_cols = indent_columns_cm(no_cr);
                DocLine {
                    start: pos,
                    end,
                    raw_end,
                    in_literal: false,
                    is_blank: false,
                    is_quote_blank: false,
                    is_indented_blank: true,
                    quote: String::new(),
                    quote_depth: 0,
                    indent_str: no_cr.to_owned(),
                    indent_cols: ws_cols,
                    marker: String::new(),
                    kind: None,
                    task: None,
                    ordered_num: None,
                    delimiter: '.',
                    body_byte: no_cr.len(),
                    content_col: ws_cols,
                    is_heading_or_rule: false,
                }
            } else if let Some(pre) = parse_prefix(no_cr) {
                let q_depth = pre.quote_depth();
                let cols = indent_columns_cm(&pre.indent);
                if !pre.marker.is_empty() {
                    let kind = pre.item_kind();
                    let content_col = indent_columns_cm_from(cols, &pre.marker);
                    let body_byte = pre.body_start();
                    DocLine {
                        start: pos,
                        end,
                        raw_end,
                        in_literal: false,
                        is_blank: false,
                        is_quote_blank: false,
                        is_indented_blank: false,
                        quote: pre.quote,
                        quote_depth: q_depth,
                        indent_str: pre.indent,
                        indent_cols: cols,
                        marker: pre.marker,
                        kind,
                        task: pre.task,
                        ordered_num: pre.number,
                        delimiter: pre.delimiter,
                        body_byte,
                        content_col,
                        is_heading_or_rule: false,
                    }
                } else {
                    let after_q = &no_cr[pre.quote.len()..];
                    let ws_only = after_q.trim().is_empty();
                    let is_indented_blank = q_depth > 0 && ws_only && !after_q.is_empty();
                    let is_quote_blank = q_depth > 0 && ws_only && after_q.is_empty();
                    let ws_len = after_q
                        .bytes()
                        .take_while(|b| matches!(b, b' ' | b'\t'))
                        .count();
                    let ws_str = after_q[..ws_len].to_owned();
                    let ws_cols = indent_columns_cm(&ws_str);
                    let hr = !ws_only && is_heading_or_rule_line(&after_q[ws_len..]);
                    DocLine {
                        start: pos,
                        end,
                        raw_end,
                        in_literal: false,
                        is_blank: false,
                        is_quote_blank,
                        is_indented_blank,
                        quote: pre.quote,
                        quote_depth: q_depth,
                        indent_str: ws_str,
                        indent_cols: ws_cols,
                        marker: String::new(),
                        kind: None,
                        task: None,
                        ordered_num: None,
                        delimiter: '.',
                        body_byte: pre.content,
                        content_col: ws_cols,
                        is_heading_or_rule: hr,
                    }
                }
            } else {
                let ws_len = no_cr
                    .bytes()
                    .take_while(|b| matches!(b, b' ' | b'\t'))
                    .count();
                let ws_str = no_cr[..ws_len].to_owned();
                let ws_cols = indent_columns_cm(&ws_str);
                let hr = is_heading_or_rule_line(&no_cr[ws_len..]);
                DocLine {
                    start: pos,
                    end,
                    raw_end,
                    in_literal: false,
                    is_blank: false,
                    is_quote_blank: false,
                    is_indented_blank: false,
                    quote: String::new(),
                    quote_depth: 0,
                    indent_str: ws_str,
                    indent_cols: ws_cols,
                    marker: String::new(),
                    kind: None,
                    task: None,
                    ordered_num: None,
                    delimiter: '.',
                    body_byte: ws_len,
                    content_col: ws_cols,
                    is_heading_or_rule: hr,
                }
            };

            lines.push(line);
            pos += raw.len();
            line_idx += 1;
        }

        if win_end == text.len() && (text.is_empty() || text.ends_with('\n')) {
            lines.push(DocLine {
                start: text.len(),
                end: text.len(),
                raw_end: text.len(),
                in_literal: in_fence.is_some(),
                is_blank: true,
                is_quote_blank: false,
                is_indented_blank: false,
                quote: String::new(),
                quote_depth: 0,
                indent_str: String::new(),
                indent_cols: 0,
                marker: String::new(),
                kind: None,
                task: None,
                ordered_num: None,
                delimiter: '.',
                body_byte: 0,
                content_col: 0,
                is_heading_or_rule: false,
            });
        }

        Self { text, lines }
    }

    #[inline]
    pub(crate) fn line_at_offset(&self, offset: usize) -> usize {
        self.lines
            .partition_point(|l| l.start <= offset)
            .saturating_sub(1)
            .min(self.lines.len().saturating_sub(1))
    }

    /// 判断候选非空行是否属于 `parent` 列表项的子树（嵌套子项或缩进续行）。
    #[inline]
    pub(crate) fn is_subtree_member(parent: &DocLine, cand: &DocLine) -> bool {
        if cand.in_literal || cand.is_blank || cand.is_quote_blank {
            return false;
        }
        cand.same_quote(parent) && cand.indent_cols > parent.indent_cols
    }

    /// 返回列表项 `item` 的子树末行索引（跨 1~2 个隐藏松散分隔行，遇可见空段 `>= 3` 断开）。
    pub(crate) fn subtree_end(&self, item: usize) -> usize {
        let parent = &self.lines[item];
        let qd = parent.quote_depth;
        let mut last = item;
        let mut i = item + 1;
        while i < self.lines.len() {
            let cur = &self.lines[i];
            if cur.in_literal {
                break;
            }
            if cur.is_gap_for(qd) {
                let mut j = i;
                while j < self.lines.len() && self.lines[j].is_gap_for(qd) {
                    j += 1;
                }
                let gap_len = j - i;
                // 3 行及以上连续空行/引用分隔行包含可见空段，终止子树归属。
                if gap_len < 3 && j < self.lines.len() && Self::is_subtree_member(parent, &self.lines[j]) {
                    last = j;
                    i = j + 1;
                    continue;
                }
                break;
            }
            if Self::is_subtree_member(parent, cur) {
                last = i;
                i += 1;
            } else {
                break;
            }
        }
        last
    }

    /// 查找与 `item` 同引用层、同缩进列宽的前驱兄弟列表项（跨 1~2 个隐藏分隔行，遇可见空段断开）。
    pub(crate) fn find_prev_sibling(&self, item: usize) -> Option<usize> {
        let cur = &self.lines[item];
        let qd = cur.quote_depth;
        let mut i = item;
        let mut gap_run = 0usize;
        while i > 0 {
            i -= 1;
            let prev = &self.lines[i];
            if prev.in_literal {
                return None;
            }
            if prev.is_gap_for(qd) {
                gap_run += 1;
                if gap_run >= 3 {
                    return None;
                }
                continue;
            }
            gap_run = 0;
            if !prev.same_quote(cur) {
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
            return None;
        }
        None
    }

    /// 查找包裹 `item` 的最近父级列表项（同引用层且 `indent_cols < item.indent_cols`，
    /// 允许跳过缩进更浅的非列表续段并同步收窄最小缩进阈值，遇 0 缩进非列表行或可见空段断开）。
    pub(crate) fn find_parent_item(&self, item: usize) -> Option<usize> {
        let cur = &self.lines[item];
        if cur.indent_cols == 0 {
            return None;
        }
        let qd = cur.quote_depth;
        let mut min_cols = cur.indent_cols;
        let mut i = item;
        let mut gap_run = 0usize;
        while i > 0 {
            i -= 1;
            let prev = &self.lines[i];
            if prev.in_literal {
                return None;
            }
            if prev.is_gap_for(qd) {
                gap_run += 1;
                if gap_run >= 3 {
                    return None;
                }
                continue;
            }
            gap_run = 0;
            if !prev.same_quote(cur) {
                return None;
            }
            if prev.indent_cols < min_cols {
                if prev.is_item() {
                    return Some(i);
                }
                if prev.indent_cols == 0 {
                    return None;
                }
                min_cols = prev.indent_cols;
            }
        }
        None
    }

    /// 查找某行（列表项自身或其缩进续行）所属的最近列表项索引。
    pub(crate) fn owning_item(&self, idx: usize) -> Option<usize> {
        let cur = self.lines.get(idx)?;
        if cur.in_literal || cur.is_blank || cur.is_quote_blank {
            return None;
        }
        if cur.is_item() {
            return Some(idx);
        }
        if cur.indent_cols == 0 {
            return None;
        }
        self.find_parent_item(idx)
    }

    /// 查找包含 `idx` 的最外层一级列表项（`indent_cols == 0` 且同引用层）。
    pub(crate) fn enclosing_level1_item(&self, idx: usize) -> Option<usize> {
        let mut cur = self.owning_item(idx)?;
        while let Some(parent) = self.find_parent_item(cur) {
            cur = parent;
        }
        Some(cur)
    }

    /// 查找前驱兄弟 `prev_sib` 子树末尾的直接子列表尾段信息：`(缩进串, 缩进列宽, 列表类型, 分隔符, 末项编号)`。
    pub(crate) fn tail_direct_sublist(
        &self,
        prev_sib: usize,
    ) -> Option<(String, usize, ListItemKind, char, Option<u64>)> {
        let sub_end = self.subtree_end(prev_sib);
        if sub_end <= prev_sib {
            return None;
        }
        let parent = &self.lines[prev_sib];
        let parent_cols = parent.indent_cols;
        let qd = parent.quote_depth;
        let min_child_cols = self.lines[prev_sib + 1..=sub_end]
            .iter()
            .filter(|l| l.is_item() && l.quote_depth == qd && l.indent_cols > parent_cols)
            .map(|l| l.indent_cols)
            .min()?;
        let mut last_item: Option<&DocLine> = None;
        for l in &self.lines[prev_sib + 1..=sub_end] {
            if l.is_gap_for(qd) {
                continue;
            }
            if l.quote_depth == qd && l.indent_cols == min_child_cols {
                if l.is_item() {
                    last_item = Some(l);
                } else {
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

    /// 定位 `idx` 所在同层连续列表的起止行范围（松散列表感知：跨 1~2 行隐藏空行，遇可见空段断开，
    /// 且末尾包含最后一个同级项的完整子树，确保尾项子列表一并参与缩进同步或提升）。
    pub(crate) fn contiguous_list_span(&self, idx: usize) -> (usize, usize) {
        let cur = &self.lines[idx];
        if !cur.is_item() {
            return (idx, idx);
        }
        let qd = cur.quote_depth;
        let target_cols = cur.indent_cols;

        let mut first_item = idx;
        let mut scan = idx;
        let mut gap_run = 0usize;
        while scan > 0 {
            scan -= 1;
            let prev = &self.lines[scan];
            if prev.in_literal {
                break;
            }
            if prev.is_gap_for(qd) {
                gap_run += 1;
                if gap_run >= 3 {
                    break;
                }
                continue;
            }
            gap_run = 0;
            if !prev.same_quote(cur) {
                break;
            }
            if prev.indent_cols > target_cols {
                continue;
            }
            if prev.indent_cols == target_cols && prev.is_item() {
                first_item = scan;
                continue;
            }
            break;
        }

        let mut last_item = idx;
        let mut scan = idx + 1;
        let mut gap_run = 0usize;
        while scan < self.lines.len() {
            let next = &self.lines[scan];
            if next.in_literal {
                break;
            }
            if next.is_gap_for(qd) {
                gap_run += 1;
                if gap_run >= 3 {
                    break;
                }
                scan += 1;
                continue;
            }
            gap_run = 0;
            if !next.same_quote(cur) {
                break;
            }
            if next.indent_cols > target_cols {
                scan += 1;
                continue;
            }
            if next.indent_cols == target_cols && next.is_item() {
                last_item = scan;
                scan += 1;
                continue;
            }
            break;
        }

        let last_line = self.subtree_end(last_item);
        (first_item, last_line)
    }

    /// 定位列表项 `item_idx` 自身非列表续行的末行索引（停在首个嵌套子列表项或更浅行之前）。
    pub(crate) fn own_continuation_end(&self, item_idx: usize) -> usize {
        self.own_continuation_end_from(item_idx, item_idx)
    }

    /// 从 `from_line` 出发，在 `owner_idx` 子树范围内向后定位自身非列表续行的末行索引
    ///（停在首个嵌套子列表项或子树边界之前）。
    pub(crate) fn own_continuation_end_from(&self, owner_idx: usize, from_line: usize) -> usize {
        let qd = self.lines[owner_idx].quote_depth;
        let sub_end = self.subtree_end(owner_idx);
        let mut last_own = from_line;
        let mut i = from_line + 1;
        while i <= sub_end {
            let l = &self.lines[i];
            if l.is_gap_for(qd) {
                let mut j = i;
                while j <= sub_end && self.lines[j].is_gap_for(qd) {
                    j += 1;
                }
                if j <= sub_end && !self.lines[j].is_item() {
                    last_own = j;
                    i = j + 1;
                    continue;
                }
                break;
            }
            if !l.is_item() {
                last_own = i;
                i += 1;
            } else {
                break;
            }
        }
        last_own
    }

    /// 定位包含 `idx` 的连续同层引用块行区间 `quote_first..quote_end`（每行均满足 `quote_depth >= depth`）。
    pub(crate) fn quote_block_bounds(&self, idx: usize, depth: usize) -> (usize, usize) {
        if depth == 0 {
            return (0, self.lines.len());
        }
        let mut first = idx;
        while first > 0
            && !self.lines[first - 1].is_blank
            && self.lines[first - 1].quote_depth >= depth
        {
            first -= 1;
        }
        let mut end = idx + 1;
        while end < self.lines.len()
            && !self.lines[end].is_blank
            && self.lines[end].quote_depth >= depth
        {
            end += 1;
        }
        (first, end)
    }

    /// 判断 `line_idx` 是否位于所属列表项 `owner_idx` 的第 1 个段落内
    ///（用于精准区分“第 1 段软换行续行”与“第 2+ 松散子段落”）。
    pub(crate) fn is_first_paragraph_in_item(&self, owner_idx: usize, line_idx: usize) -> bool {
        if line_idx < owner_idx || line_idx >= self.lines.len() {
            return false;
        }
        if line_idx == owner_idx {
            return true;
        }
        let qd = self.lines[owner_idx].quote_depth;
        !(owner_idx + 1..line_idx).any(|i| {
            let l = &self.lines[i];
            l.is_gap_for(qd) || l.is_indented_blank || l.is_item() || l.in_literal
        })
    }

    /// 判断 `line_idx` 是否位于当前 `quote_depth` 引用块的第 1 个子块首行
    ///（仅首段首行按 `Backspace` 解除一层引用，第 2+ 段首行与软换行续行均合并回上行并留在引用内）。
    pub(crate) fn is_first_paragraph_in_quote(&self, line_idx: usize, quote_depth: usize) -> bool {
        if quote_depth == 0 || line_idx >= self.lines.len() {
            return false;
        }
        let (q_first, _) = self.quote_block_bounds(line_idx, quote_depth);
        if line_idx == q_first {
            return true;
        }
        line_idx == q_first + 1 && self.lines[q_first].is_gap_for(quote_depth)
    }

    /// 判断纯空引用行 `> ` 是否为紧贴上方非空同层引用段落的软换行空行（由 `Shift+Enter` 产生），
    /// 区别于真正独立的空引用段（如 `> a\n>\n> ` 或孤立 `> `）。
    pub(crate) fn is_quote_soft_break_blank(&self, line_idx: usize) -> bool {
        let Some(cur) = self.lines.get(line_idx) else {
            return false;
        };
        if line_idx == 0 || cur.in_literal || !cur.is_quote_blank || cur.quote_depth == 0 {
            return false;
        }
        let prev = &self.lines[line_idx - 1];
        !prev.in_literal
            && !prev.is_blank
            && !prev.is_quote_blank
            && !prev.is_indented_blank
            && !prev.is_item()
            && prev.quote_depth == cur.quote_depth
    }

    /// 统一计算列表项 `owner_idx` 子段落/续行的源文前缀（含引用前缀与 CommonMark 正文列缩进）。
    pub(crate) fn list_item_child_indent(&self, owner_idx: usize, opts: IndentOptions) -> String {
        let owner = &self.lines[owner_idx];
        let raw = &self.text[owner.start..owner.end];
        if let Some(pre) = parse_prefix(raw)
            && !pre.marker.is_empty()
        {
            return pre.item_continuation_indent(opts);
        }
        format!("{}{}", owner.quote, " ".repeat(owner.content_col))
    }
}

/// 单行前缀改写记录：把 `line.start..line.start + old_prefix_len` 替换为 `new_prefix`。
#[derive(Clone, Debug)]
pub(crate) struct PrefixRewrite {
    pub(crate) old_prefix_len: usize,
    pub(crate) new_prefix: String,
}

/// 同级有序列表的层级键（引用深度 + 缩进列宽 + 编号分隔符）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OrderedLevel {
    pub(crate) quote_depth: usize,
    pub(crate) indent_cols: usize,
    pub(crate) delimiter: char,
}

impl OrderedLevel {
    #[inline]
    pub(crate) const fn new(quote_depth: usize, indent_cols: usize, delimiter: char) -> Self {
        Self {
            quote_depth,
            indent_cols,
            delimiter,
        }
    }

    /// 判断有序列表项 `cand` 是否与本层级同引用深、同缩进列、同编号分隔符。
    #[inline]
    pub(crate) fn matches(self, cand: &DocLine) -> bool {
        !cand.in_literal
            && cand.kind == Some(ListItemKind::Ordered)
            && cand.quote_depth == self.quote_depth
            && cand.indent_cols == self.indent_cols
            && cand.delimiter == self.delimiter
    }

    /// 判断非空行是否属于本有序层级的嵌套子树（同引用层且缩进严格更深）。
    #[inline]
    pub(crate) fn contains_subtree(self, cand: &DocLine) -> bool {
        !cand.in_literal
            && !cand.is_blank
            && !cand.is_quote_blank
            && cand.quote_depth == self.quote_depth
            && cand.indent_cols > self.indent_cols
    }
}

/// 列表编号与缩进样式参数（合并透传给重排与缩进子程序）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListStyle {
    pub(crate) indent: IndentOptions,
    pub(crate) ol_style: OrderedListStyle,
}

impl ListStyle {
    #[inline]
    pub(crate) const fn new(indent: IndentOptions, ol_style: OrderedListStyle) -> Self {
        Self { indent, ol_style }
    }
}

/// 列表改写共用的格式化上下文（缩进配置、有序编号策略与行尾换行符）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ListFormatCtx<'a> {
    pub(crate) style: ListStyle,
    pub(crate) nl: &'a str,
}

impl<'a> ListFormatCtx<'a> {
    #[inline]
    pub(crate) const fn new(
        indent: IndentOptions,
        ol_style: OrderedListStyle,
        nl: &'a str,
    ) -> Self {
        Self {
            style: ListStyle::new(indent, ol_style),
            nl,
        }
    }
}

/// 将按行收集的前缀改写合并为单次最小区间 `ListEdit`，并精准映射选区锚点与光标。
pub(crate) fn apply_prefix_rewrites(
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

/// 判定给定行首偏移的列表项在当前层级中的位置（供退格级联规则使用）。
pub(crate) fn classify_list_item_position(
    text: &str,
    line_start: usize,
    opts: IndentOptions,
) -> Option<ListItemPosition> {
    let doc = ListDoc::parse_around(text, line_start..line_start);
    let idx = doc.line_at_offset(line_start);
    let line = doc.lines.get(idx)?;
    if line.in_literal || !line.is_item() {
        return None;
    }
    if let Some(prev) = doc.find_prev_sibling(idx) {
        let prev_content_indent = if opts.size.is_tab() && doc.lines[prev].indent_str.contains('\t')
        {
            compute_child_indent(&doc.lines[prev], opts).0
        } else {
            " ".repeat(doc.lines[prev].content_col)
        };
        let prev_is_empty_leaf =
            doc.lines[prev].is_empty_item(text) && doc.subtree_end(prev) == prev;
        Some(ListItemPosition::NonFirst {
            prev_content_indent,
            prev_is_empty_leaf,
        })
    } else if doc.find_parent_item(idx).is_some() {
        Some(ListItemPosition::NestedFirst)
    } else {
        Some(ListItemPosition::TopFirst)
    }
}
