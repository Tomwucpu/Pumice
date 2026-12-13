//! 设置页通用布局与行组件（`SettingPage` / `SettingCard` / `SwitchRow` / `RadioRow` / `SelectRow`）。

use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, ElementId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    anim,
    button::{Button, ButtonVariant},
    menu::{DropdownOption, DropdownSelect},
    theme::{ActiveTheme, mix},
};

/// 设置子页居中容器（`max-w: 648px`）。
#[derive(IntoElement)]
pub struct SettingPage {
    title: Option<SharedString>,
    intro: Option<SharedString>,
    sections: Vec<AnyElement>,
}

impl SettingPage {
    pub fn new() -> Self {
        Self {
            title: None,
            intro: None,
            sections: Vec::new(),
        }
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn intro(mut self, intro: impl Into<SharedString>) -> Self {
        self.intro = Some(intro.into());
        self
    }

    pub fn section(mut self, section: impl IntoElement) -> Self {
        self.sections.push(section.into_any_element());
        self
    }
}

impl Default for SettingPage {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderOnce for SettingPage {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let has_header = self.title.is_some() || self.intro.is_some();

        div()
            .max_w(px(648.))
            .mx_auto()
            .px(px(32.))
            .pt(px(40.))
            .pb(px(72.))
            .flex()
            .flex_col()
            .gap(px(26.))
            .when(has_header, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .when_some(self.title, |el, title| {
                            el.child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text.primary)
                                    .child(title),
                            )
                        })
                        .when_some(self.intro, |el, intro| {
                            el.child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(21.))
                                    .text_color(theme.text.muted)
                                    .child(intro),
                            )
                        }),
                )
            })
            .children(self.sections)
    }
}

/// 分组设置卡片，带标题、底部说明与圆角边框容器。
#[derive(IntoElement)]
pub struct SettingCard {
    heading: Option<SharedString>,
    footer: Option<SharedString>,
    children: Vec<AnyElement>,
}

impl SettingCard {
    pub fn new() -> Self {
        Self {
            heading: None,
            footer: None,
            children: Vec::new(),
        }
    }

    pub fn heading(mut self, heading: impl Into<SharedString>) -> Self {
        self.heading = Some(heading.into());
        self
    }

    pub fn footer(mut self, footer: impl Into<SharedString>) -> Self {
        self.footer = Some(footer.into());
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn children(mut self, children: impl IntoIterator<Item = AnyElement>) -> Self {
        self.children.extend(children);
        self
    }
}

impl Default for SettingCard {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderOnce for SettingCard {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let card = div()
            .flex()
            .flex_col()
            .p(px(4.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .rounded(px(10.))
            .children(self.children);

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .when_some(self.heading, |el, heading| {
                el.child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text.primary)
                        .child(heading),
                )
            })
            .child(card)
            .when_some(self.footer, |el, footer| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(19.))
                        .text_color(theme.text.muted)
                        .child(footer),
                )
            })
    }
}

/// 开关设置行（支持平滑 Tween 进度、说明文本与禁用态）。
#[derive(IntoElement)]
pub struct SwitchRow {
    id: ElementId,
    title: SharedString,
    detail: SharedString,
    progress: f32,
    disabled: bool,
    on_toggle: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl SwitchRow {
    pub fn new(
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        progress: f32,
        on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            detail: detail.into(),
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

impl RenderOnce for SwitchRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let knob_left = anim::lerp(2., 16., self.progress);
        let track_color = mix(theme.borders.strong, theme.accent.primary, self.progress);

        let track = div()
            .relative()
            .w(px(34.))
            .h(px(20.))
            .flex_shrink_0()
            .rounded_full()
            .bg(track_color)
            .child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(px(knob_left))
                    .w(px(16.))
                    .h(px(16.))
                    .rounded_full()
                    .bg(theme.text.on_accent),
            );

        let on_toggle = self.on_toggle;
        div()
            .id(self.id)
            .flex()
            .items_start()
            .gap(px(12.))
            .p(px(12.))
            .rounded(px(7.))
            .when(self.disabled, |el| el.opacity(0.6).cursor_default())
            .when(!self.disabled, |el| {
                el.cursor(CursorStyle::PointingHand)
                    .hover(move |style| style.bg(theme.states.hover))
                    .on_click(move |event, window, cx| on_toggle(event, window, cx))
            })
            .child(track)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(19.))
                            .text_color(theme.text.primary)
                            .child(self.title),
                    )
                    .child(
                        div()
                            .mt(px(3.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(theme.text.muted)
                            .child(self.detail),
                    ),
            )
    }
}

/// 单选设置行。
#[derive(IntoElement)]
pub struct RadioRow {
    id: ElementId,
    title: SharedString,
    detail: SharedString,
    selected: bool,
    on_select: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl RadioRow {
    pub fn new(
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        selected: bool,
        on_select: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            detail: detail.into(),
            selected,
            on_select: Box::new(on_select),
        }
    }
}

impl RenderOnce for RadioRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let on_select = self.on_select;
        div()
            .id(self.id)
            .flex()
            .gap(px(11.))
            .p(px(12.))
            .mb(px(1.))
            .rounded(px(7.))
            .cursor(CursorStyle::PointingHand)
            .hover(move |style| style.bg(theme.states.hover))
            .on_click(move |event, window, cx| on_select(event, window, cx))
            .child(
                div()
                    .w(px(15.))
                    .h(px(15.))
                    .mt(px(1.))
                    .flex_shrink_0()
                    .rounded_full()
                    .border_1()
                    .border_color(if self.selected {
                        theme.accent.primary
                    } else {
                        theme.borders.strong
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(self.selected, |el| {
                        el.child(
                            div()
                                .w(px(7.))
                                .h(px(7.))
                                .rounded_full()
                                .bg(theme.accent.primary),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(19.))
                            .text_color(theme.text.primary)
                            .when(self.selected, |el| el.font_weight(FontWeight(550.)))
                            .child(self.title),
                    )
                    .child(
                        div()
                            .mt(px(3.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(theme.text.muted)
                            .child(self.detail),
                    ),
            )
    }
}

/// 下拉选择设置行，支持右侧可选配置按钮（如「配置…」）。
#[derive(IntoElement)]
pub struct SelectRow {
    label: SharedString,
    trigger_id: ElementId,
    menu_id: SharedString,
    current_label: SharedString,
    open: bool,
    on_toggle: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
    options: Vec<DropdownOption>,
    trailing_action: Option<(ElementId, SharedString, Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>)>,
}

impl SelectRow {
    pub fn new(
        label: impl Into<SharedString>,
        trigger_id: impl Into<ElementId>,
        menu_id: impl Into<SharedString>,
        current_label: impl Into<SharedString>,
        open: bool,
        on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            trigger_id: trigger_id.into(),
            menu_id: menu_id.into(),
            current_label: current_label.into(),
            open,
            on_toggle: Box::new(on_toggle),
            options: Vec::new(),
            trailing_action: None,
        }
    }

    pub fn options(mut self, options: impl IntoIterator<Item = DropdownOption>) -> Self {
        self.options.extend(options);
        self
    }

    pub fn trailing_action(
        mut self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.trailing_action = Some((id.into(), label.into(), Box::new(on_click)));
        self
    }
}

impl RenderOnce for SelectRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        div()
            .relative()
            .flex()
            .items_center()
            .gap(px(12.))
            .p(px(12.))
            .child(
                div()
                    .w(px(88.))
                    .flex_shrink_0()
                    .text_size(px(13.5))
                    .text_color(theme.text.primary)
                    .child(self.label),
            )
            .child(
                DropdownSelect::new(
                    self.trigger_id,
                    self.menu_id,
                    self.current_label,
                    self.open,
                    self.on_toggle,
                )
                .options(self.options),
            )
            .when_some(self.trailing_action, |el, (id, label, handler)| {
                el.child(
                    Button::new(id, label)
                        .variant(ButtonVariant::Secondary)
                        .on_click(move |event, window, cx| handler(event, window, cx)),
                )
            })
    }
}
