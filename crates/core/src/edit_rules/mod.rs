//! 编辑计划的区间、光标和选区统一使用 UTF-8 字节偏移。

mod code_indent;
mod enter;
mod erase;
mod format;
mod inline;
mod paste;
mod wrapped_block;

#[cfg(test)]
mod wrapped_block_tests;

pub use code_indent::auto_indent_code_block;
pub use enter::{EnterMode, plan_enter, plan_enter_mode, plan_enter_with};
pub use erase::{
    plan_backspace, plan_delete, plan_erase, plan_erase_with, plan_erase_word_with,
    plan_selection_erase,
};
pub use format::{
    FormatCmd, is_in_literal_or_hr, plan_format, plan_format_in_source_with, plan_format_with,
    span_contains_caret,
};
pub use inline::{
    empty_paragraph_trailing_separator, plain_text_slice, plan_paste, plan_paste_in_prose,
    plan_paste_in_prose_with, plan_text_input, plan_text_input_with, strip_inline_format_slice,
};
pub use paste::{
    ContainerPrefix, PasteMode, container_prefix_at, is_in_inline_code_or_math,
    is_url_paste_allowed, plan_convert_indented_code_to_fenced, plan_paste_with_context,
    prefix_multiline_for_container, sanitize_clipboard_text, strip_container_prefixes_in_range,
};
pub use wrapped_block::{
    display_math_body_range, is_wrapped_block_boundary_selection, plan_empty_wrapped_block_at,
    plan_wrapped_block_selection_edit,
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

/// 在线性 `k - 1` 空段模型下，连续空行后的输入天然保留上方可见空段，不再需要插入 `\` 硬换行锚点。
pub fn soft_break_hard_break_anchor(_text: &str, _range: &Span) -> Option<usize> {
    None
}

/// 在非空块起点 `block_start` 上方插入一个严格可见的空段（对齐线性 `k - 1` 可见空段模型）。
pub(super) fn plan_visible_blank_paragraph_before(
    text: &str,
    block_start: usize,
    nl: &str,
) -> EditPlan {
    let (at_bof, blank_before) = count_blank_lines_before(text, block_start);
    if blank_before == 0 {
        let caret = if at_bof {
            block_start
        } else {
            block_start + nl.len()
        };
        edit(block_start..block_start, format!("{nl}{nl}"), caret)
    } else {
        let caret = if at_bof {
            block_start.saturating_sub(nl.len())
        } else {
            block_start
        };
        edit(block_start..block_start, nl, caret)
    }
}

/// 在空行（含 `Shift+Enter` 产生的隐藏软换行空行）上按 `Enter` 时，按单换行步进严格新增 1 个可见空段。
pub(super) fn plan_visible_blank_line_enter(
    text: &str,
    start: usize,
    line_raw_end: usize,
    _at: usize,
    nl: &str,
) -> EditPlan {
    let (at_bof, blank_before) = count_blank_lines_before(text, start);
    let (at_eof, blank_after) = count_blank_lines_after(text, line_raw_end);
    // 全空文档 `""` 或仅含单换行 `"\n"`（光标在 L0）时，首按回车扩展为 `"\n\n"`（2 个可见空段，光标落 L1）。
    if at_bof && at_eof && blank_before == 0 && blank_after <= 1 {
        return edit(start..text.len(), format!("{nl}{nl}"), start + nl.len());
    }
    // 全空文档末隐藏行（如 `""` 按 Shift+Enter 得 `"\n"` 后光标在 L1）或文首隐藏分隔行（`"\na"` 的 L0）：
    // 补 1 个换行并让当前行直接升为可见空段。
    if at_bof
        && blank_after == 0
        && ((at_eof && blank_before >= 1) || (!at_eof && blank_before == 0))
    {
        return edit(start..line_raw_end, nl, start);
    }
    // 其余场景（文末/段间/多空段内）清除行内多余空白并追加 1 个换行，严格 +1 个可见空段。
    edit(start..line_raw_end, nl, start + nl.len())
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
