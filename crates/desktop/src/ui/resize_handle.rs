//! 调宽拖拽条 `ResizeHandle` 与行列排序抓手胶囊 `DragGrip`。

use gpui::{
    App, CursorStyle, ElementId, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, RenderOnce, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::ui::{icons, theme::ActiveTheme};

/// 垂直分割调宽拖拽条（5–8px 命中区 + 悬停/拖拽时显示 2px 强调线）。
#[derive(IntoElement)]
pub struct ResizeHandle {
    id: ElementId,
    hit_width: f32,
    lit: bool,
    align_right: bool,
    on_hover: Option<Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
    on_mouse_down: Option<Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>>,
}

impl ResizeHandle {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            hit_width: 6.,
            lit: false,
            align_right: false,
            on_hover: None,
            on_mouse_down: None,
        }
    }

    pub fn hit_width(mut self, width: f32) -> Self {
        self.hit_width = width;
        self
    }

    pub fn lit(mut self, lit: bool) -> Self {
        self.lit = lit;
        self
    }

    pub fn align_right(mut self) -> Self {
        self.align_right = true;
        self
    }

    pub fn on_hover(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Box::new(handler));
        self
    }

    pub fn on_mouse_down(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_mouse_down = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for ResizeHandle {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let mut el = div()
            .id(self.id)
            .w(px(self.hit_width))
            .h_full()
            .flex()
            .when(self.align_right, |el| el.justify_end())
            .when(!self.align_right, |el| el.justify_center())
            .cursor(CursorStyle::ResizeLeftRight);

        if let Some(on_hover) = self.on_hover {
            el = el.on_hover(move |hovered, window, cx| on_hover(hovered, window, cx));
        }
        if let Some(on_mouse_down) = self.on_mouse_down {
            el = el.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                on_mouse_down(event, window, cx);
            });
        }

        el.when(self.lit, |el| {
            el.child(div().w(px(2.)).h_full().bg(theme.accent.primary))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GripOrientation {
    Vertical,
    Horizontal,
}

/// 排序抓手胶囊（用于表格行拖拽与列拖拽）。
#[derive(IntoElement)]
pub struct DragGrip {
    id: ElementId,
    bridge_id: ElementId,
    orientation: GripOrientation,
    bridge_span: Option<f32>,
    hovered: bool,
    on_hover: Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>,
    on_mouse_down: Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>,
}

impl DragGrip {
    pub fn new(
        id: impl Into<ElementId>,
        bridge_id: impl Into<ElementId>,
        orientation: GripOrientation,
        hovered: bool,
        on_hover: impl Fn(&bool, &mut Window, &mut App) + 'static,
        on_mouse_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            bridge_id: bridge_id.into(),
            orientation,
            bridge_span: None,
            hovered,
            on_hover: Box::new(on_hover),
            on_mouse_down: Box::new(on_mouse_down),
        }
    }

    pub fn bridge_span(mut self, span: f32) -> Self {
        self.bridge_span = Some(span);
        self
    }
}

impl RenderOnce for DragGrip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let (pill_w, pill_h, icon) = match self.orientation {
            GripOrientation::Vertical => (18., 24., icons::GRIP_VERTICAL),
            GripOrientation::Horizontal => (28., 16., icons::GRIP_HORIZONTAL),
        };
        let on_down = self.on_mouse_down;
        let on_hover = self.on_hover;

        let pill = div()
            .id(self.id)
            .w(px(pill_w))
            .h(px(pill_h))
            .rounded(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .bg(if self.hovered {
                theme.surfaces.head_bg
            } else {
                theme.surfaces.panel_bg
            })
            .border_1()
            .border_color(if self.hovered {
                theme.accent.primary
            } else {
                theme.borders.strong
            })
            .text_color(if self.hovered {
                theme.accent.primary
            } else {
                theme.text.secondary
            })
            .shadow(theme.shadow_card())
            .cursor(CursorStyle::OpenHand)
            .child(icons::inherit(icon, 12.))
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                on_down(event, window, cx);
            });

        match self.orientation {
            GripOrientation::Vertical => div()
                .id(self.bridge_id)
                .w(px(24.))
                .h(px(self.bridge_span.unwrap_or(30.).max(30.)))
                .flex()
                .items_center()
                .justify_start(),
            GripOrientation::Horizontal => div()
                .id(self.bridge_id)
                .w(px(self.bridge_span.unwrap_or(28.).max(28.)))
                .h(px(22.))
                .flex()
                .items_start()
                .justify_center(),
        }
        .on_hover(move |hovered, window, cx| on_hover(hovered, window, cx))
        .child(pill)
    }
}
