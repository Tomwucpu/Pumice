//! 统一图标按钮组件（含标题栏按钮、工具栏按钮、窗口控制按钮与主题自适应悬浮条变体）。

use gpui::{
    App, ClickEvent, CursorStyle, ElementId, InteractiveElement, IntoElement, MouseButton,
    ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled, Window,
    WindowControlArea, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    icons,
    theme::{ActiveTheme, metrics},
    tooltip::attach_anchored_tooltip,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconButtonSize {
    Xs,
    Sm,
    Md,
    Lg,
    WindowControl,
}

impl IconButtonSize {
    fn box_dims(self) -> (f32, f32, f32, f32) {
        match self {
            Self::Xs => (20., 20., 12., 4.),
            Self::Sm => (24., 24., 12., 5.),
            Self::Md => (26., 26., 13.5, 5.),
            Self::Lg => (30., 30., 17., 6.),
            Self::WindowControl => (44., metrics::TITLEBAR_H, 10., 0.),
        }
    }
}

#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    icon: &'static str,
    size: IconButtonSize,
    box_height: Option<f32>,
    icon_size: Option<f32>,
    active: bool,
    danger: bool,
    disabled: bool,
    floating: bool,
    stop_propagation: bool,
    tooltip: Option<SharedString>,
    window_control: Option<WindowControlArea>,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl IconButton {
    pub fn new(id: impl Into<ElementId>, icon: &'static str) -> Self {
        Self {
            id: id.into(),
            icon,
            size: IconButtonSize::Md,
            box_height: None,
            icon_size: None,
            active: false,
            danger: false,
            disabled: false,
            floating: false,
            stop_propagation: false,
            tooltip: None,
            window_control: None,
            on_click: None,
        }
    }

    pub fn size(mut self, size: IconButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.box_height = Some(height);
        self
    }

    pub fn icon_size(mut self, size: f32) -> Self {
        self.icon_size = Some(size);
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// 悬浮工具栏主题自适应变体（读取 `theme.overlay.floating_bar_*`）。
    pub fn floating(mut self) -> Self {
        self.floating = true;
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

    pub fn window_control(mut self, area: WindowControlArea) -> Self {
        self.size = IconButtonSize::WindowControl;
        self.window_control = Some(area);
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

impl RenderOnce for IconButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let (w, default_h, default_icon, radius) = self.size.box_dims();
        let h = self.box_height.unwrap_or(default_h);
        let icon_sz = self.icon_size.unwrap_or(default_icon);

        let (base_fg, hover_fg, hover_bg, active_fg, active_bg) = if self.floating {
            (
                theme.overlay.floating_bar_fg_muted,
                theme.overlay.floating_bar_fg,
                theme.overlay.floating_bar_hover,
                theme.overlay.floating_bar_active_fg,
                theme.overlay.floating_bar_active_bg,
            )
        } else if self.danger {
            (
                theme.text.secondary,
                theme.text.on_danger,
                theme.accent.danger,
                theme.text.on_danger,
                theme.accent.danger,
            )
        } else {
            (
                theme.text.secondary,
                theme.text.primary,
                theme.states.hover,
                theme.accent.primary,
                theme.accent.soft,
            )
        };

        let tip_id = self.id.clone();
        let mut el = div()
            .id(self.id)
            .w(px(w))
            .h(px(h))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .when(radius > 0., |el| el.rounded(px(radius)));

        if let Some(area) = self.window_control {
            el = el.window_control_area(area);
        }

        if self.disabled {
            el = el.opacity(0.38).cursor_default().text_color(base_fg);
        } else {
            let fg = if self.active { active_fg } else { base_fg };
            el = el
                .cursor(CursorStyle::PointingHand)
                .text_color(fg)
                .when(self.active, |el| el.bg(active_bg))
                .hover(move |style| {
                    if self.active {
                        style.bg(active_bg).text_color(active_fg)
                    } else {
                        style.bg(hover_bg).text_color(hover_fg)
                    }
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

        el.child(icons::inherit(self.icon, icon_sz))
    }
}

/// 切换窗口最大化与向下还原状态（Windows 绕过 `gpui::Window::zoom_window` 无条件执行 `SW_MAXIMIZE` 的限制）。
pub fn toggle_window_maximize(window: &mut Window) {
    #[cfg(target_os = "windows")]
    {
        if let Some(crate::ui::file_dialog::ParentHwnd(raw)) =
            crate::ui::file_dialog::parent_hwnd(window)
        {
            use windows::Win32::{
                Foundation::HWND,
                UI::WindowsAndMessaging::{SW_MAXIMIZE, SW_NORMAL, ShowWindowAsync},
            };
            let cmd = if window.is_maximized() {
                SW_NORMAL
            } else {
                SW_MAXIMIZE
            };
            unsafe {
                let _ = ShowWindowAsync(HWND(raw as *mut _), cmd);
            }
            return;
        }
    }
    window.zoom_window();
}
