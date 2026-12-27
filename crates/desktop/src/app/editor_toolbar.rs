//! 编辑器底部居中浮动胶囊工具栏（完整对标 Typora 1.14.9 布局、上弹/二级菜单、上下文启用态、窄宽折叠与隐藏提示态）。

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, Point, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::FluentBuilder as _, px,
};
use pumice_core::{AlertKind, FormatCmd};
use pumice_storage::ShortcutCommandId;

use super::Workspace;
use crate::{
    features::editor::{EditorToolbarSnapshot, ToolbarBlockKind, ToolbarListKind},
    ui::{
        AppShortcuts, DeferredPopoverPin, Divider, IconButton, IconButtonSize, MenuItem,
        MenuSurface, PopoverAlign, PopoverPlacement, anim, attach_anchored_tooltip, icons,
        theme::{ActiveTheme, fade, metrics},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarMenu {
    BlockStyle,
    List,
    More,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarSubmenu {
    Alert,
    CollapsedList,
    InlineFormat,
    Insert,
    CopyPasteAs,
}

/// 可在窄窗时按优先级依次折叠进「更多（…）」菜单的工具栏按钮。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarButton {
    Bold,
    Italic,
    Code,
    Link,
    Image,
    Quote,
    List,
}

/// 严格对齐 Typora 的窄宽折叠优先级：`列表 → 引用 → 图片 → 超链接 → 代码 → 斜体 → 加粗`。
pub const COLLAPSE_ORDER: &[ToolbarButton] = &[
    ToolbarButton::List,
    ToolbarButton::Quote,
    ToolbarButton::Image,
    ToolbarButton::Link,
    ToolbarButton::Code,
    ToolbarButton::Italic,
    ToolbarButton::Bold,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarEntry {
    BlockStyle,
    Divider,
    Button(ToolbarButton),
    More,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolbarLayout {
    pub visible: Vec<BarEntry>,
    pub collapsed: Vec<ToolbarButton>,
}

const FULL_TEMPLATE: &[BarEntry] = &[
    BarEntry::BlockStyle,
    BarEntry::Divider,
    BarEntry::Button(ToolbarButton::Bold),
    BarEntry::Button(ToolbarButton::Italic),
    BarEntry::Button(ToolbarButton::Code),
    BarEntry::Button(ToolbarButton::Link),
    BarEntry::Divider,
    BarEntry::Button(ToolbarButton::Image),
    BarEntry::Button(ToolbarButton::Quote),
    BarEntry::Button(ToolbarButton::List),
    BarEntry::Divider,
    BarEntry::More,
];

fn entry_width(entry: BarEntry) -> f32 {
    match entry {
        BarEntry::BlockStyle => 104.0,
        BarEntry::Divider => 9.0,
        BarEntry::Button(ToolbarButton::List) => 40.0,
        BarEntry::Button(_) => 30.0,
        BarEntry::More => 30.0,
    }
}

/// 清理首尾与相邻重复分隔线，保证胶囊视觉整洁。
fn clean_dividers(entries: Vec<BarEntry>) -> Vec<BarEntry> {
    let mut cleaned = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry == BarEntry::Divider {
            if cleaned.is_empty() || cleaned.last() == Some(&BarEntry::Divider) {
                continue;
            }
        }
        cleaned.push(entry);
    }
    while cleaned.last() == Some(&BarEntry::Divider) {
        cleaned.pop();
    }
    cleaned
}

fn measure_entries(entries: &[BarEntry]) -> f32 {
    let items_w: f32 = entries.iter().copied().map(entry_width).sum();
    let gaps_w = entries.len().saturating_sub(1) as f32 * 2.0;
    // 胶囊左右内边距 + 边框余量
    items_w + gaps_w + 16.0
}

/// 根据编辑区可用宽度计算胶囊显示项与折叠进「更多」菜单的按钮集合。
pub fn compute_toolbar_layout(content_w: f32) -> ToolbarLayout {
    let max_bar_w = (content_w - 32.0).max(160.0);
    let mut collapsed = Vec::new();
    loop {
        let raw: Vec<BarEntry> = FULL_TEMPLATE
            .iter()
            .copied()
            .filter(|entry| match entry {
                BarEntry::Button(btn) => !collapsed.contains(btn),
                _ => true,
            })
            .collect();
        let visible = clean_dividers(raw);
        if measure_entries(&visible) <= max_bar_w || collapsed.len() >= COLLAPSE_ORDER.len() {
            return ToolbarLayout { visible, collapsed };
        }
        collapsed.push(COLLAPSE_ORDER[collapsed.len()]);
    }
}

/// 计算浮动胶囊底边距：状态栏显示且内容区较窄（< 1000px）时上移避让状态栏，其余保持 14px。
pub fn toolbar_bottom_offset(show_status_bar: bool, content_w: f32) -> f32 {
    if show_status_bar && content_w < metrics::CONTENT_FOOTER_WIDE_W {
        metrics::CONTENT_FOOTER_H + 10.0
    } else {
        14.0
    }
}

#[derive(Default)]
pub struct EditorToolbarState {
    pub open_menu: Option<ToolbarMenu>,
    pub open_submenu: Option<ToolbarSubmenu>,
    pub hint_mode: bool,
    pub bar_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub menu_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub submenu_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub menu_gen: usize,
    pub last_snapshot: Option<EditorToolbarSnapshot>,
}

impl EditorToolbarState {
    pub fn toggle_menu(&mut self, menu: ToolbarMenu, cx: &mut Context<Workspace>) {
        self.menu_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        if self.open_menu == Some(menu) {
            self.open_menu = None;
            self.open_submenu = None;
        } else {
            self.menu_gen += 1;
            self.open_menu = Some(menu);
            self.open_submenu = None;
        }
        cx.notify();
    }

    pub fn close_menus(&mut self, cx: &mut Context<Workspace>) -> bool {
        if self.open_menu.is_none() && self.open_submenu.is_none() {
            return false;
        }
        self.open_menu = None;
        self.open_submenu = None;
        self.menu_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        cx.notify();
        true
    }

    pub fn set_submenu(&mut self, submenu: Option<ToolbarSubmenu>, cx: &mut Context<Workspace>) {
        if self.open_submenu != submenu {
            self.open_submenu = submenu;
            self.submenu_bounds.set(Bounds::default());
            cx.notify();
        }
    }

    pub fn enter_hint_mode(&mut self, cx: &mut Context<Workspace>) {
        self.open_menu = None;
        self.open_submenu = None;
        self.menu_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        self.hint_mode = true;
        cx.notify();
    }

    pub fn reset_hint_mode(&mut self) {
        self.hint_mode = false;
    }
}

pub fn render_editor_toolbar(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    show_status_bar: bool,
    content_w: f32,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let bottom = toolbar_bottom_offset(show_status_bar, content_w);
    let inner = if state.hint_mode {
        render_hidden_hint(entity, cx)
    } else {
        render_capsule_bar(snapshot, state, content_w, entity, window, cx)
    };

    div()
        .id("editor-toolbar-anchor")
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(bottom))
        .flex()
        .justify_center()
        .child(inner)
        .into_any_element()
}

fn render_hidden_hint(entity: &Entity<Workspace>, cx: &mut App) -> AnyElement {
    let theme = *cx.theme();
    let owner_settings = entity.clone();
    let owner_close = entity.clone();

    div()
        .id("editor-toolbar-hidden-hint")
        .h(px(34.))
        .pl(px(16.))
        .pr(px(6.))
        .rounded(px(18.))
        .bg(theme.surfaces.window_bg)
        .border_1()
        .border_color(theme.borders.subtle)
        .shadow(theme.shadow_popover())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(px(12.5))
        .text_color(theme.text.secondary)
        .child("工具栏已隐藏，可从视图菜单、")
        .child(
            div()
                .id("toolbar-hint-open-settings")
                .px(px(4.))
                .py(px(1.))
                .rounded(px(4.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.accent.primary)
                .cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(theme.states.hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    owner_settings.update(cx, |this, cx| {
                        this.dismiss_toolbar_hint_and_hide(cx);
                        this.open_settings(window, cx);
                    });
                })
                .child("偏好设置 → 外观"),
        )
        .child("或命令面板重新打开")
        .child(
            IconButton::new("toolbar-hint-close", icons::CLOSE)
                .size(IconButtonSize::Xs)
                .icon_size(11.)
                .tooltip("关闭")
                .on_click(move |_, window, cx| {
                    owner_close.update(cx, |this, cx| {
                        this.dismiss_toolbar_hint_and_hide(cx);
                        this.active_editor().read(cx).focus_view(window);
                    });
                }),
        )
        .into_any_element()
}

fn render_capsule_bar(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    content_w: f32,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let layout = compute_toolbar_layout(content_w);
    let bar_bounds = state.bar_bounds.clone();

    let mut pill = div()
        .id("editor-toolbar-pill")
        .relative()
        .h(px(34.))
        .px(px(6.))
        .rounded(px(18.))
        .bg(theme.surfaces.window_bg)
        .border_1()
        .border_color(theme.borders.subtle)
        .shadow(theme.shadow_popover())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .flex()
        .items_center()
        .gap(px(2.))
        .child(
            canvas(
                move |bounds, _, _| {
                    bar_bounds.set(bounds);
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0(),
        );

    for (idx, entry) in layout.visible.iter().copied().enumerate() {
        match entry {
            BarEntry::BlockStyle => {
                pill = pill.child(render_block_style_button(snapshot, state, entity, window, cx));
            }
            BarEntry::Divider => {
                pill = pill.child(
                    div()
                        .id(("tb-sep", idx))
                        .w(px(1.))
                        .h(px(18.))
                        .mx(px(3.))
                        .bg(fade(theme.borders.subtle, 0.9)),
                );
            }
            BarEntry::Button(btn) => {
                pill = pill.child(render_toolbar_button(btn, snapshot, state, entity, window, cx));
            }
            BarEntry::More => {
                pill = pill.child(render_more_button(
                    snapshot,
                    state,
                    &layout.collapsed,
                    entity,
                    window,
                    cx,
                ));
            }
        }
    }

    pill.into_any_element()
}

fn render_block_style_button(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let disabled = snapshot.readonly;
    let open = !disabled && state.open_menu == Some(ToolbarMenu::BlockStyle);
    let toggle_owner = entity.clone();

    let trigger = div()
        .id("tb-block-style")
        .h(px(26.))
        .px(px(8.))
        .min_w(px(62.))
        .max_w(px(120.))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .when(disabled, |el| {
            el.opacity(0.45)
                .cursor(CursorStyle::Arrow)
                .text_color(theme.text.muted)
        })
        .when(!disabled, |el| {
            el.cursor(CursorStyle::PointingHand)
                .text_color(theme.text.primary)
                .when(open, |el| el.bg(theme.states.selected))
                .when(!open, |el| el.hover(move |s| s.bg(theme.states.hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    toggle_owner.update(cx, |this, cx| {
                        this.editor_toolbar.toggle_menu(ToolbarMenu::BlockStyle, cx);
                    });
                })
        })
        .child(div().truncate().child(snapshot.block.label()))
        .child(icons::icon(icons::CHEVRON_DOWN, 10., theme.text.muted));

    let trigger_el: AnyElement = if open {
        trigger.into_any_element()
    } else {
        attach_anchored_tooltip(trigger, "tb-block-style".into(), "块样式".into(), cx)
            .into_any_element()
    };

    let popover = open.then(|| {
        let menu = render_block_style_menu(snapshot, state, entity, window, cx);
        DeferredPopoverPin::new(menu)
            .placement(PopoverPlacement::Above)
            .align(PopoverAlign::Start)
            .fill_anchor()
            .gap(8.)
    });

    div()
        .relative()
        .flex()
        .items_center()
        .child(trigger_el)
        .children(popover)
        .into_any_element()
}

fn is_button_disabled(btn: ToolbarButton, snapshot: EditorToolbarSnapshot) -> bool {
    if snapshot.readonly {
        return true;
    }
    match btn {
        ToolbarButton::Bold
        | ToolbarButton::Italic
        | ToolbarButton::Code
        | ToolbarButton::Link => snapshot.inline_disabled,
        ToolbarButton::Image => snapshot.inline_disabled,
        ToolbarButton::Quote | ToolbarButton::List => snapshot.inline_disabled || snapshot.in_table,
    }
}

fn is_heading_shift_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly || snapshot.block_disabled || snapshot.in_table
}

fn is_indent_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    is_button_disabled(ToolbarButton::List, snapshot) || (!snapshot.quote && snapshot.list.is_none())
}

fn is_inline_submenu_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly || snapshot.inline_disabled
}

fn is_insert_def_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly || snapshot.in_footnote_or_link_def || snapshot.in_front_matter
}

fn is_insert_block_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly || snapshot.in_front_matter
}

fn is_cut_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    !snapshot.can_cut
}

fn render_toolbar_button(
    btn: ToolbarButton,
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    if btn == ToolbarButton::List {
        return render_list_button(snapshot, state, entity, cx);
    }

    let (id, icon_path, tip, active): (&'static str, &'static str, SharedString, bool) = match btn {
        ToolbarButton::Bold => (
            "tb-bold",
            icons::BOLD,
            cx.tooltip_with_shortcut("**加粗**", ShortcutCommandId::FormatBold),
            snapshot.bold,
        ),
        ToolbarButton::Italic => (
            "tb-italic",
            icons::ITALIC,
            cx.tooltip_with_shortcut("*斜体*", ShortcutCommandId::FormatItalic),
            snapshot.italic,
        ),
        ToolbarButton::Code => (
            "tb-code",
            icons::CODE,
            cx.tooltip_with_shortcut("`代码`", ShortcutCommandId::FormatInlineCode),
            snapshot.code,
        ),
        ToolbarButton::Link => (
            "tb-link",
            icons::LINK,
            cx.tooltip_with_shortcut("[超链接]()", ShortcutCommandId::FormatInsertLink),
            snapshot.link,
        ),
        ToolbarButton::Image => (
            "tb-image",
            icons::IMAGE,
            cx.tooltip_with_shortcut("![图像]()", ShortcutCommandId::InsertPicture),
            false,
        ),
        ToolbarButton::Quote => (
            "tb-quote",
            icons::QUOTE,
            cx.tooltip_with_shortcut("> 引用", ShortcutCommandId::FormatQuote),
            snapshot.quote,
        ),
        ToolbarButton::List => unreachable!(),
    };

    let disabled = is_button_disabled(btn, snapshot);
    let theme = *cx.theme();
    let owner = entity.clone();
    let _ = window;
    let button = div()
        .id(id)
        .w(px(28.))
        .h(px(26.))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .when(disabled, |el| {
            el.opacity(0.35)
                .text_color(theme.text.muted)
                .cursor_default()
        })
        .when(!disabled, |el| {
            el.cursor(CursorStyle::PointingHand)
                .when(active, |el| {
                    el.bg(theme.states.selected).text_color(theme.accent.primary)
                })
                .when(!active, |el| {
                    el.text_color(theme.text.secondary)
                        .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        match btn {
                            ToolbarButton::Bold => {
                                apply_editor_format(this, FormatCmd::Bold, window, cx)
                            }
                            ToolbarButton::Italic => {
                                apply_editor_format(this, FormatCmd::Italic, window, cx);
                            }
                            ToolbarButton::Code => {
                                apply_editor_format(this, FormatCmd::Code, window, cx)
                            }
                            ToolbarButton::Link => {
                                apply_editor_format(this, FormatCmd::Link, window, cx)
                            }
                            ToolbarButton::Image => this.import_picture(window, cx),
                            ToolbarButton::Quote => {
                                apply_editor_format(this, FormatCmd::Quote, window, cx)
                            }
                            ToolbarButton::List => {}
                        }
                    });
                })
        })
        .child(icons::inherit(icon_path, 14.));

    attach_anchored_tooltip(button, id.into(), tip, cx).into_any_element()
}

fn render_list_button(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let disabled = is_button_disabled(ToolbarButton::List, snapshot);
    let open = !disabled && state.open_menu == Some(ToolbarMenu::List);
    let active = !disabled && (snapshot.list.is_some() || open);
    let icon_path = match snapshot.list {
        Some(ToolbarListKind::Ordered) => icons::LIST_ORDERED,
        Some(ToolbarListKind::Task) => icons::LIST_CHECK,
        _ => icons::LIST_BULLET,
    };
    let toggle_owner = entity.clone();

    let trigger = div()
        .id("tb-list")
        .h(px(26.))
        .px(px(6.))
        .rounded(px(7.))
        .flex()
        .items_center()
        .gap(px(3.))
        .when(disabled, |el| {
            el.opacity(0.35)
                .text_color(theme.text.muted)
                .cursor_default()
        })
        .when(!disabled, |el| {
            el.cursor(CursorStyle::PointingHand)
                .when(active, |el| {
                    el.bg(theme.states.selected).text_color(theme.accent.primary)
                })
                .when(!active, |el| {
                    el.text_color(theme.text.secondary)
                        .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    toggle_owner.update(cx, |this, cx| {
                        this.editor_toolbar.toggle_menu(ToolbarMenu::List, cx);
                    });
                })
        })
        .child(icons::inherit(icon_path, 14.))
        .child(icons::icon(icons::CHEVRON_DOWN, 9., theme.text.muted));

    let trigger_el: AnyElement = if open {
        trigger.into_any_element()
    } else {
        attach_anchored_tooltip(trigger, "tb-list".into(), "列表样式／移除块".into(), cx)
            .into_any_element()
    };

    let popover = open.then(|| {
        let menu = render_list_menu(snapshot, state, entity, cx);
        DeferredPopoverPin::new(menu)
            .placement(PopoverPlacement::Above)
            .align(PopoverAlign::Start)
            .fill_anchor()
            .gap(8.)
    });

    div()
        .relative()
        .flex()
        .items_center()
        .child(trigger_el)
        .children(popover)
        .into_any_element()
}

fn render_more_button(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    collapsed: &[ToolbarButton],
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let open = state.open_menu == Some(ToolbarMenu::More);
    let toggle_owner = entity.clone();

    let trigger = div()
        .id("tb-more")
        .w(px(28.))
        .h(px(26.))
        .rounded(px(7.))
        .cursor(CursorStyle::PointingHand)
        .flex()
        .items_center()
        .justify_center()
        .when(open, |el| {
            el.bg(theme.states.selected).text_color(theme.text.primary)
        })
        .when(!open, |el| {
            el.text_color(theme.text.secondary)
                .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            toggle_owner.update(cx, |this, cx| {
                this.editor_toolbar.toggle_menu(ToolbarMenu::More, cx);
            });
        })
        .child(icons::inherit(icons::MORE_HORIZONTAL, 14.));

    let trigger_el: AnyElement = if open {
        trigger.into_any_element()
    } else {
        attach_anchored_tooltip(trigger, "tb-more".into(), "更多操作".into(), cx).into_any_element()
    };

    let popover = open.then(|| {
        let menu = render_more_menu(snapshot, state, collapsed, entity, window, cx);
        DeferredPopoverPin::new(menu)
            .placement(PopoverPlacement::Above)
            .align(PopoverAlign::End)
            .fill_anchor()
            .gap(8.)
    });

    div()
        .relative()
        .flex()
        .items_center()
        .child(trigger_el)
        .children(popover)
        .into_any_element()
}

fn non_empty_bounds_contains(bounds: Bounds<Pixels>, pos: Point<Pixels>) -> bool {
    f32::from(bounds.size.width) > 0.0
        && f32::from(bounds.size.height) > 0.0
        && bounds.contains(&pos)
}

/// 仅当点击同时落于胶囊工具栏、主菜单与二级子菜单之外时才关闭菜单（保留无遮罩穿透点击正文与一步切换按钮手感）。
fn should_dismiss_menu(
    pos: Point<Pixels>,
    bar_bounds: Bounds<Pixels>,
    menu_bounds: Bounds<Pixels>,
    submenu_bounds: Bounds<Pixels>,
) -> bool {
    !non_empty_bounds_contains(bar_bounds, pos)
        && !non_empty_bounds_contains(menu_bounds, pos)
        && !non_empty_bounds_contains(submenu_bounds, pos)
}

fn wrap_menu_with_dismiss(
    menu: MenuSurface,
    menu_w: f32,
    state: &EditorToolbarState,
    anim_key: &'static str,
    entity: &Entity<Workspace>,
) -> AnyElement {
    let bar_bounds = state.bar_bounds.clone();
    let menu_bounds = state.menu_bounds.clone();
    let menu_bounds_write = state.menu_bounds.clone();
    let submenu_bounds = state.submenu_bounds.clone();
    let owner_close = entity.clone();
    div()
        .w(px(menu_w))
        .on_mouse_down_out(move |event, _, cx| {
            if should_dismiss_menu(
                event.position,
                bar_bounds.get(),
                menu_bounds.get(),
                submenu_bounds.get(),
            ) {
                owner_close.update(cx, |this, cx| {
                    this.editor_toolbar.close_menus(cx);
                });
            }
        })
        .child(anim::fade_slide_in(
            div()
                .relative()
                .w(px(menu_w))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            menu_bounds_write.set(bounds);
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(menu),
            (anim_key, state.menu_gen),
            6.,
            anim::OVERLAY,
        ))
        .into_any_element()
}

/// 判断二级子菜单向右展开是否会超出窗口右边界：
/// 优先使用实测的 `menu_bounds.right()`，首帧未测量时按主菜单对齐方式回退估算。
fn submenu_opens_left_from(
    menu_bounds: Bounds<Pixels>,
    bar_bounds: Bounds<Pixels>,
    vp_w: f32,
    align: PopoverAlign,
    menu_w: f32,
    sub_w: f32,
) -> bool {
    let menu_right = if f32::from(menu_bounds.size.width) > 0.0 {
        f32::from(menu_bounds.right())
    } else {
        match align {
            PopoverAlign::Start => f32::from(bar_bounds.left()) + menu_w,
            PopoverAlign::End => f32::from(bar_bounds.right()).max(menu_w + 8.0),
        }
    };
    menu_right + sub_w + 16.0 > vp_w
}

/// 判断二级子菜单向右展开是否会超出窗口右边界。
fn submenu_opens_left(
    state: &EditorToolbarState,
    window: &Window,
    align: PopoverAlign,
    menu_w: f32,
    sub_w: f32,
) -> bool {
    submenu_opens_left_from(
        state.menu_bounds.get(),
        state.bar_bounds.get(),
        f32::from(window.viewport_size().width),
        align,
        menu_w,
        sub_w,
    )
}

fn render_block_style_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let mut menu = MenuSurface::new("tb-block-style-menu").width(214.).padding(5.);

    let clear_sub = |entity: &Entity<Workspace>| {
        let owner = entity.clone();
        move |hovered: &bool, _: &mut Window, cx: &mut App| {
            if *hovered {
                owner.update(cx, |this, cx| this.editor_toolbar.set_submenu(None, cx));
            }
        }
    };

    let heading_labels = [
        "一级标题",
        "二级标题",
        "三级标题",
        "四级标题",
        "五级标题",
        "六级标题",
    ];
    let heading_ids = [
        ShortcutCommandId::FormatHeading1,
        ShortcutCommandId::FormatHeading2,
        ShortcutCommandId::FormatHeading3,
        ShortcutCommandId::FormatHeading4,
        ShortcutCommandId::FormatHeading5,
        ShortcutCommandId::FormatHeading6,
    ];
    let heading_disabled = snapshot.block_disabled;

    for level in 1..=6u8 {
        let active = snapshot.block == ToolbarBlockKind::Heading(level);
        let owner = entity.clone();
        let shortcut = cx.shortcut_text(heading_ids[(level - 1) as usize]);
        let label = heading_labels[(level - 1) as usize];
        menu = menu.child(
            MenuItem::new(("tb-heading", level as usize), label)
                .checkmark(active)
                .selected(active)
                .disabled(heading_disabled)
                .shortcut(shortcut)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        let cmd = if active {
                            FormatCmd::Paragraph
                        } else {
                            FormatCmd::Heading(level)
                        };
                        apply_editor_format(this, cmd, window, cx);
                    });
                }),
        );
    }

    let shift_disabled = is_heading_shift_disabled(snapshot);
    let promote_owner = entity.clone();
    let demote_owner = entity.clone();
    let para_active = snapshot.block == ToolbarBlockKind::Paragraph;
    let para_owner = entity.clone();
    menu = menu
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-promote-heading", "提升标题")
                .checkmark(false)
                .disabled(shift_disabled)
                .shortcut(cx.shortcut_text(ShortcutCommandId::FormatPromoteHeading))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    promote_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::PromoteHeading, window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-demote-heading", "降低标题")
                .checkmark(false)
                .disabled(shift_disabled)
                .shortcut(cx.shortcut_text(ShortcutCommandId::FormatDemoteHeading))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    demote_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::DemoteHeading, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-paragraph", "段落")
                .checkmark(para_active)
                .selected(para_active)
                .disabled(snapshot.in_table)
                .shortcut(cx.shortcut_text(ShortcutCommandId::FormatParagraph))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    para_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::Paragraph, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.));

    let table_active = snapshot.block == ToolbarBlockKind::Table;
    let table_owner = entity.clone();
    let code_active = snapshot.block == ToolbarBlockKind::Code;
    let code_owner = entity.clone();
    let math_active = snapshot.block == ToolbarBlockKind::Math;
    let math_owner = entity.clone();
    let alert_active = matches!(snapshot.block, ToolbarBlockKind::Alert(_));
    let alert_disabled = snapshot.inline_disabled || snapshot.in_table;
    let alert_sub_open = !alert_disabled && state.open_submenu == Some(ToolbarSubmenu::Alert);
    let alert_hover_owner = entity.clone();
    let alert_click_owner = entity.clone();
    let rule_active = snapshot.block == ToolbarBlockKind::Rule;
    let rule_disabled = snapshot.inline_disabled || snapshot.in_table;
    let rule_owner = entity.clone();
    let open_left = submenu_opens_left(state, window, PopoverAlign::Start, 214., 168.);

    let alert_row = {
        let mut row = div().relative().child(
            MenuItem::new("tb-alert-parent", "警告框")
                .checkmark(alert_active)
                .selected(alert_active || alert_sub_open)
                .disabled(alert_disabled)
                .trailing_icon(icons::CHEVRON_RIGHT)
                .on_hover(move |hovered, _, cx| {
                    if *hovered && !alert_disabled {
                        alert_hover_owner.update(cx, |this, cx| {
                            this.editor_toolbar
                                .set_submenu(Some(ToolbarSubmenu::Alert), cx);
                        });
                    }
                })
                .on_click(move |_, _, cx| {
                    if !alert_disabled {
                        alert_click_owner.update(cx, |this, cx| {
                            let next = (this.editor_toolbar.open_submenu
                                != Some(ToolbarSubmenu::Alert))
                            .then_some(ToolbarSubmenu::Alert);
                            this.editor_toolbar.set_submenu(next, cx);
                        });
                    }
                }),
        );
        if alert_sub_open {
            let mut sub = MenuSurface::new("tb-alert-submenu").width(164.).padding(5.);
            let kinds = [
                (AlertKind::Note, "提醒内容"),
                (AlertKind::Tip, "建议内容"),
                (AlertKind::Important, "重要内容"),
                (AlertKind::Warning, "警告内容"),
                (AlertKind::Caution, "注意内容"),
            ];
            for (idx, (kind, label)) in kinds.into_iter().enumerate() {
                let checked = snapshot.block == ToolbarBlockKind::Alert(kind);
                let owner = entity.clone();
                sub = sub.child(
                    MenuItem::new(("tb-alert-kind", idx), label)
                        .checkmark(checked)
                        .selected(checked)
                        .on_click(move |_, window, cx| {
                            owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(this, FormatCmd::Alert(kind), window, cx);
                            });
                        }),
                );
            }
            let submenu_bounds_write = state.submenu_bounds.clone();
            let sub_wrap = div()
                .absolute()
                .bottom_0()
                .when(open_left, |el| el.right_full().pr(px(6.)))
                .when(!open_left, |el| el.left_full().pl(px(6.)))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            submenu_bounds_write.set(bounds);
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(sub);
            row = row.child(sub_wrap);
        }
        row
    };

    menu = menu
        .child(
            MenuItem::new("tb-table", "表格")
                .checkmark(table_active)
                .selected(table_active)
                .shortcut(cx.shortcut_text(ShortcutCommandId::InsertTable))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    table_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.open_table_modal(window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-code-block", "代码块")
                .checkmark(code_active)
                .selected(code_active)
                .disabled(snapshot.in_table)
                .shortcut(cx.shortcut_text(ShortcutCommandId::InsertCodeFence))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    code_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::CodeFence, window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-math-block", "公式块")
                .checkmark(math_active)
                .selected(math_active)
                .disabled(snapshot.in_table)
                .shortcut(cx.shortcut_text(ShortcutCommandId::InsertMathBlock))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    math_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::MathBlock, window, cx);
                    });
                }),
        )
        .child(alert_row)
        .child(
            MenuItem::new("tb-hr", "水平分割线")
                .checkmark(rule_active)
                .selected(rule_active)
                .disabled(rule_disabled)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    rule_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::HorizontalRule, window, cx);
                    });
                }),
        );

    wrap_menu_with_dismiss(menu, 214., state, "tb-block-menu-anim", entity)
}

fn render_list_menu_items(
    snapshot: EditorToolbarSnapshot,
    prefix: &'static str,
    entity: &Entity<Workspace>,
    cx: &App,
) -> Vec<AnyElement> {
    let disabled = is_button_disabled(ToolbarButton::List, snapshot);
    let items = [
        (
            "ordered",
            "有序列表",
            cx.shortcut_text(ShortcutCommandId::FormatOrderedList),
            icons::LIST_ORDERED,
            snapshot.list == Some(ToolbarListKind::Ordered),
            FormatCmd::OrderedList,
        ),
        (
            "unordered",
            "无序列表",
            cx.shortcut_text(ShortcutCommandId::FormatUnorderedList),
            icons::LIST_BULLET,
            snapshot.list == Some(ToolbarListKind::Unordered),
            FormatCmd::UnorderedList,
        ),
        (
            "task",
            "任务列表",
            SharedString::default(),
            icons::LIST_CHECK,
            snapshot.list == Some(ToolbarListKind::Task),
            FormatCmd::TaskList,
        ),
    ];

    let mut out: Vec<AnyElement> = items
        .into_iter()
        .map(|(suffix, label, shortcut, icon_path, active, cmd)| {
            let owner = entity.clone();
            let id: SharedString = format!("{prefix}-{suffix}").into();
            MenuItem::new(id, label)
                .checkmark(active)
                .selected(active)
                .disabled(disabled)
                .leading_icon(icon_path)
                .shortcut(shortcut)
                .on_click(move |_, window, cx| {
                    owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, cmd, window, cx);
                    });
                })
                .into_any_element()
        })
        .collect();

    let indent_disabled = is_indent_disabled(snapshot);
    let indent_owner = entity.clone();
    let outdent_owner = entity.clone();
    out.push(Divider::horizontal().my(3.).into_any_element());
    out.push(
        MenuItem::new(SharedString::from(format!("{prefix}-indent")), "增加缩进")
            .checkmark(false)
            .disabled(indent_disabled)
            .leading_icon(icons::INDENT)
            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatIndent))
            .on_click(move |_, window, cx| {
                indent_owner.update(cx, |this, cx| {
                    this.editor_toolbar.close_menus(cx);
                    apply_editor_format(this, FormatCmd::Indent, window, cx);
                });
            })
            .into_any_element(),
    );
    out.push(
        MenuItem::new(SharedString::from(format!("{prefix}-outdent")), "减少缩进")
            .checkmark(false)
            .disabled(indent_disabled)
            .leading_icon(icons::OUTDENT)
            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatOutdent))
            .on_click(move |_, window, cx| {
                outdent_owner.update(cx, |this, cx| {
                    this.editor_toolbar.close_menus(cx);
                    apply_editor_format(this, FormatCmd::Outdent, window, cx);
                });
            })
            .into_any_element(),
    );
    out
}

fn render_list_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    cx: &App,
) -> AnyElement {
    let menu = MenuSurface::new("tb-list-menu")
        .width(196.)
        .padding(5.)
        .children(render_list_menu_items(snapshot, "tb-list-opt", entity, cx));
    wrap_menu_with_dismiss(menu, 196., state, "tb-list-menu-anim", entity)
}

fn render_more_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    collapsed: &[ToolbarButton],
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let mut menu = MenuSurface::new("tb-more-menu").width(228.).padding(5.);
    let open_left = submenu_opens_left(state, window, PopoverAlign::End, 228., 210.);

    let clear_sub = |entity: &Entity<Workspace>| {
        let owner = entity.clone();
        move |hovered: &bool, _: &mut Window, cx: &mut App| {
            if *hovered {
                owner.update(cx, |this, cx| this.editor_toolbar.set_submenu(None, cx));
            }
        }
    };

    if !collapsed.is_empty() {
        // 按主栏从左到右的自然顺序呈现已折叠按钮。
        let ordered = [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Code,
            ToolbarButton::Link,
            ToolbarButton::Image,
            ToolbarButton::Quote,
            ToolbarButton::List,
        ];
        for btn in ordered.into_iter().filter(|b| collapsed.contains(b)) {
            let disabled = is_button_disabled(btn, snapshot);
            match btn {
                ToolbarButton::Bold => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-bold", "加粗")
                            .checkmark(snapshot.bold)
                            .selected(snapshot.bold)
                            .disabled(disabled)
                            .leading_icon(icons::BOLD)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatBold))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Bold, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Italic => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-italic", "斜体")
                            .checkmark(snapshot.italic)
                            .selected(snapshot.italic)
                            .disabled(disabled)
                            .leading_icon(icons::ITALIC)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatItalic))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Italic, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Code => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-code", "代码")
                            .checkmark(snapshot.code)
                            .selected(snapshot.code)
                            .disabled(disabled)
                            .leading_icon(icons::CODE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatInlineCode))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Code, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Link => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-link", "超链接")
                            .checkmark(snapshot.link)
                            .selected(snapshot.link)
                            .disabled(disabled)
                            .leading_icon(icons::LINK)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatInsertLink))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Link, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Image => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-image", "图像")
                            .checkmark(false)
                            .disabled(disabled)
                            .leading_icon(icons::IMAGE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::InsertPicture))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    this.import_picture(window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Quote => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-quote", "引用")
                            .checkmark(snapshot.quote)
                            .selected(snapshot.quote)
                            .disabled(disabled)
                            .leading_icon(icons::QUOTE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatQuote))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Quote, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::List => {
                    let sub_open = !disabled
                        && state.open_submenu == Some(ToolbarSubmenu::CollapsedList);
                    let list_active = !disabled && snapshot.list.is_some();
                    let hover_owner = entity.clone();
                    let click_owner = entity.clone();
                    let mut row = div().relative().child(
                        MenuItem::new("tb-more-list", "列表")
                            .checkmark(list_active)
                            .selected(list_active || sub_open)
                            .disabled(disabled)
                            .leading_icon(icons::LIST_BULLET)
                            .trailing_icon(icons::CHEVRON_RIGHT)
                            .on_hover(move |hovered, _, cx| {
                                if *hovered && !disabled {
                                    hover_owner.update(cx, |this, cx| {
                                        this.editor_toolbar
                                            .set_submenu(Some(ToolbarSubmenu::CollapsedList), cx);
                                    });
                                }
                            })
                            .on_click(move |_, _, cx| {
                                if !disabled {
                                    click_owner.update(cx, |this, cx| {
                                        let next = (this.editor_toolbar.open_submenu
                                            != Some(ToolbarSubmenu::CollapsedList))
                                        .then_some(ToolbarSubmenu::CollapsedList);
                                        this.editor_toolbar.set_submenu(next, cx);
                                    });
                                }
                            }),
                    );
                    if sub_open {
                        let sub = MenuSurface::new("tb-collapsed-list-submenu")
                            .width(196.)
                            .padding(5.)
                            .children(render_list_menu_items(snapshot, "tb-sub-list", entity, cx));
                        let submenu_bounds_write = state.submenu_bounds.clone();
                        row = row.child(
                            div()
                                .absolute()
                                .top_0()
                                .when(open_left, |el| el.right_full().pr(px(6.)))
                                .when(!open_left, |el| el.left_full().pl(px(6.)))
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            submenu_bounds_write.set(bounds);
                                        },
                                        |_, _, _, _| (),
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                                .child(sub),
                        );
                    }
                    menu = menu.child(row);
                }
            }
        }
        menu = menu.child(Divider::horizontal().my(3.));
    }

    let inline_disabled = is_inline_submenu_disabled(snapshot);
    let inline_sub_open = !inline_disabled && state.open_submenu == Some(ToolbarSubmenu::InlineFormat);
    let inline_any_active = snapshot.underline
        || snapshot.strike
        || snapshot.highlight
        || snapshot.superscript
        || snapshot.subscript;
    let inline_hover_owner = entity.clone();
    let inline_click_owner = entity.clone();
    let inline_row = {
        let mut row = div().relative().child(
            MenuItem::new("tb-more-inline", "行内格式")
                .checkmark(false)
                .selected(inline_any_active || inline_sub_open)
                .disabled(inline_disabled)
                .trailing_icon(icons::CHEVRON_RIGHT)
                .on_hover(move |hovered, _, cx| {
                    if *hovered && !inline_disabled {
                        inline_hover_owner.update(cx, |this, cx| {
                            this.editor_toolbar
                                .set_submenu(Some(ToolbarSubmenu::InlineFormat), cx);
                        });
                    }
                })
                .on_click(move |_, _, cx| {
                    if !inline_disabled {
                        inline_click_owner.update(cx, |this, cx| {
                            let next = (this.editor_toolbar.open_submenu
                                != Some(ToolbarSubmenu::InlineFormat))
                            .then_some(ToolbarSubmenu::InlineFormat);
                            this.editor_toolbar.set_submenu(next, cx);
                        });
                    }
                }),
        );
        if inline_sub_open {
            let items = [
                (
                    "tb-sub-underline",
                    "下划线",
                    cx.shortcut_text(ShortcutCommandId::FormatUnderline),
                    snapshot.underline,
                    FormatCmd::Underline,
                ),
                (
                    "tb-sub-strike",
                    "删除线",
                    cx.shortcut_text(ShortcutCommandId::FormatStrike),
                    snapshot.strike,
                    FormatCmd::Strike,
                ),
                (
                    "tb-sub-highlight",
                    "高亮",
                    SharedString::default(),
                    snapshot.highlight,
                    FormatCmd::Highlight,
                ),
                (
                    "tb-sub-superscript",
                    "上标",
                    SharedString::default(),
                    snapshot.superscript,
                    FormatCmd::Superscript,
                ),
                (
                    "tb-sub-subscript",
                    "下标",
                    SharedString::default(),
                    snapshot.subscript,
                    FormatCmd::Subscript,
                ),
            ];
            let mut sub = MenuSurface::new("tb-inline-format-submenu")
                .width(204.)
                .padding(5.);
            for (id, label, shortcut, checked, cmd) in items {
                let owner = entity.clone();
                sub = sub.child(
                    MenuItem::new(id, label)
                        .checkmark(checked)
                        .selected(checked)
                        .shortcut(shortcut)
                        .on_click(move |_, window, cx| {
                            owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(this, cmd, window, cx);
                            });
                        }),
                );
            }
            let submenu_bounds_write = state.submenu_bounds.clone();
            row = row.child(
                div()
                    .absolute()
                    .top_0()
                    .when(open_left, |el| el.right_full().pr(px(6.)))
                    .when(!open_left, |el| el.left_full().pl(px(6.)))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                submenu_bounds_write.set(bounds);
                            },
                            |_, _, _, _| (),
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(sub),
            );
        }
        row
    };

    let insert_disabled = snapshot.readonly;
    let insert_sub_open = !insert_disabled && state.open_submenu == Some(ToolbarSubmenu::Insert);
    let insert_hover_owner = entity.clone();
    let insert_click_owner = entity.clone();
    let insert_row = {
        let def_disabled = is_insert_def_disabled(snapshot);
        let block_disabled = is_insert_block_disabled(snapshot);
        let footnote_owner = entity.clone();
        let link_ref_owner = entity.clone();
        let toc_owner = entity.clone();
        let fm_owner = entity.clone();
        let mut row = div().relative().child(
            MenuItem::new("tb-more-insert", "插入")
                .checkmark(false)
                .selected(insert_sub_open)
                .disabled(insert_disabled)
                .trailing_icon(icons::CHEVRON_RIGHT)
                .on_hover(move |hovered, _, cx| {
                    if *hovered && !insert_disabled {
                        insert_hover_owner.update(cx, |this, cx| {
                            this.editor_toolbar
                                .set_submenu(Some(ToolbarSubmenu::Insert), cx);
                        });
                    }
                })
                .on_click(move |_, _, cx| {
                    if !insert_disabled {
                        insert_click_owner.update(cx, |this, cx| {
                            let next = (this.editor_toolbar.open_submenu
                                != Some(ToolbarSubmenu::Insert))
                            .then_some(ToolbarSubmenu::Insert);
                            this.editor_toolbar.set_submenu(next, cx);
                        });
                    }
                }),
        );
        if insert_sub_open {
            let sub = MenuSurface::new("tb-insert-submenu")
                .width(204.)
                .padding(5.)
                .child(
                    MenuItem::new("tb-sub-footnote", "脚注")
                        .disabled(def_disabled)
                        .on_click(move |_, window, cx| {
                            footnote_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(this, FormatCmd::InsertFootnote, window, cx);
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-link-ref", "链接引用")
                        .disabled(def_disabled)
                        .on_click(move |_, window, cx| {
                            link_ref_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(
                                    this,
                                    FormatCmd::InsertLinkReference,
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-toc", "内容目录")
                        .disabled(block_disabled)
                        .on_click(move |_, window, cx| {
                            toc_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(this, FormatCmd::InsertToc, window, cx);
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-front-matter", "YAML Front Matter")
                        .disabled(block_disabled)
                        .on_click(move |_, window, cx| {
                            fm_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                this.active_editor()
                                    .update(cx, |ed, cx| ed.insert_front_matter(window, cx));
                            });
                        }),
                );
            let submenu_bounds_write = state.submenu_bounds.clone();
            row = row.child(
                div()
                    .absolute()
                    .top_0()
                    .when(open_left, |el| el.right_full().pr(px(6.)))
                    .when(!open_left, |el| el.left_full().pl(px(6.)))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                submenu_bounds_write.set(bounds);
                            },
                            |_, _, _, _| (),
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(sub),
            );
        }
        row
    };

    let para_before_owner = entity.clone();
    let para_after_owner = entity.clone();
    let cut_owner = entity.clone();
    let copy_owner = entity.clone();
    let paste_owner = entity.clone();
    let copy_paste_hover_owner = entity.clone();
    let copy_paste_click_owner = entity.clone();
    let clear_owner = entity.clone();
    let delete_owner = entity.clone();
    let hide_owner = entity.clone();

    let copy_paste_sub_open = state.open_submenu == Some(ToolbarSubmenu::CopyPasteAs);
    let copy_paste_row = {
        let copy_md_owner = entity.clone();
        let copy_html_owner = entity.clone();
        let copy_simple_owner = entity.clone();
        let copy_plain_owner = entity.clone();
        let paste_plain_owner = entity.clone();
        let mut row = div().relative().child(
            MenuItem::new("tb-more-copy-paste-as", "复制／粘贴为…")
                .checkmark(false)
                .selected(copy_paste_sub_open)
                .trailing_icon(icons::CHEVRON_RIGHT)
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        copy_paste_hover_owner.update(cx, |this, cx| {
                            this.editor_toolbar
                                .set_submenu(Some(ToolbarSubmenu::CopyPasteAs), cx);
                        });
                    }
                })
                .on_click(move |_, _, cx| {
                    copy_paste_click_owner.update(cx, |this, cx| {
                        let next = (this.editor_toolbar.open_submenu
                            != Some(ToolbarSubmenu::CopyPasteAs))
                        .then_some(ToolbarSubmenu::CopyPasteAs);
                        this.editor_toolbar.set_submenu(next, cx);
                    });
                }),
        );
        if copy_paste_sub_open {
            let sub = MenuSurface::new("tb-copy-paste-as-submenu")
                .width(210.)
                .padding(5.)
                .child(
                    MenuItem::new("tb-sub-copy-md", "复制为 Markdown")
                        .on_click(move |_, window, cx| {
                            copy_md_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                this.active_editor()
                                    .update(cx, |ed, cx| ed.copy_as_markdown_cmd(window, cx));
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-copy-html", "复制为 HTML 代码")
                        .on_click(move |_, window, cx| {
                            copy_html_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                this.active_editor()
                                    .update(cx, |ed, cx| ed.copy_as_html_cmd(window, cx));
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-copy-simple", "复制内容并简化格式")
                        .on_click(move |_, window, cx| {
                            copy_simple_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                this.active_editor().update(cx, |ed, cx| {
                                    ed.copy_without_theme_styling_cmd(window, cx);
                                });
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-copy-plain", "复制为纯文本")
                        .shortcut(cx.shortcut_text(ShortcutCommandId::EditCopyPlain))
                        .on_click(move |_, window, cx| {
                            copy_plain_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                this.active_editor()
                                    .update(cx, |ed, cx| ed.copy_plain_cmd(window, cx));
                            });
                        }),
                )
                .child(Divider::horizontal().my(3.))
                .child(
                    MenuItem::new("tb-sub-paste-plain", "粘贴为纯文本")
                        .disabled(snapshot.readonly)
                        .on_click(move |_, window, cx| {
                            paste_plain_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                this.active_editor()
                                    .update(cx, |ed, cx| ed.paste_as_plain_cmd(window, cx));
                            });
                        }),
                );
            let submenu_bounds_write = state.submenu_bounds.clone();
            row = row.child(
                div()
                    .absolute()
                    .bottom_0()
                    .when(open_left, |el| el.right_full().pr(px(6.)))
                    .when(!open_left, |el| el.left_full().pl(px(6.)))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                submenu_bounds_write.set(bounds);
                            },
                            |_, _, _, _| (),
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(sub),
            );
        }
        row
    };

    menu = menu
        .child(inline_row)
        .child(insert_row)
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-para-before", "在上方插入段落")
                .checkmark(false)
                .disabled(is_insert_block_disabled(snapshot))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    para_before_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::InsertParagraphBefore, window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-para-after", "在下方插入段落")
                .checkmark(false)
                .disabled(snapshot.readonly)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    para_after_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::InsertParagraphAfter, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-cut", "剪切")
                .checkmark(false)
                .disabled(is_cut_disabled(snapshot))
                .leading_icon(icons::CUT)
                .shortcut(cx.shortcut_text(ShortcutCommandId::EditCut))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    cut_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.active_editor()
                            .update(cx, |ed, cx| ed.cut_selection_cmd(window, cx));
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-copy", "复制")
                .checkmark(false)
                .leading_icon(icons::COPY)
                .shortcut(cx.shortcut_text(ShortcutCommandId::EditCopy))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    copy_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.active_editor()
                            .update(cx, |ed, cx| ed.copy_selection_cmd(window, cx));
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-paste", "粘贴")
                .checkmark(false)
                .disabled(snapshot.readonly)
                .leading_icon(icons::PASTE)
                .shortcut(cx.shortcut_text(ShortcutCommandId::EditPaste))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    paste_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.active_editor()
                            .update(cx, |ed, cx| ed.paste_clipboard_cmd(window, cx));
                    });
                }),
        )
        .child(copy_paste_row)
        .child(
            MenuItem::new("tb-more-clear-format", "清除样式")
                .checkmark(false)
                .disabled(snapshot.readonly || snapshot.inline_disabled)
                .shortcut(cx.shortcut_text(ShortcutCommandId::FormatClearFormat))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    clear_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::ClearFormat, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-delete-block", "删除块")
                .checkmark(false)
                .disabled(snapshot.readonly)
                .leading_icon(icons::TRASH)
                .danger(true)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    delete_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::DeleteBlock, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-hide", "隐藏工具栏")
                .checkmark(false)
                .on_hover(clear_sub(entity))
                .on_click(move |_, _, cx| {
                    hide_owner.update(cx, |this, cx| {
                        this.editor_toolbar.enter_hint_mode(cx);
                    });
                }),
        );

    wrap_menu_with_dismiss(menu, 228., state, "tb-more-menu-anim", entity)
}

fn apply_editor_format(
    ws: &mut Workspace,
    cmd: FormatCmd,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    ws.active_editor()
        .update(cx, |ed, cx| ed.apply_toolbar_format(cmd, window, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_layout_shows_all_buttons_with_clean_dividers() {
        let layout = compute_toolbar_layout(1000.0);
        assert!(layout.collapsed.is_empty());
        assert_eq!(layout.visible.first(), Some(&BarEntry::BlockStyle));
        assert_eq!(layout.visible.last(), Some(&BarEntry::More));
        for pair in layout.visible.windows(2) {
            assert!(
                !(pair[0] == BarEntry::Divider && pair[1] == BarEntry::Divider),
                "不应出现连续分隔线: {:?}",
                layout.visible
            );
        }
    }

    #[test]
    fn narrow_layout_collapses_in_exact_typora_priority_order() {
        let mut widths: [f32; 8] = [440.0, 390.0, 360.0, 325.0, 295.0, 260.0, 225.0, 180.0];
        widths.sort_by(|a, b| b.total_cmp(a));
        let mut prev_len = 0;
        for w in widths {
            let layout = compute_toolbar_layout(w);
            assert!(layout.collapsed.len() >= prev_len);
            prev_len = layout.collapsed.len();
            // 任何时刻折叠列表都必须是 COLLAPSE_ORDER 的严格前缀。
            assert_eq!(layout.collapsed.as_slice(), &COLLAPSE_ORDER[..prev_len]);
            // 分隔线清洗：首尾与相邻位置绝不能有多余分隔线。
            assert_ne!(layout.visible.first(), Some(&BarEntry::Divider));
            assert_ne!(layout.visible.last(), Some(&BarEntry::Divider));
            for pair in layout.visible.windows(2) {
                assert!(!(pair[0] == BarEntry::Divider && pair[1] == BarEntry::Divider));
            }
        }
        // 最窄时 7 个按钮全部折叠进更多菜单，仅保留块样式、分隔线、更多。
        let min_layout = compute_toolbar_layout(160.0);
        assert_eq!(min_layout.collapsed, COLLAPSE_ORDER);
        assert_eq!(
            min_layout.visible,
            vec![BarEntry::BlockStyle, BarEntry::Divider, BarEntry::More]
        );
    }

    #[test]
    fn bottom_offset_avoids_status_bar_only_when_narrow_and_visible() {
        assert_eq!(toolbar_bottom_offset(false, 600.0), 14.0);
        assert_eq!(toolbar_bottom_offset(false, 1200.0), 14.0);
        assert_eq!(toolbar_bottom_offset(true, 1000.0), 14.0);
        assert_eq!(toolbar_bottom_offset(true, 1200.0), 14.0);
        assert_eq!(toolbar_bottom_offset(true, 999.0), 40.0);
    }

    #[test]
    fn context_disables_buttons_in_literal_blocks_and_tables() {
        let normal = EditorToolbarSnapshot::default();
        assert!(!is_button_disabled(ToolbarButton::Bold, normal));
        assert!(!is_button_disabled(ToolbarButton::Quote, normal));
        assert!(!is_button_disabled(ToolbarButton::List, normal));

        let in_code = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Code,
            inline_disabled: true,
            block_disabled: true,
            ..Default::default()
        };
        for btn in [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Code,
            ToolbarButton::Link,
            ToolbarButton::Image,
            ToolbarButton::Quote,
            ToolbarButton::List,
        ] {
            assert!(is_button_disabled(btn, in_code), "{btn:?} 在代码块内应禁用");
        }

        let in_table = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Table,
            in_table: true,
            block_disabled: true,
            ..Default::default()
        };
        assert!(!is_button_disabled(ToolbarButton::Bold, in_table));
        assert!(!is_button_disabled(ToolbarButton::Link, in_table));
        assert!(is_button_disabled(ToolbarButton::Quote, in_table));
        assert!(is_button_disabled(ToolbarButton::List, in_table));

        let readonly = EditorToolbarSnapshot {
            readonly: true,
            ..Default::default()
        };
        for btn in [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Code,
            ToolbarButton::Link,
            ToolbarButton::Image,
            ToolbarButton::Quote,
            ToolbarButton::List,
        ] {
            assert!(is_button_disabled(btn, readonly), "{btn:?} 在只读模式下应禁用");
        }
    }

    #[test]
    fn block_labels_match_typora_zh_hans() {
        assert_eq!(ToolbarBlockKind::Heading(1).label(), "一级标题");
        assert_eq!(ToolbarBlockKind::Heading(6).label(), "六级标题");
        assert_eq!(ToolbarBlockKind::Alert(AlertKind::Note).label(), "提醒内容");
        assert_eq!(ToolbarBlockKind::Alert(AlertKind::Warning).label(), "警告内容");
        assert_eq!(ToolbarBlockKind::Rule.label(), "水平分割线");
    }

    #[test]
    fn dismiss_hit_test_respects_bar_menu_and_submenu_bounds() {
        use gpui::{point, size};

        let bar = Bounds::new(point(px(300.), px(660.)), size(px(360.), px(34.)));
        let menu = Bounds::new(point(px(300.), px(360.)), size(px(214.), px(292.)));
        let submenu = Bounds::new(point(px(514.), px(480.)), size(px(170.), px(150.)));

        // 点击工具栏、主菜单、二级子菜单内均不应触发外部关闭。
        assert!(!should_dismiss_menu(point(px(450.), px(675.)), bar, menu, submenu));
        assert!(!should_dismiss_menu(point(px(480.), px(420.)), bar, menu, submenu));
        assert!(!should_dismiss_menu(point(px(560.), px(520.)), bar, menu, submenu));

        // 点击三者之外的正文区域触发关闭。
        assert!(should_dismiss_menu(point(px(120.), px(200.)), bar, menu, submenu));

        // 清零后的默认空边界不应误判命中 (0, 0)。
        assert!(should_dismiss_menu(
            point(px(0.), px(0.)),
            Bounds::default(),
            Bounds::default(),
            Bounds::default(),
        ));
    }

    #[test]
    fn submenu_direction_uses_measured_menu_right_and_align_fallback() {
        use gpui::{point, size};

        let bar = Bounds::new(point(px(360.), px(660.)), size(px(360.), px(34.)));
        // 实测 menu_bounds 优先于 bar_bounds 估算。
        let measured_near_right = Bounds::new(point(px(560.), px(360.)), size(px(228.), px(280.)));
        assert!(submenu_opens_left_from(
            measured_near_right,
            bar,
            900.0,
            PopoverAlign::End,
            228.0,
            210.0,
        ));
        assert!(!submenu_opens_left_from(
            measured_near_right,
            bar,
            1100.0,
            PopoverAlign::End,
            228.0,
            210.0,
        ));

        // 首帧未测量时：End 对齐基于 bar.right()，Start 对齐基于 bar.left() + menu_w。
        let empty = Bounds::default();
        // bar.right() = 720, 720 + 210 + 16 = 946 > 900 -> 向左弹。
        assert!(submenu_opens_left_from(
            empty,
            bar,
            900.0,
            PopoverAlign::End,
            228.0,
            210.0,
        ));
        // bar.left() + 214 = 574, 574 + 168 + 16 = 758 <= 900 -> 向右弹。
        assert!(!submenu_opens_left_from(
            empty,
            bar,
            900.0,
            PopoverAlign::Start,
            214.0,
            168.0,
        ));
    }

    #[test]
    fn extended_menu_disable_rules_respect_context_flags() {
        let normal = EditorToolbarSnapshot {
            can_cut: true,
            ..Default::default()
        };
        assert!(!is_heading_shift_disabled(normal));
        assert!(is_indent_disabled(normal));
        assert!(!is_inline_submenu_disabled(normal));
        assert!(!is_insert_def_disabled(normal));
        assert!(!is_insert_block_disabled(normal));
        assert!(!is_cut_disabled(normal));

        // 列表与引用内允许增加/减少缩进；表格与只读模式下禁用。
        let in_list = EditorToolbarSnapshot {
            list: Some(ToolbarListKind::Unordered),
            ..Default::default()
        };
        let in_quote = EditorToolbarSnapshot {
            quote: true,
            ..Default::default()
        };
        assert!(!is_indent_disabled(in_list));
        assert!(!is_indent_disabled(in_quote));

        let in_table = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Table,
            in_table: true,
            block_disabled: true,
            quote: true,
            list: Some(ToolbarListKind::Unordered),
            ..Default::default()
        };
        assert!(is_heading_shift_disabled(in_table));
        assert!(is_indent_disabled(in_table));

        // Front Matter 禁用行内插入、脚注/链接引用、内容目录与上方插入段落。
        let in_fm = EditorToolbarSnapshot {
            in_front_matter: true,
            inline_disabled: true,
            block_disabled: true,
            ..Default::default()
        };
        assert!(is_inline_submenu_disabled(in_fm));
        assert!(is_insert_def_disabled(in_fm));
        assert!(is_insert_block_disabled(in_fm));
        assert!(is_heading_shift_disabled(in_fm));

        // 脚注或链接定义块禁用脚注与链接引用，但允许内容目录与 Front Matter。
        let in_def = EditorToolbarSnapshot {
            in_footnote_or_link_def: true,
            ..Default::default()
        };
        assert!(is_insert_def_disabled(in_def));
        assert!(!is_insert_block_disabled(in_def));

        // 剪切直接由 snapshot.can_cut 决定（只读或无选区且非整行剪切时禁用）。
        assert!(is_cut_disabled(EditorToolbarSnapshot::default()));
        assert!(!is_cut_disabled(EditorToolbarSnapshot {
            can_cut: true,
            ..Default::default()
        }));

        // 主栏模板按钮数与折叠顺序保持不变。
        assert_eq!(FULL_TEMPLATE.len(), 12);
        assert_eq!(COLLAPSE_ORDER.len(), 7);
    }
}
