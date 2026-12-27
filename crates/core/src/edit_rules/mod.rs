//! 编辑计划的区间、光标和选区统一使用 UTF-8 字节偏移。

mod code_indent;
mod enter;
mod erase;
mod format;
mod inline;

pub use code_indent::auto_indent_code_block;
pub use enter::{plan_enter, plan_enter_with};
pub use erase::{plan_backspace, plan_delete, plan_erase, plan_erase_with, plan_erase_word_with};
pub use format::{FormatCmd, is_in_literal_or_hr, plan_format, plan_format_with, span_contains_caret};
pub use inline::{
    plain_text_slice, plan_paste, plan_paste_in_prose, plan_paste_in_prose_with, plan_text_input,
    plan_text_input_with,
};

use crate::{
    HeadingStyle, IndentOptions, LinePrefix, OrderedListStyle, Selection, Span, UnorderedListStyle,
    list::renumber_following,
};

/// 新文件的默认换行符。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
}

impl LineEnding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }
}

/// 确定当前文档的有效换行符：已有换行符优先保持，单行/空白文档采用默认换行符。
pub fn effective_newline(text: &str, default: LineEnding) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else if text.contains('\n') {
        "\n"
    } else {
        default.as_str()
    }
}

/// 编辑器输入与自动配对选项（对齐 Typora 1.14.9 默认策略）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditOptions {
    /// 自动配对括号和引号（默认开，对齐 Typora `noPairingMatch: false`）。
    pub auto_pair_brackets: bool,
    /// 自动配对 Markdown 行内符号（默认关，对齐 Typora `autoPairExtendSymbol: false`）。
    pub auto_pair_markdown: bool,
    /// 联动行内公式开关（决定 `$` 是否参与选区包裹与 Markdown 自动配对）。
    pub inline_math: bool,
    /// 中文全角标点兼容（默认开，支持 `···`/`》`/`【】`/`【TOC】`/`———`）。
    pub remap_cjk_punctuation: bool,
    /// 默认缩进大小与对齐选项（对齐 Typora `indentSize` + `prettyIndent`）。
    pub indent: IndentOptions,
    /// 新文件的默认换行符（`Default` 为 `Lf` 以保持现有纯单测预期；存储层默认 `Crlf`）。
    pub default_line_ending: LineEnding,
    /// 严格模式（插入或转换块级元素时自动补齐空行分隔）。
    pub strict_mode: bool,
    /// 标题生成样式。
    pub heading_style: HeadingStyle,
    /// 无序列表标记样式。
    pub ul_style: UnorderedListStyle,
    /// 有序列表编号策略。
    pub ol_style: OrderedListStyle,
    /// 代码块缩进宽度（2–5，默认 4）。
    pub code_indent_size: u8,
    /// Shift+Tab 自动调整代码块所选行缩进。
    pub shift_tab_auto_indent: bool,
    /// Markdown 围栏回车锁定时的默认代码块语言。
    pub default_code_lang_markdown: Option<String>,
    /// 菜单/快捷键/工具栏插入代码块时的默认代码块语言。
    pub default_code_lang_menubar: Option<String>,
}

impl EditOptions {
    /// Markdown 符号自动配对受括号配对开关约束（关闭括号配对时自动失效）。
    pub const fn effective_auto_pair_markdown(&self) -> bool {
        self.auto_pair_brackets && self.auto_pair_markdown
    }
}

impl Default for EditOptions {
    fn default() -> Self {
        Self {
            auto_pair_brackets: true,
            auto_pair_markdown: false,
            inline_math: false,
            remap_cjk_punctuation: true,
            indent: IndentOptions::default(),
            default_line_ending: LineEnding::Lf,
            strict_mode: false,
            heading_style: HeadingStyle::Atx,
            ul_style: UnorderedListStyle::Dash,
            ol_style: OrderedListStyle::Increment,
            code_indent_size: 4,
            shift_tab_auto_indent: false,
            default_code_lang_markdown: None,
            default_code_lang_menubar: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EditPlan {
    pub range: Span,
    pub replacement: String,
    pub selection: Selection,
    pub expand_owner: Option<Span>,
}

pub(super) fn edit(range: Span, replacement: impl Into<String>, caret: usize) -> EditPlan {
    EditPlan {
        range,
        replacement: replacement.into(),
        selection: Selection::caret(caret),
        expand_owner: None,
    }
}

/// 返回不产生任何修改且完整保留当前选区的空编辑计划（避免误传非空 `selected` 造成删字或越界）。
pub(super) fn noop(sel: Selection) -> EditPlan {
    EditPlan {
        range: sel.head..sel.head,
        replacement: String::new(),
        selection: sel,
        expand_owner: None,
    }
}

pub(super) fn replace(range: Span, value: &str) -> EditPlan {
    let end = range.start + value.len();
    edit(range, value, end)
}

/// 判断紧随当前行 `line_end` 之后的下一行是否存在非空内容（用于决定锁定块或分割线后是否补空行分隔）。
pub(super) fn next_line_is_non_empty(text: &str, line_end: usize) -> bool {
    let rest = &text[line_end..];
    let Some(after_nl) = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')) else {
        return false;
    };
    let next_end = after_nl.find('\n').unwrap_or(after_nl.len());
    !after_nl[..next_end].trim().is_empty()
}

/// 统计位于 `line_start` 之前紧邻的连续空行数，以及该空行区间是否直抵文档起点。
pub(super) fn count_blank_lines_before(text: &str, line_start: usize) -> (bool, usize) {
    let mut cur = line_start;
    let mut count = 0usize;
    while cur > 0 {
        let before = &text[..cur];
        let before_nl = before
            .strip_suffix("\r\n")
            .or_else(|| before.strip_suffix('\n'))
            .unwrap_or(before);
        let prev_start = before_nl.rfind('\n').map_or(0, |i| i + 1);
        if !before_nl[prev_start..].trim().is_empty() {
            return (false, count);
        }
        count += 1;
        cur = prev_start;
    }
    (true, count)
}

/// 统计位于 `line_end` 之后紧邻的连续空行数，以及该空行区间是否直抵文档末尾。
pub(super) fn count_blank_lines_after(text: &str, line_end: usize) -> (bool, usize) {
    let mut rest = &text[line_end..];
    let mut count = 0usize;
    loop {
        let Some(after_nl) = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')) else {
            return (true, count);
        };
        let next_nl = after_nl.find('\n');
        let next_line = match next_nl {
            Some(pos) => &after_nl[..pos],
            None => after_nl,
        };
        if !next_line.trim().is_empty() {
            return (false, count);
        }
        count += 1;
        match next_nl {
            Some(pos) => rest = &after_nl[pos..],
            None => return (true, count),
        }
    }
}

/// 判断在活跃软换行空行上键入非空白正文前，是否需在上一行可见空段补入 `\`（CommonMark 硬换行）
/// 以避免 `A\n\n\nx` 被解析器与实时模式吞并成普通段落。
/// 返回上一空行的起始字节偏移（即 `\` 的插入位置）。
pub fn soft_break_hard_break_anchor(text: &str, range: &Span) -> Option<usize> {
    if !range.is_empty() {
        return None;
    }
    let at = range.start.min(text.len());
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[line_start..line_raw_end].trim_end_matches('\r');
    if !line.trim().is_empty() {
        return None;
    }
    // 跳过带前导缩进的列表空白续行。
    if !line.is_empty() {
        return None;
    }
    let (at_bof, blank_before) = count_blank_lines_before(text, line_start);
    if blank_before < 2 || blank_before % 2 != usize::from(at_bof) {
        return None;
    }
    let before_line = text[..line_start]
        .strip_suffix("\r\n")
        .or_else(|| text[..line_start].strip_suffix('\n'))?;
    let prev_start = before_line.rfind('\n').map_or(0, |i| i + 1);
    if !before_line[prev_start..].is_empty() {
        return None;
    }
    Some(prev_start)
}

/// 在非空块起点 `block_start` 上方插入一个严格可见的空段（对齐 `is_blank_line_visible_in_run` 奇偶性）。
pub(super) fn plan_visible_blank_paragraph_before(
    text: &str,
    block_start: usize,
    nl: &str,
) -> EditPlan {
    let (at_bof, blank_before) = count_blank_lines_before(text, block_start);
    let target_parity = usize::from(!at_bof);
    if blank_before % 2 == target_parity {
        edit(block_start..block_start, format!("{nl}{nl}"), block_start)
    } else {
        edit(
            block_start..block_start,
            format!("{nl}{nl}{nl}"),
            block_start + nl.len(),
        )
    }
}

/// 在空行（含 `Shift+Enter` 产生的隐藏软换行空行）上按 `Enter` 时，保证落点严格处于实时模式可见空段行。
pub(super) fn plan_visible_blank_line_enter(
    text: &str,
    start: usize,
    line_raw_end: usize,
    at: usize,
    nl: &str,
) -> EditPlan {
    let (at_bof, blank_before) = count_blank_lines_before(text, start);
    let (at_eof, blank_after) = count_blank_lines_after(text, line_raw_end);
    let target_parity = usize::from(!at_bof);
    let cur_visible = (blank_before % 2 == target_parity) && (at_eof || blank_after >= 1);
    let rest = &text[at..];
    if rest == nl {
        if cur_visible {
            // 文末空段后紧跟孤立单换行（如 `"\n"` 或 `"A\n\n\n"`）：规整为 `\n\n` 新增 1 个空段。
            return edit(at..text.len(), format!("{nl}{nl}"), at + 2 * nl.len());
        }
        // 光标位于隐藏分隔行且文末紧跟孤立单换行（如 `"A\n|\n"`）：直接规整到可见新段。
        return edit(start..text.len(), nl, start + nl.len());
    }
    let before_ins = if blank_before % 2 == target_parity {
        2
    } else {
        1
    };
    let after_ins = usize::from(!at_eof && blank_after == 0);
    let replacement = nl.repeat(before_ins + after_ins);
    let caret = start + before_ins * nl.len();
    edit(start..line_raw_end, replacement, caret)
}

pub(super) fn wrap(text: &str, sel: Selection, r: Span, a: &str, b: &str) -> EditPlan {
    let mut p = edit(
        r.clone(),
        format!("{a}{}{b}", &text[r.clone()]),
        r.start + a.len(),
    );
    p.selection = Selection {
        anchor: sel.anchor + a.len(),
        head: sel.head + a.len(),
    };
    p
}

/// 将续写或取消编号后的同级列表重排为一个替换，撤销时只恢复一次。
pub(super) fn apply_renumber_tail(
    text: &str,
    line_end: usize,
    prefix: &LinePrefix,
    number: u64,
    plan: &mut EditPlan,
) {
    if let Some((span, rebuilt)) = renumber_following(text, line_end, prefix, number) {
        plan.replacement.push_str(&text[plan.range.end..span.start]);
        plan.replacement.push_str(&rebuilt);
        plan.range.end = span.end;
    }
}
