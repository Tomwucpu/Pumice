//! Markdown 扩展语法开关面板（复用 `ui::setting_row`）。

use std::time::Instant;

use gpui::{AnyElement, Context, IntoElement};

use super::{SettingsEvent, SettingsView};
use crate::ui::{Divider, SettingCard, SettingPage, SwitchRow};

pub(super) fn render_markdown_panel(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let md = view.markdown;
    let entity = cx.entity();

    let hl_entity = entity.clone();
    let highlight_switch = SwitchRow::new(
        "md-highlight-switch",
        "高亮（例：==key==）",
        "使用 ==文本== 语法标记重点内容，对齐 Typora 默认关闭规则，开启后即时生效。",
        view.ui
            .switch_progress("md-highlight-switch", md.enable_highlight),
        move |_, _, cx| {
            hl_entity.update(cx, |this, cx| {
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
    );

    let sup_entity = entity.clone();
    let superscript_switch = SwitchRow::new(
        "md-superscript-switch",
        "上标（例：X^2^）",
        "使用 ^内容^ 语法渲染上标（含词内上标），开启后即时生效。",
        view.ui
            .switch_progress("md-superscript-switch", md.enable_superscript),
        move |_, _, cx| {
            sup_entity.update(cx, |this, cx| {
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
    );

    let sub_entity = entity.clone();
    let subscript_switch = SwitchRow::new(
        "md-subscript-switch",
        "下标（例：H~2~O）",
        "使用 ~内容~ 语法渲染下标（含词内下标，不影响 ~~删除线~~），开启后即时生效。",
        view.ui
            .switch_progress("md-subscript-switch", md.enable_subscript),
        move |_, _, cx| {
            sub_entity.update(cx, |this, cx| {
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
    );

    let math_switch = SwitchRow::new(
        "md-inline-math-switch",
        "行内公式（例：$E = mc^2$）",
        "使用美元定界符显示 LaTeX。独立成行的块公式始终可用。",
        view.ui.switch_progress("md-inline-math-switch", md.enable_inline_math),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch("md-inline-math-switch", md.enable_inline_math, Instant::now(), false);
                this.markdown.enable_inline_math = !md.enable_inline_math;
                cx.emit(SettingsEvent::MarkdownChanged(this.markdown));
                cx.notify();
            });
        },
    );
    let syntax_card = SettingCard::new()
        .child(highlight_switch)
        .child(Divider::horizontal().mx(8.))
        .child(superscript_switch)
        .child(Divider::horizontal().mx(8.))
        .child(subscript_switch)
        .child(Divider::horizontal().mx(8.))
        .child(math_switch);

    SettingPage::new()
        .title("Markdown 扩展语法")
        .intro("按 Typora 默认偏好管理扩展内联语法，默认关闭，开启后立即应用到当前文档。")
        .section(syntax_card)
        .into_any_element()
}
