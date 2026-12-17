//! Markdown 扩展语法与输入配对设置项渲染（单行构建器供分类视图与跨分组搜索视图共用）。

use std::time::Instant;

use gpui::{AnyElement, Context, IntoElement, div};

use super::{SettingsEvent, SettingsView, catalog::SettingId};
use crate::ui::SwitchRow;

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
            "行内公式（例：$E = mc^2$）",
            "使用美元定界符显示 LaTeX；独立成行的块公式始终可用",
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
