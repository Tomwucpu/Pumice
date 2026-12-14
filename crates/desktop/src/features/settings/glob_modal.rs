//! 自定义 Glob 规则弹窗（基于 `ui::Modal`）。

use gpui::{
    AnyElement, AppContext, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use pumice_storage::validate_glob_patterns;

use super::{
    SettingsEvent, SettingsView,
    state::{FilterTarget, GlobModalState},
};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Field, IconButton, IconButtonSize, Modal,
    icons, smooth_scroll_box,
    theme::ActiveTheme,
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
        let title = match modal.target {
            FilterTarget::Tree => "文件树 — 自定义规则",
            FilterTarget::Library => "文件库 — 自定义规则",
        };
        let entity = cx.entity();

        let mut rows = div()
            .id("glob-rules-list")
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_h(px(240.))
            .overflow_y_scroll()
            .track_scroll(self.ui.glob_scroll.handle());
        for (idx, field) in modal.fields.iter().enumerate() {
            let del_entity = entity.clone();
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w(px(0.)).child(field.clone()))
                    .child(
                        IconButton::new(("glob-del", idx), icons::TRASH)
                            .size(IconButtonSize::Md)
                            .icon_size(13.)
                            .danger(true)
                            .on_click(move |_, _, cx| {
                                del_entity.update(cx, |this, cx| {
                                    this.remove_glob_rule_row(idx, cx);
                                });
                            }),
                    ),
            );
        }

        let info_box = div()
            .p(px(10.))
            .rounded(px(6.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text.primary)
                    .child("Markdown 和文本文件"),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.text.muted)
                    .child("默认已包含。若要排除某些格式，请使用 \"!\" 规则。"),
            );

        let add_entity = entity.clone();
        let add_btn = div().flex().child(
            Button::new("glob-add-rule", "+ 添加规则")
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .on_click(move |_, window, cx| {
                    add_entity.update(cx, |this, cx| {
                        this.add_glob_rule_row(window, cx);
                    });
                }),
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
            .description("添加 glob 匹配规则以选择显示哪些文件。以 \"!\" 开头的规则表示排除。例如：*.csv 或 !**/draft-*.md")
            .child(info_box)
            .child(smooth_scroll_box(rows, &self.ui.glob_scroll))
            .child(add_btn)
            .error(modal.error.clone().map(Into::into))
            .into_any_element(),
        )
    }
}
