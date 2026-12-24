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

pub(super) fn replace(range: Span, value: &str) -> EditPlan {
    let end = range.start + value.len();
    edit(range, value, end)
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
