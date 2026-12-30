//! 小节标题 `SectionHeader` 与空态占位 `EmptyState` 组件。

use gpui::{App, FontWeight, IntoElement, ParentElement, RenderOnce, SharedString, Styled, Window, div, px};

use crate::ui::theme::ActiveTheme;

#[derive(IntoElement)]
pub struct SectionHeader {
    label: SharedString,
    px_pad: f32,
    pt_pad: f32,
}

impl SectionHeader {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            px_pad: 8.,
            pt_pad: 2.,
        }
    }

    pub fn px(mut self, pad: f32) -> Self {
        self.px_pad = pad;
        self
    }

    pub fn pt(mut self, pad: f32) -> Self {
        self.pt_pad = pad;
        self
    }
}

impl RenderOnce for SectionHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px(px(self.px_pad))
            .pt(px(self.pt_pad))
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text.muted)
            .child(self.label)
    }
}

#[derive(IntoElement)]
pub struct EmptyState {
    message: SharedString,
    pad_x: f32,
    pad_y: f32,
    text_size: f32,
}

impl EmptyState {
    pub fn new(message: impl Into<SharedString>) -> Self {
        Self {
            message: message.into(),
            pad_x: 10.,
            pad_y: 20.,
            text_size: 12.5,
        }
    }

    pub fn padding(mut self, pad_x: f32, pad_y: f32) -> Self {
        self.pad_x = pad_x;
        self.pad_y = pad_y;
        self
    }

    pub fn text_size(mut self, text_size: f32) -> Self {
        self.text_size = text_size;
        self
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px(px(self.pad_x))
            .py(px(self.pad_y))
            .text_size(px(self.text_size))
            .text_color(theme.text.muted)
            .child(self.message)
    }
}
