//! 全局主题感知 Tooltip 实体与快捷构造函数。

use gpui::{
    AnyView, App, AppContext, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    Window, div, px,
};

use crate::ui::theme::ActiveTheme;

pub struct Tip {
    text: SharedString,
}

impl Tip {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self { text: text.into() }
    }
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px(px(8.))
            .py(px(6.))
            .rounded(px(5.))
            .bg(theme.overlay.tip_bg)
            .text_color(theme.overlay.tip_fg)
            .text_size(px(11.5))
            .child(self.text.clone())
    }
}

/// 生成 `.tooltip(...)` 所需的构造闭包，自动从全局主题取色。
pub fn tooltip_text(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| {
        let text = text.clone();
        cx.new(|_| Tip::new(text)).into()
    }
}
