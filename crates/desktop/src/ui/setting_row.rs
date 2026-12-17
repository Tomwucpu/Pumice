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
    theme::{ActiveTheme, metrics, mix},
    tooltip::tooltip_text,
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

/// 下拉选择设置行，支持自定义左侧标签宽度、副说明与右侧可选配置按钮（如「配置…」）。
#[derive(IntoElement)]
pub struct SelectRow {
    label: SharedString,
    detail: Option<SharedString>,
    label_width: f32,
    trigger_id: ElementId,
    menu_id: SharedString,
    current_label: SharedString,
    open: bool,
    on_toggle: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
    options: Vec<DropdownOption>,
    trailing_action: Option<(
        ElementId,
        SharedString,
        Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
    )>,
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
            detail: None,
            label_width: 88.,
            trigger_id: trigger_id.into(),
            menu_id: menu_id.into(),
            current_label: current_label.into(),
            open,
            on_toggle: Box::new(on_toggle),
            options: Vec::new(),
            trailing_action: None,
        }
    }

    pub fn label_width(mut self, width: f32) -> Self {
        self.label_width = width;
        self
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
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
        let row = div()
            .relative()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .w(px(self.label_width))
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
            });

        div()
            .relative()
            .flex()
            .flex_col()
            .p(px(12.))
            .child(row)
            .when_some(self.detail, |el, detail| {
                el.child(
                    div()
                        .mt(px(6.))
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(theme.text.muted)
                        .child(detail),
                )
            })
    }
}

/// 左标题 + 副说明 + 右侧对齐动作按钮的设置行（如「恢复未保存的草稿」「清除历史文件记录」）。
#[derive(IntoElement)]
pub struct ActionRow {
    id: ElementId,
    title: SharedString,
    detail: SharedString,
    button_label: SharedString,
    variant: ButtonVariant,
    disabled: bool,
    on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl ActionRow {
    pub fn new(
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        button_label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            detail: detail.into(),
            button_label: button_label.into(),
            variant: ButtonVariant::Secondary,
            disabled: false,
            on_click: Box::new(on_click),
        }
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for ActionRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let on_click = self.on_click;
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .p(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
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
            .child(
                Button::new(self.id, self.button_label)
                    .variant(self.variant)
                    .disabled(self.disabled)
                    .on_click(move |event, window, cx| on_click(event, window, cx)),
            )
    }
}

/// 紧凑只读路径框（悬停显示完整路径）+ 右侧文件夹选择按钮行。
#[derive(IntoElement)]
pub struct PathPickRow {
    id: SharedString,
    path: Option<SharedString>,
    placeholder: SharedString,
    button_label: SharedString,
    on_pick: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl PathPickRow {
    pub fn new(
        id: impl Into<SharedString>,
        path: Option<SharedString>,
        placeholder: impl Into<SharedString>,
        button_label: impl Into<SharedString>,
        on_pick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            path,
            placeholder: placeholder.into(),
            button_label: button_label.into(),
            on_pick: Box::new(on_pick),
        }
    }
}

impl RenderOnce for PathPickRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let on_pick = self.on_pick;
        let has_path = self.path.is_some();
        let display = self.path.clone().unwrap_or(self.placeholder);
        let tip_path = self.path;
        let box_id: SharedString = format!("{}-box", self.id).into();

        let path_box = div()
            .id(box_id)
            .flex_1()
            .min_w(px(0.))
            .h(px(metrics::FIELD_H))
            .px(px(10.))
            .rounded(px(6.))
            .bg(theme.surfaces.window_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .flex()
            .items_center()
            .font_family(theme.mono())
            .text_size(px(12.))
            .text_color(if has_path {
                theme.text.primary
            } else {
                theme.text.muted
            })
            .when_some(tip_path, |el, full| el.tooltip(tooltip_text(full)))
            .child(div().flex_1().min_w(px(0.)).truncate().child(display));

        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(12.))
            .pb(px(12.))
            .child(path_box)
            .child(
                Button::new(self.id, self.button_label)
                    .variant(ButtonVariant::Secondary)
                    .on_click(move |event, window, cx| on_pick(event, window, cx)),
            )
    }
}
