//! 双层激活/悬停列表行容器 `ListRow` 与分段截断文件名渲染 `SplitFilename`。

use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, ElementId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, RenderOnce, Rgba, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::theme::{ActiveTheme, fade, mix};

/// 双层激活 + 悬停背景列表行，可选左侧 3px 主题色激活指示条。
#[derive(IntoElement)]
pub struct ListRow {
    id: ElementId,
    active_t: f32,
    hover_t: Option<f32>,
    accent_bar: bool,
    height: Option<f32>,
    pad_left: Option<f32>,
    pad_right: Option<f32>,
    pad_x: f32,
    pad_y: f32,
    gap: f32,
    radius: f32,
    children: Vec<AnyElement>,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_hover: Option<Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
}

impl ListRow {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            active_t: 0.,
            hover_t: None,
            accent_bar: false,
            height: None,
            pad_left: None,
            pad_right: None,
            pad_x: 10.,
            pad_y: 0.,
            gap: 6.,
            radius: 5.,
            children: Vec::new(),
            on_click: None,
            on_hover: None,
        }
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active_t = if active { 1. } else { 0. };
        self
    }

    pub fn active_progress(mut self, progress: f32) -> Self {
        self.active_t = progress.clamp(0., 1.);
        self
    }

    pub fn hover_progress(mut self, progress: f32) -> Self {
        self.hover_t = Some(progress.clamp(0., 1.));
        self
    }

    pub fn accent_bar(mut self, show: bool) -> Self {
        self.accent_bar = show;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    pub fn padding(mut self, pad_x: f32, pad_y: f32) -> Self {
        self.pad_x = pad_x;
        self.pad_y = pad_y;
        self
    }

    pub fn pl(mut self, pad_left: f32) -> Self {
        self.pad_left = Some(pad_left);
        self
    }

    pub fn pr(mut self, pad_right: f32) -> Self {
        self.pad_right = Some(pad_right);
        self
    }

    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub fn on_hover(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for ListRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let mut inner = div()
            .id(self.id)
            .relative()
            .flex()
            .items_center()
            .gap(px(self.gap))
            .when_some(self.height, |el, h| el.h(px(h)))
            .pl(px(self.pad_left.unwrap_or(self.pad_x)))
            .pr(px(self.pad_right.unwrap_or(self.pad_x)))
            .when(self.pad_y > 0., |el| el.py(px(self.pad_y)))
            .rounded(px(self.radius))
            .cursor(CursorStyle::PointingHand);

        if let Some(hover_t) = self.hover_t {
            inner = inner.bg(fade(theme.states.hover, hover_t));
        } else {
            inner = inner.hover(move |style| style.bg(theme.states.hover));
        }

        if let Some(on_hover) = self.on_hover {
            inner = inner.on_hover(move |hovered, window, cx| on_hover(hovered, window, cx));
        }
        if let Some(on_click) = self.on_click {
            inner = inner.on_click(move |event, window, cx| on_click(event, window, cx));
        }

        if self.accent_bar && self.active_t > 0.01 {
            inner = inner.child(
                div()
                    .absolute()
                    .left(px(2.))
                    .w(px(3.))
                    .h(px(14.))
                    .rounded_full()
                    .bg(fade(theme.accent.primary, self.active_t)),
            );
        }

        inner = inner.children(self.children);

        div()
            .rounded(px(self.radius))
            .bg(fade(theme.states.selected, self.active_t))
            .child(inner)
    }
}

/// 主名截断 + 扩展名弱化不换行渲染组件。
#[derive(IntoElement)]
pub struct SplitFilename {
    stem: SharedString,
    ext: SharedString,
    stem_color: Option<Rgba>,
    ext_color: Option<Rgba>,
    font_size: f32,
    ext_size: Option<f32>,
    font_weight: Option<FontWeight>,
}

impl SplitFilename {
    pub fn new(stem: impl Into<SharedString>, ext: impl Into<SharedString>) -> Self {
        Self {
            stem: stem.into(),
            ext: ext.into(),
            stem_color: None,
            ext_color: None,
            font_size: 12.5,
            ext_size: None,
            font_weight: None,
        }
    }

    pub fn colors(mut self, stem: Rgba, ext: Rgba) -> Self {
        self.stem_color = Some(stem);
        self.ext_color = Some(ext);
        self
    }

    pub fn lit(self, lit: f32, active: bool, theme: &crate::ui::theme::Theme) -> Self {
        let stem = if active {
            theme.text.primary
        } else {
            mix(theme.text.secondary, theme.text.primary, lit)
        };
        let ext = mix(theme.text.muted, theme.text.secondary, lit);
        self.colors(stem, ext)
    }

    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = size;
        self
    }

    pub fn ext_size(mut self, size: f32) -> Self {
        self.ext_size = Some(size);
        self
    }

    pub fn font_weight(mut self, weight: FontWeight) -> Self {
        self.font_weight = Some(weight);
        self
    }
}

impl RenderOnce for SplitFilename {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let stem_color = self.stem_color.unwrap_or(theme.text.primary);
        let ext_color = self.ext_color.unwrap_or(theme.text.muted);
        let ext_size = self.ext_size.unwrap_or(self.font_size);

        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_baseline()
            .overflow_hidden()
            .text_size(px(self.font_size))
            .when_some(self.font_weight, |el, w| el.font_weight(w))
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .text_color(stem_color)
                    .child(self.stem),
            )
            .when(!self.ext.is_empty(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(ext_size))
                        .text_color(ext_color)
                        .child(self.ext),
                )
            })
    }
}
