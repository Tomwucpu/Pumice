//! 统一文本与胶囊按钮组件（支持 Primary / Secondary / Soft / Ghost / Danger 与暗色悬浮条变体）。

use gpui::{
    App, ClickEvent, CursorStyle, ElementId, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    icons,
    theme::{ActiveTheme, fade, mix},
    tooltip::attach_anchored_tooltip,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Secondary,
    Soft,
    Ghost,
    Danger,
    FloatingDark,
    FloatingDanger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSize {
    Xs,
    Sm,
    Md,
}

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    variant: ButtonVariant,
    size: ButtonSize,
    leading_icon: Option<&'static str>,
    trailing_icon: Option<&'static str>,
    icon_size: f32,
    disabled: bool,
    full_width: bool,
    stop_propagation: bool,
    tooltip: Option<SharedString>,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            variant: ButtonVariant::Secondary,
            size: ButtonSize::Md,
            leading_icon: None,
            trailing_icon: None,
            icon_size: 12.,
            disabled: false,
            full_width: false,
            stop_propagation: false,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn leading_icon(mut self, icon: &'static str) -> Self {
        self.leading_icon = Some(icon);
        self
    }

    pub fn trailing_icon(mut self, icon: &'static str) -> Self {
        self.trailing_icon = Some(icon);
        self
    }

    pub fn icon_size(mut self, size: f32) -> Self {
        self.icon_size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    pub fn stop_propagation(mut self) -> Self {
        self.stop_propagation = true;
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let (h, pad_x, text_size, radius) = match self.size {
            ButtonSize::Xs => (22., 8., 11.5, 4.),
            ButtonSize::Sm => (26., 10., 12., 5.),
            ButtonSize::Md => (32., 12., 12.5, 6.),
        };

        let tip_id = self.id.clone();
        let mut el = div()
            .id(self.id)
            .h(px(h))
            .px(px(pad_x))
            .rounded(px(radius))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .text_size(px(text_size))
            .when(self.full_width, |el| el.w_full())
            .when(!self.full_width, |el| el.flex_shrink_0());

        let neutral_bg = if theme.dark {
            mix(theme.surfaces.panel_bg, theme.text.primary, 0.12)
        } else {
            mix(theme.surfaces.window_bg, theme.text.primary, 0.105)
        };
        let neutral_hover_bg = if theme.dark {
            mix(theme.surfaces.panel_bg, theme.text.primary, 0.18)
        } else {
            mix(theme.surfaces.window_bg, theme.text.primary, 0.155)
        };

        match self.variant {
            ButtonVariant::Primary => {
                el = el
                    .bg(theme.accent.primary)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text.on_accent);
            }
            ButtonVariant::Secondary => {
                el = el
                    .bg(neutral_bg)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text.primary);
            }
            ButtonVariant::Soft => {
                el = el
                    .bg(theme.accent.soft)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.accent.primary);
            }
            ButtonVariant::Ghost => {
                el = el.text_color(theme.text.secondary);
            }
            ButtonVariant::Danger => {
                el = el
                    .bg(theme.accent.danger)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text.on_danger);
            }
            ButtonVariant::FloatingDark | ButtonVariant::FloatingDanger => {
                el = el.text_color(theme.overlay.floating_bar_fg_muted);
            }
        }

        if self.disabled {
            el = el.opacity(0.38).cursor_default();
        } else {
            el = el.cursor(CursorStyle::PointingHand).hover(move |style| match self.variant {
                ButtonVariant::Primary => style.opacity(0.92),
                ButtonVariant::Secondary => style.bg(neutral_hover_bg),
                ButtonVariant::Soft => style.bg(fade(theme.accent.primary, 0.18)),
                ButtonVariant::Ghost => style.bg(theme.states.hover).text_color(theme.text.primary),
                ButtonVariant::Danger => style.opacity(0.92),
                ButtonVariant::FloatingDark => style
                    .bg(theme.overlay.floating_bar_hover)
                    .text_color(theme.overlay.floating_bar_fg),
                ButtonVariant::FloatingDanger => style
                    .bg(theme.overlay.floating_bar_danger_bg)
                    .text_color(theme.overlay.floating_bar_danger_fg),
            });
        }

        if self.stop_propagation {
            el = el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        }

        if let Some(tip) = self.tooltip {
            el = attach_anchored_tooltip(el, tip_id, tip, cx);
        }

        if !self.disabled
            && let Some(on_click) = self.on_click
        {
            el = el.on_click(move |event, window, cx| on_click(event, window, cx));
        }

        el.when_some(self.leading_icon, |el, icon| {
            el.child(icons::inherit(icon, self.icon_size))
        })
        .child(self.label)
        .when_some(self.trailing_icon, |el, icon| {
            el.child(icons::inherit(icon, self.icon_size))
        })
    }
}
