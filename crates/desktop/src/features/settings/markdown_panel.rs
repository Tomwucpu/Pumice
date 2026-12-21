//! Markdown 扩展语法与输入配对设置项渲染（单行构建器供分类视图与跨分组搜索视图共用）。

use std::time::Instant;

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div, px};
use pumice_storage::MathAutoNumbering;

use super::{SettingsEvent, SettingsView, catalog::SettingId};
use crate::ui::{SegmentedControl, SegmentedOption, SwitchRow, theme::ActiveTheme};

/// 根据 `SettingId` 渲染「Markdown」分组下的单项设置行。
pub(super) fn render_markdown_item(
    view: &SettingsView,
    id: SettingId,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let md = view.markdown;
    let entity = cx.entity();

    match id {
        SettingId::MdHighlight => SwitchRow::new(
            "md-highlight-switch",
            "高亮（例：==key==）",
            "使用 ==文本== 语法标记重点内容，开启后即时生效",
            view.ui
                .switch_progress("md-highlight-switch", md.enable_highlight),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "md-highlight-switch",
                        md.enable_highlight,
                        Instant::now(),
                        false,
                    );
                    this.markdown.enable_highlight = !this.markdown.enable_highlight;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::MdSuperscript => SwitchRow::new(
            "md-superscript-switch",
            "上标（例：X^2^）",
            "使用 ^内容^ 语法渲染上标（含词内上标），开启后即时生效",
            view.ui
                .switch_progress("md-superscript-switch", md.enable_superscript),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "md-superscript-switch",
                        md.enable_superscript,
                        Instant::now(),
                        false,
                    );
                    this.markdown.enable_superscript = !this.markdown.enable_superscript;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::MdSubscript => SwitchRow::new(
            "md-subscript-switch",
            "下标（例：H~2~O）",
            "使用 ~内容~ 语法渲染下标（含词内下标，不影响 ~~删除线~~），开启后即时生效",
            view.ui
                .switch_progress("md-subscript-switch", md.enable_subscript),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "md-subscript-switch",
                        md.enable_subscript,
                        Instant::now(),
                        false,
                    );
                    this.markdown.enable_subscript = !this.markdown.enable_subscript;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::MdInlineMath => SwitchRow::new(
            "md-inline-math-switch",
            "行内公式（$...$ 与 \\(...\\)）",
            "使用 $...$ 或 \\(...\\) 渲染行内 LaTeX；块级 $$、\\[...\\] 与 ```math 始终可用",
            view.ui
                .switch_progress("md-inline-math-switch", md.enable_inline_math),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "md-inline-math-switch",
                        md.enable_inline_math,
                        Instant::now(),
                        false,
                    );
                    this.markdown.enable_inline_math = !this.markdown.enable_inline_math;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::MdMathAutoNumbering => render_math_auto_numbering(md.auto_numbering_for_math, cx),

        SettingId::MdPhysicsPackage => SwitchRow::new(
            "md-physics-package-switch",
            "启用 physics 宏包（可能覆盖标准命令）",
            "启用 MathJax physics 扩展（如 \\dv、\\bra、\\ket），可能覆盖标准 \\div、\\Re 等命令",
            view.ui
                .switch_progress("md-physics-package-switch", md.allow_physics_conflict),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "md-physics-package-switch",
                        md.allow_physics_conflict,
                        Instant::now(),
                        false,
                    );
                    this.markdown.allow_physics_conflict = !this.markdown.allow_physics_conflict;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::MdAutoPairBrackets => SwitchRow::new(
            "md-auto-pair-brackets-switch",
            "自动配对括号和引号",
            "输入括号与引号时按语境自动补齐右侧符号并支持跳过右符号（如 don' 与单词前 ( 不误补）",
            view.ui
                .switch_progress("md-auto-pair-brackets-switch", md.auto_pair_brackets),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "md-auto-pair-brackets-switch",
                        md.auto_pair_brackets,
                        Instant::now(),
                        false,
                    );
                    this.markdown.auto_pair_brackets = !this.markdown.auto_pair_brackets;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::MdAutoPairMarkdown => SwitchRow::new(
            "md-auto-pair-markdown-switch",
            "自动配对 Markdown 符号",
            "输入 * / _ / ` / $ 时自动补齐闭合符号（默认关闭，第 3 个 ` 自动豁免以便输入代码块）",
            view.ui
                .switch_progress("md-auto-pair-markdown-switch", md.auto_pair_markdown),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "md-auto-pair-markdown-switch",
                        md.auto_pair_markdown,
                        Instant::now(),
                        false,
                    );
                    this.markdown.auto_pair_markdown = !this.markdown.auto_pair_markdown;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::MdRemapCjkPunctuation => SwitchRow::new(
            "md-remap-cjk-punctuation-switch",
            "中文标点兼容",
            "中文输入法下支持 ··· 建代码块、》 空格引用、- 【】 任务框、【TOC】 目录与 ——— 分割线",
            view.ui
                .switch_progress("md-remap-cjk-punctuation-switch", md.remap_cjk_punctuation),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "md-remap-cjk-punctuation-switch",
                        md.remap_cjk_punctuation,
                        Instant::now(),
                        false,
                    );
                    this.markdown.remap_cjk_punctuation = !this.markdown.remap_cjk_punctuation;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        _ => div().into_any_element(),
    }
}

fn render_math_auto_numbering(
    current: MathAutoNumbering,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let active_idx = match current {
        MathAutoNumbering::None => 0,
        MathAutoNumbering::Ams => 1,
        MathAutoNumbering::All => 2,
    };

    let mut seg = SegmentedControl::new("md-math-auto-numbering", active_idx, 264.);
    for (id, label, target) in [
        ("md-math-num-none", "关闭", MathAutoNumbering::None),
        ("md-math-num-ams", "AMS 环境", MathAutoNumbering::Ams),
        ("md-math-num-all", "全部块级公式", MathAutoNumbering::All),
    ] {
        let opt_entity = entity.clone();
        seg = seg.option(SegmentedOption::new(id, label, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                if this.markdown.auto_numbering_for_math != target {
                    this.markdown.auto_numbering_for_math = target;
                    cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                    cx.notify();
                }
            });
        }));
    }

    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .px(px(16.))
        .py(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(theme.text.primary)
                        .child("公式自动编号"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("控制块级公式自动编号方式（手动 \\tag{...} 在任意模式下均可用）"),
                ),
        )
        .child(div().w(px(264.)).flex_shrink_0().child(seg))
        .into_any_element()
}
