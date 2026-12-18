//! 编辑计划的区间、光标和选区统一使用 UTF-8 字节偏移。

mod enter;
mod erase;
mod format;
mod inline;

pub use enter::{plan_enter, plan_enter_with};
pub use erase::{plan_backspace, plan_delete, plan_erase};
pub use format::{FormatCmd, is_in_literal_or_hr, plan_format, span_contains_caret};
pub use inline::{
    plain_text_slice, plan_paste, plan_paste_in_prose, plan_text_input, plan_text_input_with,
};

use crate::{LinePrefix, Selection, Span, list::renumber_following};

/// 编辑器输入与自动配对选项（对齐 Typora 1.14.9 默认策略）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditOptions {
    /// 自动配对括号和引号（默认开，对齐 Typora `noPairingMatch: false`）。
    pub auto_pair_brackets: bool,
    /// 自动配对 Markdown 行内符号（默认关，对齐 Typora `autoPairExtendSymbol: false`）。
    pub auto_pair_markdown: bool,
    /// 联动行内公式开关（决定 `$` 是否参与选区包裹与 Markdown 自动配对）。
    pub inline_math: bool,
    /// 中文全角标点兼容（默认开，支持 `···`/`》`/`【】`/`【TOC】`/`———`）。
    pub remap_cjk_punctuation: bool,
}

impl Default for EditOptions {
    fn default() -> Self {
        Self {
            auto_pair_brackets: true,
            auto_pair_markdown: false,
            inline_math: false,
            remap_cjk_punctuation: true,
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
