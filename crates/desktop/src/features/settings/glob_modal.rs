//! 自定义 Glob 规则弹窗（基于 `ui::Modal`）。

use gpui::{
    AnyElement, AppContext, Context, FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use pumice_storage::validate_glob_patterns;

use super::{
    SettingsEvent, SettingsView,
    state::{FilterTarget, GlobModalState},
};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Field, IconButton, IconButtonSize, Modal, icons,
    smooth_scroll_box,
    theme::{ActiveTheme, fade},
};

impl SettingsView {
    pub(super) fn open_glob_modal(
        &mut self,
        target: FilterTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let patterns = match target {
            FilterTarget::Tree => &self.sidebar.tree_filter_patterns,
            FilterTarget::Library => &self.sidebar.library_filter_patterns,
        };
        let mut fields: Vec<gpui::Entity<Field>> = patterns
            .iter()
            .map(|pat| {
                cx.new(|cx| {
                    Field::new_mono(pat, cx)
                        .placeholder("*.csv 或 !**/draft-*.md")
                        .compact()
                })
            })
            .collect();
        if fields.is_empty() {
            fields.push(cx.new(|cx| {
                Field::new_mono("", cx)
                    .placeholder("*.csv 或 !**/draft-*.md")
                    .compact()
            }));
        }
        if let Some(first) = fields.first() {
            first.read(cx).focus().focus(window);
        }
        self.ui.dropdown_open = None;
        self.ui.glob_scroll.reset();
        self.ui.glob_modal = Some(GlobModalState {
            target,
            fields,
            error: None,
        });
        cx.notify();
    }

    fn add_glob_rule_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.ui.glob_modal else {
            return;
        };
        let field = cx.new(|cx| {
            Field::new_mono("", cx)
                .placeholder("*.csv 或 !**/draft-*.md")
                .compact()
        });
        field.read(cx).focus().focus(window);
        modal.fields.push(field);
        modal.error = None;
        cx.notify();
    }

    fn remove_glob_rule_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.ui.glob_modal else {
            return;
        };
        if index < modal.fields.len() {
            modal.fields.remove(index);
            modal.error = None;
        }
        cx.notify();
    }

    fn save_glob_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = &self.ui.glob_modal else {
            return;
        };
        let target = modal.target;
        let patterns: Vec<String> = modal
            .fields
            .iter()
            .map(|f| f.read(cx).text().trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if let Err(err) = validate_glob_patterns(&patterns) {
            if let Some(modal) = &mut self.ui.glob_modal {
                modal.error = Some(format!("{err:#}"));
            }
            cx.notify();
            return;
        }
        match target {
            FilterTarget::Tree => self.sidebar.tree_filter_patterns = patterns,
            FilterTarget::Library => self.sidebar.library_filter_patterns = patterns,
        }
        self.ui.glob_modal = None;
        cx.emit(SettingsEvent::SidebarChanged(self.sidebar.clone()));
        cx.notify();
    }

    pub(super) fn close_glob_modal(&mut self, cx: &mut Context<Self>) {
        self.ui.glob_modal = None;
        self.ui.glob_scroll.reset();
        cx.notify();
    }

    pub(super) fn render_glob_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.ui.glob_modal.as_ref()?;
        let theme = *cx.theme();
        let (title, header_icon) = match modal.target {
            FilterTarget::Tree => ("文件树 — 自定义规则", icons::FILE_TREE),
            FilterTarget::Library => ("文件库 — 自定义规则", icons::FILE_LIST),
        };
        let entity = cx.entity();
        let rule_count = modal.fields.len();
        let focus_handles: Vec<FocusHandle> = modal
            .fields
            .iter()
            .map(|f| f.read(cx).focus().clone())
            .collect();

        let info_box = div()
            .px(px(12.))
            .py(px(10.))
            .rounded(px(8.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .flex()
            .items_start()
            .gap(px(10.))
            .child(
                div()
                    .w(px(28.))
                    .h(px(28.))
                    .mt(px(1.))
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .bg(theme.accent.soft)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icons::icon(icons::FILE, 14., theme.accent.primary)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text.primary)
                                    .child("Markdown 和纯文本文件"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(theme.accent.soft)
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.accent.primary)
                                    .child("默认已包含"),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(16.5))
                            .text_color(theme.text.muted)
                            .child("基础格式默认可见；自定义规则用于追加额外类型或排除指定路径。"),
                    ),
            );

        let mut list_content = div()
            .id("glob-rules-list")
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(7.))
            .max_h(px(228.))
            .overflow_y_scroll()
            .track_scroll(self.ui.glob_scroll.handle());

        if modal.fields.is_empty() {
            list_content = list_content.child(
                div()
                    .py(px(22.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text.secondary)
                            .child("暂无自定义规则"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.text.muted)
                            .child("点击下方「添加规则」新增包含或排除模式"),
                    ),
            );
        } else {
            for (idx, field) in modal.fields.iter().enumerate() {
                let raw = field.read(cx).text();
                let trimmed = raw.trim_start();
                let (badge_label, badge_fg, badge_bg, badge_border): (
                    &'static str,
                    _,
                    Hsla,
                    Hsla,
                ) = if trimmed.starts_with('!') {
                    (
                        "排除",
                        theme.accent.danger,
                        fade(theme.accent.danger, 0.11),
                        fade(theme.accent.danger, 0.28),
                    )
                } else if !trimmed.is_empty() {
                    (
                        "包含",
                        theme.accent.primary,
                        theme.accent.soft.into(),
                        fade(theme.accent.primary, 0.24),
                    )
                } else {
                    (
                        "待填",
                        theme.text.muted,
                        theme.states.hover.into(),
                        theme.borders.subtle.into(),
                    )
                };

                let del_entity = entity.clone();
                list_content = list_content.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(38.))
                                .h(px(22.))
                                .flex_shrink_0()
                                .rounded(px(5.))
                                .bg(badge_bg)
                                .border_1()
                                .border_color(badge_border)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(badge_fg)
                                .child(badge_label),
                        )
                        .child(div().flex_1().min_w(px(0.)).child(field.clone()))
                        .child(
                            IconButton::new(("glob-del", idx), icons::TRASH)
                                .size(IconButtonSize::Sm)
                                .icon_size(13.)
                                .danger(true)
                                .tooltip("删除此规则")
                                .on_click(move |_, _, cx| {
                                    del_entity.update(cx, |this, cx| {
                                        this.remove_glob_rule_row(idx, cx);
                                    });
                                }),
                        ),
                );
            }
        }

        let add_entity = entity.clone();
        let rules_section = div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" && !focus_handles.is_empty() {
                    let cur = focus_handles.iter().position(|h| h.is_focused(window));
                    let next = match (cur, event.keystroke.modifiers.shift) {
                        (Some(i), false) => (i + 1) % focus_handles.len(),
                        (Some(i), true) => (i + focus_handles.len() - 1) % focus_handles.len(),
                        (None, false) => 0,
                        (None, true) => focus_handles.len() - 1,
                    };
                    focus_handles[next].focus(window);
                    cx.stop_propagation();
                }
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text.secondary)
                                    .child("自定义规则"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(theme.states.hover)
                                    .text_size(px(11.))
                                    .text_color(theme.text.muted)
                                    .child(format!("{rule_count} 条")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.text.muted)
                            .child("以 ! 开头表示排除"),
                    ),
            )
            .child(
                div()
                    .rounded(px(8.))
                    .bg(theme.surfaces.panel_bg)
                    .border_1()
                    .border_color(theme.borders.subtle)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(smooth_scroll_box(list_content, &self.ui.glob_scroll))
                    .child(
                        div()
                            .px(px(10.))
                            .py(px(8.))
                            .bg(theme.surfaces.window_bg)
                            .border_t_1()
                            .border_color(theme.borders.subtle)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                Button::new("glob-add-rule", "添加规则")
                                    .leading_icon(icons::PLUS)
                                    .icon_size(11.5)
                                    .variant(ButtonVariant::Soft)
                                    .size(ButtonSize::Sm)
                                    .on_click(move |_, window, cx| {
                                        add_entity.update(cx, |this, cx| {
                                            this.add_glob_rule_row(window, cx);
                                        });
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_family(theme.mono())
                                    .text_color(theme.text.muted)
                                    .when(rule_count > 0, |el| el.child("*.csv · !**/draft-*.md"))
                                    .when(rule_count == 0, |el| el.child("支持 * / ** / ? 通配符")),
                            ),
                    ),
            );

        let cancel_entity = entity.clone();
        let confirm_entity = entity;

        Some(
            Modal::new(
                "glob-modal",
                title,
                move |_, cx| {
                    cancel_entity.update(cx, |this, cx| this.close_glob_modal(cx));
                },
                move |_, cx| {
                    confirm_entity.update(cx, |this, cx| this.save_glob_modal(cx));
                },
            )
            .width(500.)
            .header_icon(header_icon)
            .description("配置 glob 匹配模式控制展示范围；空白行将在保存时自动忽略。")
            .footer_hint("Enter 保存 · Esc 取消")
            .labels("取消", "保存规则")
            .child(info_box)
            .child(rules_section)
            .error(modal.error.clone().map(Into::into))
            .into_any_element(),
        )
    }
}
