//! Winc 风格设置页通用布局与行组件（`SettingPage` / `SettingCard` / `SwitchRow` / `SelectRow` / `ActionRow` / `PathPickRow`）。

use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, ElementId, InteractiveElement, IntoElement,
    ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::ui::{
    anim,
    button::{Button, ButtonSize, ButtonVariant},
    divider::Divider,
    menu::{DropdownOption, DropdownSelect},
    theme::{ActiveTheme, metrics, mix},
    tooltip::tooltip_text,
};

/// 设置页内容列最大宽度（含左右各 24px 内边距，卡片净宽最大 632px）。
const SETTING_PAGE_MAX_W: f32 = 680.;

/// 设置内容流式滚动页容器（滚动区域通栏铺展，内容列受最大宽度约束并在宽屏/最大化时水平居中）。
#[derive(IntoElement)]
pub struct SettingPage {
    sections: Vec<AnyElement>,
}

impl SettingPage {
    pub fn new() -> Self {
        Self {
            sections: Vec::new(),
        }
    }

    pub fn section(mut self, section: impl IntoElement) -> Self {
        self.sections.push(section.into_any_element());
        self
    }

    pub fn sections(mut self, sections: impl IntoIterator<Item = AnyElement>) -> Self {
        self.sections.extend(sections);
        self
    }
}

impl Default for SettingPage {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderOnce for SettingPage {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .w_full()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(SETTING_PAGE_MAX_W))
                    .px(px(24.))
                    .pt(px(8.))
                    .pb(px(36.))
                    .flex()
                    .flex_col()
                    .gap(px(20.))
                    .children(self.sections),
            )
    }
}

/// 分组设置卡片：上方浅色分组标签 + 圆角卡片容器 + 行间 1px 内缩分割线。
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

    /// 依次追加多个设置行，并在相邻行之间自动插入 `mx(16.)` 1px 水平细分隔线。
    pub fn rows(mut self, rows: impl IntoIterator<Item = AnyElement>) -> Self {
        let mut iter = rows.into_iter().peekable();
        while let Some(row) = iter.next() {
            if !self.children.is_empty() {
                self.children
                    .push(Divider::horizontal().mx(16.).into_any_element());
            }
            self.children.push(row);
        }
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
        let card_bg = if theme.dark {
            theme.surfaces.panel_bg
        } else {
            mix(theme.surfaces.window_bg, theme.text.primary, 0.042)
        };
        let card = div()
            .w_full()
            .flex()
            .flex_col()
            .bg(card_bg)
            .rounded(px(10.))
            .occlude()
            .children(self.children);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when_some(self.heading, |el, heading| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.text.muted)
                        .child(heading),
                )
            })
            .child(card)
            .when_some(self.footer, |el, footer| {
                el.child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child(footer),
                )
            })
    }
}

/// Winc 风格右置开关设置行（左侧标题与可选副说明，右侧垂直居中胶囊开关）。
#[derive(IntoElement)]
pub struct SwitchRow {
    id: ElementId,
    title: SharedString,
    detail: Option<SharedString>,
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
        let detail: SharedString = detail.into();
        Self {
            id: id.into(),
            title: title.into(),
            detail: (!detail.is_empty()).then_some(detail),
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
        let knob_left = anim::lerp(3., 19., self.progress);
        let off_track = mix(
            theme.surfaces.panel_bg,
            theme.text.muted,
            if theme.dark { 0.42 } else { 0.46 },
        );
        let track_color = mix(off_track, theme.accent.primary, self.progress);

        let track = div()
            .relative()
            .w(px(38.))
            .h(px(22.))
            .flex_shrink_0()
            .rounded_full()
            .bg(track_color)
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
            );

        let on_toggle = self.on_toggle;
        div()
            .id(self.id)
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .px(px(16.))
            .py(px(13.))
            .when(self.disabled, |el| el.opacity(0.55).cursor_default())
            .when(!self.disabled, |el| {
                el.cursor(CursorStyle::PointingHand)
                    .on_click(move |event, window, cx| on_toggle(event, window, cx))
            })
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
                    .when_some(self.detail, |el, detail| {
                        el.child(
                            div()
                                .mt(px(3.))
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(theme.text.muted)
                                .child(detail),
                        )
                    }),
            )
            .child(track)
    }
}

/// Winc 风格右侧轻量下拉设置行（左标题 + 可选副说明，右无边框文本选择器 `当前值 ⇕` + 可选前置动作按钮）。
#[derive(IntoElement)]
pub struct SelectRow {
    label: SharedString,
    detail: Option<SharedString>,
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
    trailing_action_disabled: bool,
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
            trigger_id: trigger_id.into(),
            menu_id: menu_id.into(),
            current_label: current_label.into(),
            open,
            on_toggle: Box::new(on_toggle),
            options: Vec::new(),
            trailing_action: None,
            trailing_action_disabled: false,
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        let detail: SharedString = detail.into();
        self.detail = (!detail.is_empty()).then_some(detail);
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

    pub fn trailing_action_disabled(mut self, disabled: bool) -> Self {
        self.trailing_action_disabled = disabled;
        self
    }
}

impl RenderOnce for SelectRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        div()
            .relative()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .px(px(16.))
            .py(px(13.))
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
                            .child(self.label),
                    )
                    .when_some(self.detail, |el, detail| {
                        el.child(
                            div()
                                .mt(px(3.))
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(theme.text.muted)
                                .child(detail),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_shrink_0()
                    .when_some(self.trailing_action, |el, (id, label, handler)| {
                        el.child(
                            Button::new(id, label)
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Sm)
                                .disabled(self.trailing_action_disabled)
                                .on_click(move |event, window, cx| handler(event, window, cx)),
                        )
                    })
                    .child(
                        DropdownSelect::new(
                            self.trigger_id,
                            self.menu_id,
                            self.current_label,
                            self.open,
                            self.on_toggle,
                        )
                        .inline()
                        .options(self.options),
                    ),
            )
    }
}

/// 左标题 + 副说明 + 右侧紧凑动作按钮的设置行（如「恢复未保存的草稿」「清除历史文件记录」）。
#[derive(IntoElement)]
pub struct ActionRow {
    id: ElementId,
    title: SharedString,
    detail: Option<SharedString>,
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
        let detail: SharedString = detail.into();
        Self {
            id: id.into(),
            title: title.into(),
            detail: (!detail.is_empty()).then_some(detail),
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
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .px(px(16.))
            .py(px(13.))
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
                    .when_some(self.detail, |el, detail| {
                        el.child(
                            div()
                                .mt(px(3.))
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(theme.text.muted)
                                .child(detail),
                        )
                    }),
            )
            .child(
                Button::new(self.id, self.button_label)
                    .variant(self.variant)
                    .size(ButtonSize::Sm)
                    .disabled(self.disabled)
                    .on_click(move |event, window, cx| on_click(event, window, cx)),
            )
    }
}

/// 紧凑只读路径框（悬停显示完整路径）+ 右侧文件夹选择按钮子行。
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
            .h(px(metrics::FIELD_H - 2.))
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
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(16.))
            .pb(px(13.))
            .child(path_box)
            .child(
                Button::new(self.id, self.button_label)
                    .variant(ButtonVariant::Secondary)
                    .size(ButtonSize::Sm)
                    .on_click(move |event, window, cx| on_pick(event, window, cx)),
            )
    }
}
