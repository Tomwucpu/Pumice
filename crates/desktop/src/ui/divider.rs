//! 水平与垂直 1px 分割线组件。

use gpui::{App, IntoElement, RenderOnce, Styled, Window, div, px};

use crate::ui::theme::ActiveTheme;

#[derive(IntoElement)]
pub struct Divider {
    vertical: bool,
    height: Option<f32>,
    margin_x: f32,
    margin_y: f32,
    floating_dark: bool,
}

impl Divider {
    pub fn horizontal() -> Self {
        Self {
            vertical: false,
            height: None,
            margin_x: 0.,
            margin_y: 0.,
            floating_dark: false,
        }
    }

    pub fn vertical(height: f32) -> Self {
        Self {
            vertical: true,
            height: Some(height),
            margin_x: 0.,
            margin_y: 0.,
            floating_dark: false,
        }
    }

    pub fn mx(mut self, margin: f32) -> Self {
        self.margin_x = margin;
        self
    }

    pub fn my(mut self, margin: f32) -> Self {
        self.margin_y = margin;
        self
    }

    /// 用于深石板灰悬浮工具栏内部的半透明分隔线。
    pub fn floating_dark(mut self) -> Self {
        self.floating_dark = true;
        self
    }
}

impl RenderOnce for Divider {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let color = if self.floating_dark {
            theme.overlay.floating_bar_divider
        } else {
            theme.borders.subtle
        };
        let mut el = div().flex_shrink_0().bg(color);
        if self.vertical {
            el = el.w(px(1.)).h(px(self.height.unwrap_or(16.)));
        } else {
            el = el.h(px(1.)).w_full();
        }
        if self.margin_x != 0. {
            el = el.mx(px(self.margin_x));
        }
        if self.margin_y != 0. {
            el = el.my(px(self.margin_y));
        }
        el
    }
}
