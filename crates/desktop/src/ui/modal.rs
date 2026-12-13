//! 居中模态弹窗壳组件（遮罩、标题/说明、可滚主体、错误条、取消/确认底栏）。

use gpui::{
    AnyElement, App, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    RenderOnce, SharedString, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    button::{Button, ButtonVariant},
    field::bind_submit_cancel,
    menu::Backdrop,
    theme::ActiveTheme,
};

#[derive(IntoElement)]
pub struct Modal {
    backdrop_id: SharedString,
    card_id: SharedString,
    width: f32,
    title: SharedString,
    description: Option<SharedString>,
    body: Vec<AnyElement>,
    error: Option<SharedString>,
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
            width: 460.,
            title: title.into(),
            description: None,
            body: Vec::new(),
            error: None,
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
        let cancel_btn = on_cancel.clone();
        let confirm_key = on_confirm.clone();
        let confirm_btn = on_confirm.clone();

        let card = bind_submit_cancel(
            div()
                .id(self.card_id.clone())
                .w(px(self.width))
                .p(px(20.))
                .rounded(px(10.))
                .bg(theme.surfaces.window_bg)
                .border_1()
                .border_color(theme.borders.subtle)
                .shadow(theme.shadow_modal())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            move |window, cx| confirm_key(window, cx),
            move |window, cx| cancel_key(window, cx),
        )
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text.primary)
                .child(self.title),
        )
        .when_some(self.description, |el, desc| {
            el.child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(theme.text.secondary)
                    .child(desc),
            )
        })
        .children(self.body)
        .when_some(self.error, |el, err| {
            el.child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.accent.danger)
                    .child(err),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .pt(px(4.))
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
