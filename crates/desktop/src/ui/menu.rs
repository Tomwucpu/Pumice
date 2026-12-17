//! 全屏遮罩 `Backdrop`、菜单卡片 `MenuSurface`、统一菜单项 `MenuItem` 与下拉选择器 `DropdownSelect`。

use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, ElementId, InteractiveElement, IntoElement,
    MouseButton, ParentElement, RenderOnce, Rgba, SharedString, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    icons,
    popover::{DeferredPopoverPin, PopoverPlacement},
    theme::{ActiveTheme, fade, metrics},
};

/// 全屏点击关闭遮罩（透明或半透明暗底）。
#[derive(IntoElement)]
pub struct Backdrop {
    id: ElementId,
    scrim: bool,
    on_dismiss: Box<dyn Fn(&mut Window, &mut App) + 'static>,
    children: Vec<AnyElement>,
}

impl Backdrop {
    pub fn transparent(
        id: impl Into<ElementId>,
        on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            scrim: false,
            on_dismiss: Box::new(on_dismiss),
            children: Vec::new(),
        }
    }

    pub fn scrim(
        id: impl Into<ElementId>,
        on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            scrim: true,
            on_dismiss: Box::new(on_dismiss),
            children: Vec::new(),
        }
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl RenderOnce for Backdrop {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let on_left = self.on_dismiss;
        // 通过 Rc 共享关闭回调给右键点击。
        let on_dismiss = std::rc::Rc::new(on_left);
        let on_right = on_dismiss.clone();

        div()
            .id(self.id)
            .absolute()
            .inset_0()
            .occlude()
            .when(self.scrim, |el| el.bg(theme.overlay.backdrop_scrim))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                on_dismiss(window, cx);
            })
            .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                on_right(window, cx);
            })
            .children(self.children)
    }
}

/// 浮层菜单容器卡片，统一圆角、边框、阴影与点击事件阻断。
#[derive(IntoElement)]
pub struct MenuSurface {
    id: ElementId,
    padding: f32,
    radius: f32,
    width: Option<f32>,
    gap: f32,
    children: Vec<AnyElement>,
}

impl MenuSurface {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            padding: 5.,
            radius: 8.,
            width: None,
            gap: 0.,
            children: Vec::new(),
        }
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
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

impl RenderOnce for MenuSurface {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        div()
            .id(self.id)
            .when_some(self.width, |el, w| el.w(px(w)))
            .p(px(self.padding))
            .rounded(px(self.radius))
            .bg(theme.surfaces.window_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .shadow(theme.shadow_popover())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .occlude()
            .flex()
            .flex_col()
            .when(self.gap > 0., |el| el.gap(px(self.gap)))
            .children(self.children)
    }
}

/// 统一菜单行（支持前导图标、选中勾选、快捷键/胶囊提示、状态圆点、尾部箭头与危险项样式）。
#[derive(IntoElement)]
pub struct MenuItem {
    id: ElementId,
    label: SharedString,
    leading_icon: Option<&'static str>,
    trailing_icon: Option<&'static str>,
    badge_dot: Option<Rgba>,
    checkmark: Option<bool>,
    shortcut: Option<SharedString>,
    shortcut_pill: bool,
    selected: bool,
    danger: bool,
    disabled: bool,
    height: f32,
    mono: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_hover: Option<Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
}

impl MenuItem {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            leading_icon: None,
            trailing_icon: None,
            badge_dot: None,
            checkmark: None,
            shortcut: None,
            shortcut_pill: false,
            selected: false,
            danger: false,
            disabled: false,
            height: 28.,
            mono: false,
            on_click: None,
            on_hover: None,
        }
    }

    pub fn leading_icon(mut self, icon: &'static str) -> Self {
        self.leading_icon = Some(icon);
        self
    }

    /// 在行尾渲染小图标（常用于二级子菜单 `CHEVRON_RIGHT` 指示）。
    pub fn trailing_icon(mut self, icon: &'static str) -> Self {
        self.trailing_icon = Some(icon);
        self
    }

    /// 在标题与快捷键之间渲染语义圆点（例如外部冲突提示）。
    pub fn badge_dot(mut self, color: Rgba) -> Self {
        self.badge_dot = Some(color);
        self
    }

    /// 显示固定 14px 勾选槽，仅在 `checked == true` 时绘制勾选图标。
    pub fn checkmark(mut self, checked: bool) -> Self {
        self.checkmark = Some(checked);
        self
    }

    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        let text: SharedString = shortcut.into();
        if !text.is_empty() {
            self.shortcut = Some(text);
        }
        self
    }

    /// 将右侧快捷键渲染为与命令面板一致的浅底圆角等宽胶囊。
    pub fn shortcut_pill(mut self, pill: bool) -> Self {
        self.shortcut_pill = pill;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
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

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    pub fn mono(mut self) -> Self {
        self.mono = true;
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

impl RenderOnce for MenuItem {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let fg = if self.danger {
            theme.accent.danger
        } else if self.selected {
            theme.text.primary
        } else {
            theme.text.secondary
        };

        let mut el = div()
            .id(self.id)
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(self.height))
            .px(px(8.))
            .rounded(px(5.))
            .text_size(px(12.5))
            .when(self.mono, |el| el.font_family(theme.mono()))
            .text_color(fg)
            .when(self.selected, |el| el.bg(theme.states.selected));

        if self.disabled {
            el = el.opacity(0.45).cursor_default();
        } else {
            el = el.cursor(CursorStyle::PointingHand).hover(move |style| {
                if self.selected {
                    style.bg(theme.states.selected)
                } else if self.danger {
                    style.bg(theme.states.hover).text_color(theme.accent.danger)
                } else {
                    style.bg(theme.states.hover).text_color(theme.text.primary)
                }
            });
        }

        el = el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if let Some(on_hover) = self.on_hover {
            el = el.on_hover(move |hovered, window, cx| on_hover(hovered, window, cx));
        }

        if !self.disabled
            && let Some(on_click) = self.on_click
        {
            el = el.on_click(move |event, window, cx| on_click(event, window, cx));
        }

        el.when_some(self.checkmark, |el, checked| {
            el.child(
                div()
                    .w(px(14.))
                    .flex()
                    .items_center()
                    .when(checked, |slot| {
                        slot.child(icons::icon(icons::CHECK, 11., theme.accent.primary))
                    }),
            )
        })
        .when_some(self.leading_icon, |el, icon| {
            el.child(icons::inherit(icon, 13.))
        })
        .child(div().flex_1().min_w(px(0.)).truncate().child(self.label))
        .when_some(self.badge_dot, |el, color| {
            el.child(div().w(px(6.)).h(px(6.)).rounded_full().bg(color).flex_shrink_0())
        })
        .when_some(self.shortcut, |el, shortcut| {
            if self.shortcut_pill {
                el.child(
                    div()
                        .px(px(5.5))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(theme.surfaces.seg_bg)
                        .border_1()
                        .border_color(fade(theme.borders.subtle, 0.7))
                        .text_size(px(10.5))
                        .font_family(theme.mono())
                        .text_color(theme.text.muted)
                        .flex_shrink_0()
                        .child(shortcut),
                )
            } else {
                el.child(
                    div()
                        .text_size(px(11.))
                        .font_family(theme.mono())
                        .text_color(theme.text.muted)
                        .flex_shrink_0()
                        .child(shortcut),
                )
            }
        })
        .when_some(self.trailing_icon, |el, icon| {
            el.child(icons::icon(icon, 11., theme.text.muted))
        })
    }
}

pub struct DropdownOption {
    pub label: SharedString,
    pub selected: bool,
    pub on_select: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl DropdownOption {
    pub fn new(
        label: impl Into<SharedString>,
        selected: bool,
        on_select: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            selected,
            on_select: Box::new(on_select),
        }
    }
}

/// 带触发器与视口避让浮层菜单的下拉选择器。
#[derive(IntoElement)]
pub struct DropdownSelect {
    trigger_id: ElementId,
    menu_id: SharedString,
    current_label: SharedString,
    open: bool,
    on_toggle: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
    options: Vec<DropdownOption>,
}

impl DropdownSelect {
    pub fn new(
        trigger_id: impl Into<ElementId>,
        menu_id: impl Into<SharedString>,
        current_label: impl Into<SharedString>,
        open: bool,
        on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            trigger_id: trigger_id.into(),
            menu_id: menu_id.into(),
            current_label: current_label.into(),
            open,
            on_toggle: Box::new(on_toggle),
            options: Vec::new(),
        }
    }

    pub fn options(mut self, options: impl IntoIterator<Item = DropdownOption>) -> Self {
        self.options.extend(options);
        self
    }
}

impl RenderOnce for DropdownSelect {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let open = self.open;
        let on_toggle = self.on_toggle;

        let dropdown = open.then(|| {
            let mut menu = MenuSurface::new(self.menu_id.clone()).padding(4.).radius(7.);
            for (idx, opt) in self.options.into_iter().enumerate() {
                menu = menu.child(
                    MenuItem::new((self.menu_id.clone(), idx), opt.label)
                        .checkmark(opt.selected)
                        .selected(opt.selected)
                        .on_click(opt.on_select),
                );
            }
            DeferredPopoverPin::new(menu)
                .placement(PopoverPlacement::AutoFlip)
                .gap(4.)
                .bottom_margin(8.)
                .match_anchor_width(metrics::FIELD_H)
        });

        div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .child(
                div()
                    .id(self.trigger_id)
                    .h(px(metrics::FIELD_H))
                    .px(px(10.))
                    .rounded(px(6.))
                    .bg(theme.surfaces.window_bg)
                    .border_1()
                    .border_color(if open {
                        theme.accent.primary
                    } else {
                        theme.borders.strong
                    })
                    .cursor(CursorStyle::PointingHand)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(12.5))
                    .text_color(theme.text.primary)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        on_toggle(event, window, cx);
                    })
                    .child(div().flex_1().truncate().child(self.current_label))
                    .child(icons::icon(icons::CHEVRON_DOWN, 10., theme.text.muted)),
            )
            .children(dropdown)
    }
}
