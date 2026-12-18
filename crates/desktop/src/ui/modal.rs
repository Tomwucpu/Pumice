//! 居中模态弹窗壳组件（遮罩、图标标题栏与关闭按钮、内容主体、错误提示胶囊、底栏提示与取消/确认）。

use gpui::{
    AnyElement, App, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    RenderOnce, SharedString, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    button::{Button, ButtonVariant},
    field::bind_submit_cancel,
    icon_button::{IconButton, IconButtonSize},
    icons,
    menu::Backdrop,
    theme::{ActiveTheme, fade},
};

#[derive(IntoElement)]
pub struct Modal {
    backdrop_id: SharedString,
    card_id: SharedString,
    close_id: SharedString,
    width: f32,
    title: SharedString,
    description: Option<SharedString>,
    header_icon: Option<&'static str>,
    hide_close: bool,
    body: Vec<AnyElement>,
    error: Option<SharedString>,
    footer_hint: Option<SharedString>,
    cancel_label: SharedString,
    confirm_label: SharedString,
    on_cancel: Box<dyn Fn(&mut Window, &mut App) + 'static>,
    on_confirm: Box<dyn Fn(&mut Window, &mut App) + 'static>,
}

impl Modal {
    pub fn new(
        id: &str,
        title: impl Into<SharedString>,
        on_cancel: impl Fn(&mut Window, &mut App) + 'static,
        on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            backdrop_id: format!("{id}-backdrop").into(),
            card_id: format!("{id}-card").into(),
            close_id: format!("{id}-close").into(),
            width: 460.,
            title: title.into(),
            description: None,
            header_icon: None,
            hide_close: false,
            body: Vec::new(),
            error: None,
            footer_hint: None,
            cancel_label: "取消".into(),
            confirm_label: "确定".into(),
            on_cancel: Box::new(on_cancel),
            on_confirm: Box::new(on_confirm),
        }
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn header_icon(mut self, icon: &'static str) -> Self {
        self.header_icon = Some(icon);
        self
    }

    pub fn hide_close(mut self, hide: bool) -> Self {
        self.hide_close = hide;
        self
    }

    pub fn footer_hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.footer_hint = Some(hint.into());
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.body.push(child.into_any_element());
        self
    }

    pub fn error(mut self, error: Option<SharedString>) -> Self {
        self.error = error;
        self
    }

    pub fn labels(
        mut self,
        cancel: impl Into<SharedString>,
        confirm: impl Into<SharedString>,
    ) -> Self {
        self.cancel_label = cancel.into();
        self.confirm_label = confirm.into();
        self
    }
}

impl RenderOnce for Modal {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let on_cancel = std::rc::Rc::new(self.on_cancel);
        let on_confirm = std::rc::Rc::new(self.on_confirm);

        let cancel_backdrop = on_cancel.clone();
        let cancel_key = on_cancel.clone();
        let cancel_close = on_cancel.clone();
        let cancel_btn = on_cancel.clone();
        let confirm_key = on_confirm.clone();
        let confirm_btn = on_confirm.clone();

        let header = div()
            .px(px(22.))
            .pt(px(18.))
            .pb(px(14.))
            .border_b_1()
            .border_color(theme.borders.subtle)
            .flex()
            .items_start()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(11.))
                    .when_some(self.header_icon, |el, icon| {
                        el.child(
                            div()
                                .w(px(30.))
                                .h(px(30.))
                                .mt(px(1.))
                                .flex_shrink_0()
                                .rounded(px(8.))
                                .bg(theme.accent.soft)
                                .border_1()
                                .border_color(fade(theme.accent.primary, 0.2))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icons::icon(icon, 15., theme.accent.primary)),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .line_height(px(21.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text.primary)
                                    .child(self.title),
                            )
                            .when_some(self.description, |el, desc| {
                                el.child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(17.5))
                                        .text_color(theme.text.secondary)
                                        .child(desc),
                                )
                            }),
                    ),
            )
            .when(!self.hide_close, |el| {
                el.child(
                    IconButton::new(self.close_id, icons::CLOSE)
                        .size(IconButtonSize::Sm)
                        .icon_size(12.)
                        .tooltip("关闭 (Esc)")
                        .on_click(move |_, window, cx| cancel_close(window, cx)),
                )
            });

        let body = div()
            .px(px(22.))
            .py(px(16.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .children(self.body)
            .when_some(self.error, |el, err| {
                el.child(
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(7.))
                        .bg(fade(theme.accent.danger, 0.1))
                        .border_1()
                        .border_color(fade(theme.accent.danger, 0.28))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(icons::icon(icons::ALERT_WARNING, 13.5, theme.accent.danger))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(theme.accent.danger)
                                .child(err),
                        ),
                )
            });

        let footer = div()
            .px(px(22.))
            .py(px(13.))
            .bg(theme.surfaces.panel_bg)
            .border_t_1()
            .border_color(theme.borders.subtle)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when_some(self.footer_hint, |el, hint| {
                        el.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme.text.muted)
                                .truncate()
                                .child(hint),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(8.))
                    .child(
                        Button::new("modal-cancel", self.cancel_label)
                            .variant(ButtonVariant::Secondary)
                            .on_click(move |_, window, cx| cancel_btn(window, cx)),
                    )
                    .child(
                        Button::new("modal-confirm", self.confirm_label)
                            .variant(ButtonVariant::Primary)
                            .on_click(move |_, window, cx| confirm_btn(window, cx)),
                    ),
            );

        let card = bind_submit_cancel(
            div()
                .id(self.card_id.clone())
                .w(px(self.width))
                .rounded(px(12.))
                .bg(theme.surfaces.window_bg)
                .border_1()
                .border_color(theme.borders.subtle)
                .shadow(theme.shadow_modal())
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            move |window, cx| confirm_key(window, cx),
            move |window, cx| cancel_key(window, cx),
        )
        .flex()
        .flex_col()
        .child(header)
        .child(body)
        .child(footer);

        div().absolute().inset_0().child(
            Backdrop::scrim(self.backdrop_id, move |window, cx| {
                cancel_backdrop(window, cx)
            })
            .child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(card),
            ),
        )
    }
}
