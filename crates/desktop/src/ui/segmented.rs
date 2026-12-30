//! 带滑块过渡动画的分段切换控件。

use gpui::{
    AnimationExt, App, ClickEvent, CursorStyle, ElementId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    anim, icons,
    theme::{ActiveTheme, metrics},
};

pub struct SegmentedOption {
    pub id: ElementId,
    pub icon: Option<&'static str>,
    pub label: SharedString,
    pub on_select: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl SegmentedOption {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        on_select: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            icon: None,
            label: label.into(),
            on_select: Box::new(on_select),
        }
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }
}

#[derive(IntoElement)]
pub struct SegmentedControl {
    id: SharedString,
    options: Vec<SegmentedOption>,
    active_index: usize,
    from_index: usize,
    total_width: f32,
    height: f32,
    text_size: f32,
    icon_size: f32,
}

impl SegmentedControl {
    pub fn new(id: impl Into<SharedString>, active_index: usize, total_width: f32) -> Self {
        Self {
            id: id.into(),
            options: Vec::new(),
            active_index,
            from_index: active_index,
            total_width,
            height: metrics::TABS_H,
            text_size: 12.5,
            icon_size: 12.,
        }
    }

    pub fn from_index(mut self, from_index: usize) -> Self {
        self.from_index = from_index;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    pub fn text_size(mut self, text_size: f32) -> Self {
        self.text_size = text_size;
        self
    }

    pub fn icon_size(mut self, icon_size: f32) -> Self {
        self.icon_size = icon_size;
        self
    }

    pub fn option(mut self, option: SegmentedOption) -> Self {
        self.options.push(option);
        self
    }

    pub fn options(mut self, options: impl IntoIterator<Item = SegmentedOption>) -> Self {
        self.options.extend(options);
        self
    }
}

impl RenderOnce for SegmentedControl {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let count = self.options.len().max(1);
        let to = self.active_index.min(count - 1);
        let from = self.from_index.min(count - 1);
        let pad = 3.0_f32;
        let thumb_w = ((self.total_width - pad * 2.) / count as f32).max(20.);
        let thumb_h = (self.height - pad * 2.).max(18.);

        let thumb = div()
            .absolute()
            .top(px(pad))
            .w(px(thumb_w))
            .h(px(thumb_h))
            .rounded(px(6.))
            .bg(theme.surfaces.seg_thumb)
            .shadow(theme.shadow_thumb())
            .with_animation((self.id.clone(), to), anim::eased(anim::THUMB), move |el, delta| {
                let x = anim::lerp(pad + from as f32 * thumb_w, pad + to as f32 * thumb_w, delta);
                el.left(px(x))
            });

        let mut container = div()
            .id(self.id)
            .relative()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .h(px(self.height))
            .p(px(pad))
            .bg(theme.surfaces.seg_bg)
            .rounded(px(8.))
            .child(thumb);

        for (idx, opt) in self.options.into_iter().enumerate() {
            let active = idx == to;
            let on_select = opt.on_select;
            container = container.child(
                div()
                    .id(opt.id)
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .cursor(CursorStyle::PointingHand)
                    .text_size(px(self.text_size))
                    .text_color(if active {
                        theme.text.primary
                    } else {
                        theme.text.muted
                    })
                    .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                    .when(!active, |el| {
                        el.hover(move |style| style.text_color(theme.text.secondary))
                    })
                    .on_click(move |event, window, cx| on_select(event, window, cx))
                    .when_some(opt.icon, |el, icon| {
                        el.child(icons::inherit(icon, self.icon_size))
                    })
                    .child(opt.label),
            );
        }

        container
    }
}
