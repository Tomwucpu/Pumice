//! 独立胶囊开关组件 `ToggleSwitch`。
//!
//! 交互约束：开关的 `id`、手型指针与 `on_click` 必须严格绑定在 `38×22px` 胶囊本体上，
//! 禁止将点击切换逻辑挂到外层行或卡片容器。

use gpui::{
    App, ClickEvent, CursorStyle, ElementId, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    anim,
    theme::{ActiveTheme, mix},
};

/// 胶囊开关宽度（px）。
pub const SWITCH_WIDTH: f32 = 38.;
/// 胶囊开关高度（px）。
pub const SWITCH_HEIGHT: f32 = 22.;

/// Winc 风格胶囊开关原语；仅点击 `38×22px` 胶囊本体才会触发 `on_toggle`。
#[derive(IntoElement)]
pub struct ToggleSwitch {
    id: ElementId,
    progress: f32,
    disabled: bool,
    on_toggle: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl ToggleSwitch {
    pub fn new(
        id: impl Into<ElementId>,
        progress: f32,
        on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            progress: progress.clamp(0., 1.),
            disabled: false,
            on_toggle: Box::new(on_toggle),
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for ToggleSwitch {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let knob_left = anim::lerp(3., 19., self.progress);
        let off_track = mix(
            theme.surfaces.panel_bg,
            theme.text.muted,
            if theme.dark { 0.42 } else { 0.46 },
        );
        let track_color = mix(off_track, theme.accent.primary, self.progress);
        let on_toggle = self.on_toggle;

        div()
            .id(self.id)
            .relative()
            .w(px(SWITCH_WIDTH))
            .h(px(SWITCH_HEIGHT))
            .flex_shrink_0()
            .rounded_full()
            .bg(track_color)
            .when(self.disabled, |el| el.opacity(0.55).cursor_default())
            .when(!self.disabled, |el| {
                el.cursor(CursorStyle::PointingHand)
                    .on_click(move |event, window, cx| on_toggle(event, window, cx))
            })
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(px(knob_left))
                    .w(px(16.))
                    .h(px(16.))
                    .rounded_full()
                    .bg(theme.text.on_accent)
                    .shadow(theme.shadow_thumb()),
            )
    }
}
