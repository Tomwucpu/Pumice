//! 右下角自动消失轻提示浮层状态与渲染。

use std::time::Duration;

use gpui::{prelude::*, *};

use super::Workspace;
use crate::ui::{
    anim, icons,
    theme::{ActiveTheme, metrics},
};

const TOAST_MS: u64 = 2200;

#[derive(Default)]
pub struct ToastState {
    pub message: Option<String>,
    generation: usize,
    _timer: Option<Task<()>>,
}

impl ToastState {
    pub fn show(&mut self, message: impl Into<String>, cx: &mut Context<Workspace>) {
        self.generation += 1;
        let current = self.generation;
        self.message = Some(message.into());
        self._timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TOAST_MS))
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.toast.generation == current {
                    this.toast.message = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub fn clear(&mut self) {
        self.message = None;
        self._timer = None;
    }

    pub fn render(&self, cx: &App) -> Option<AnyElement> {
        let message = self.message.as_ref()?;
        let theme = *cx.theme();
        let pill = div()
            .px(px(12.))
            .py(px(7.))
            .rounded(px(8.))
            .bg(theme.overlay.tip_bg)
            .text_color(theme.overlay.tip_fg)
            .text_size(px(12.))
            .shadow(theme.shadow_popover())
            .flex()
            .items_center()
            .gap(px(6.))
            .child(icons::icon(icons::CHECK, 13., theme.accent.primary))
            .child(message.clone());

        Some(
            div()
                .absolute()
                .right(px(18.))
                .bottom(px(metrics::CONTENT_FOOTER_H + 14.))
                .child(anim::fade_slide_in(
                    pill,
                    ("toast-anim", self.generation),
                    8.,
                    anim::OVERLAY,
                ))
                .into_any_element(),
        )
    }
}
