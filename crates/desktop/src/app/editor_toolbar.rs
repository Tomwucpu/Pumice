//! 编辑器底部居中浮动胶囊工具栏（完整复刻 Typora 1.12+ 布局、上弹菜单、窄宽自适应折叠与隐藏提示态）。

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, SharedString, StatefulInteractiveElement,
    Styled, Window, canvas, div, prelude::FluentBuilder as _, px,
};
use pumice_core::{AlertKind, FormatCmd};

use super::Workspace;
use crate::{
    features::editor::{EditorToolbarSnapshot, ToolbarBlockKind, ToolbarListKind},
    ui::{
        DeferredPopoverPin, Divider, IconButton, IconButtonSize, MenuItem, MenuSurface,
        PopoverAlign, PopoverPlacement, anim, attach_anchored_tooltip, icons,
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
    pub menu_gen: usize,
    pub last_snapshot: Option<EditorToolbarSnapshot>,
}

impl EditorToolbarState {
    pub fn toggle_menu(&mut self, menu: ToolbarMenu, cx: &mut Context<Workspace>) {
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
        cx.notify();
        true
    }

    pub fn set_submenu(&mut self, submenu: Option<ToolbarSubmenu>, cx: &mut Context<Workspace>) {
        if self.open_submenu != submenu {
            self.open_submenu = submenu;
            cx.notify();
        }
    }

    pub fn enter_hint_mode(&mut self, cx: &mut Context<Workspace>) {
        self.open_menu = None;
        self.open_submenu = None;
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
    cx: &mut App,
) -> AnyElement {
    let bottom = toolbar_bottom_offset(show_status_bar, content_w);
    let inner = if state.hint_mode {
        render_hidden_hint(entity, cx)
    } else {
        render_capsule_bar(snapshot, state, content_w, entity, cx)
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
        .pl(px(12.))
        .pr(px(6.))
        .rounded(px(10.))
        .bg(theme.surfaces.window_bg)
        .border_1()
        .border_color(theme.borders.subtle)
        .shadow(theme.shadow_popover())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(px(12.))
        .text_color(theme.text.secondary)
        .child("工具栏已隐藏，可从")
        .child(
            div()
                .id("toolbar-hint-open-settings")
                .px(px(4.))
                .py(px(1.))
                .rounded(px(4.))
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
                .tooltip("关闭提示")
                .on_click(move |_, window, cx| {
                    owner_close.update(cx, |this, cx| {
                        this.dismiss_toolbar_hint_and_hide(cx);
                        this.editor.read(cx).focus_view(window);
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
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let layout = compute_toolbar_layout(content_w);
    let bar_bounds = state.bar_bounds.clone();

    let mut pill = div()
        .id("editor-toolbar-pill")
        .relative()
        .h(px(36.))
        .px(px(6.))
        .rounded(px(10.))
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
                pill = pill.child(render_block_style_button(snapshot, state, entity, cx));
            }
            BarEntry::Divider => {
                pill = pill.child(
                    div()
                        .id(("tb-sep", idx))
                        .w(px(1.))
                        .h(px(16.))
                        .mx(px(4.))
                        .bg(fade(theme.borders.subtle, 0.9)),
                );
            }
            BarEntry::Button(btn) => {
                pill = pill.child(render_toolbar_button(btn, snapshot, state, entity, cx));
            }
            BarEntry::More => {
                pill = pill.child(render_more_button(
                    snapshot,
                    state,
                    &layout.collapsed,
                    entity,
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
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let open = state.open_menu == Some(ToolbarMenu::BlockStyle);
    let toggle_owner = entity.clone();

    let trigger = div()
        .id("tb-block-style")
        .h(px(26.))
        .px(px(8.))
        .min_w(px(84.))
        .rounded(px(6.))
        .cursor(CursorStyle::PointingHand)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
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
        .child(snapshot.block.label())
        .child(icons::icon(icons::CHEVRON_DOWN, 10., theme.text.muted));

    let trigger_el: AnyElement = if open {
        trigger.into_any_element()
    } else {
        attach_anchored_tooltip(trigger, "tb-block-style".into(), "段落样式".into(), cx)
            .into_any_element()
    };

    let popover = open.then(|| {
        let menu = render_block_style_menu(snapshot, state, entity, cx);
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

fn render_toolbar_button(
    btn: ToolbarButton,
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    cx: &mut App,
) -> AnyElement {
    if btn == ToolbarButton::List {
        return render_list_button(snapshot, state, entity, cx);
    }

    let (id, icon_path, tip, active): (&'static str, &'static str, &'static str, bool) = match btn {
        ToolbarButton::Bold => ("tb-bold", icons::BOLD, "加粗 (**text** · Ctrl+B)", snapshot.bold),
        ToolbarButton::Italic => ("tb-italic", icons::ITALIC, "斜体 (*text* · Ctrl+I)", snapshot.italic),
        ToolbarButton::Code => ("tb-code", icons::CODE, "行内代码 (`code` · Ctrl+Shift+`)", snapshot.code),
        ToolbarButton::Link => ("tb-link", icons::LINK, "超链接 ([text](url) · Ctrl+K)", snapshot.link),
        ToolbarButton::Image => ("tb-image", icons::IMAGE, "插入图像 (Ctrl+Shift+I)", false),
        ToolbarButton::Quote => ("tb-quote", icons::QUOTE, "引用 (> · Ctrl+Shift+Q)", snapshot.quote),
        ToolbarButton::List => unreachable!(),
    };

    let theme = *cx.theme();
    let owner = entity.clone();
    let button = div()
        .id(id)
        .w(px(28.))
        .h(px(26.))
        .rounded(px(6.))
        .cursor(CursorStyle::PointingHand)
        .flex()
        .items_center()
        .justify_center()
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
                    ToolbarButton::Bold => apply_editor_format(this, FormatCmd::Bold, window, cx),
                    ToolbarButton::Italic => {
                        apply_editor_format(this, FormatCmd::Italic, window, cx);
                    }
                    ToolbarButton::Code => apply_editor_format(this, FormatCmd::Code, window, cx),
                    ToolbarButton::Link => apply_editor_format(this, FormatCmd::Link, window, cx),
                    ToolbarButton::Image => this.import_picture(window, cx),
                    ToolbarButton::Quote => apply_editor_format(this, FormatCmd::Quote, window, cx),
                    ToolbarButton::List => {}
                }
            });
        })
        .child(icons::inherit(icon_path, 14.));

    attach_anchored_tooltip(button, id.into(), tip.into(), cx).into_any_element()
}

fn render_list_button(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let open = state.open_menu == Some(ToolbarMenu::List);
    let active = snapshot.list.is_some() || open;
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
        .rounded(px(6.))
        .cursor(CursorStyle::PointingHand)
        .flex()
        .items_center()
        .gap(px(3.))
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
        .child(icons::inherit(icon_path, 14.))
        .child(icons::icon(icons::CHEVRON_DOWN, 9., theme.text.muted));

    let trigger_el: AnyElement = if open {
        trigger.into_any_element()
    } else {
        attach_anchored_tooltip(trigger, "tb-list".into(), "列表".into(), cx).into_any_element()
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
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let open = state.open_menu == Some(ToolbarMenu::More);
    let toggle_owner = entity.clone();

    let trigger = div()
        .id("tb-more")
        .w(px(28.))
        .h(px(26.))
        .rounded(px(6.))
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
        let menu = render_more_menu(snapshot, state, collapsed, entity, cx);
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

fn wrap_menu_with_dismiss(
    menu: MenuSurface,
    state: &EditorToolbarState,
    anim_key: &'static str,
    entity: &Entity<Workspace>,
) -> AnyElement {
    let bar_bounds = state.bar_bounds.clone();
    let owner_close = entity.clone();
    div()
        .on_mouse_down_out(move |event, _, cx| {
            if !bar_bounds.get().contains(&event.position) {
                owner_close.update(cx, |this, cx| {
                    this.editor_toolbar.close_menus(cx);
                });
            }
        })
        .child(anim::fade_slide_in(
            div().child(menu),
            (anim_key, state.menu_gen),
            6.,
            anim::OVERLAY,
        ))
        .into_any_element()
}

fn render_block_style_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    _cx: &App,
) -> AnyElement {
    let mut menu = MenuSurface::new("tb-block-style-menu").width(210.).padding(5.);

    let clear_sub = |entity: &Entity<Workspace>| {
        let owner = entity.clone();
        move |hovered: &bool, _: &mut Window, cx: &mut App| {
            if *hovered {
                owner.update(cx, |this, cx| this.editor_toolbar.set_submenu(None, cx));
            }
        }
    };

    for level in 1..=6u8 {
        let active = snapshot.block == ToolbarBlockKind::Heading(level);
        let owner = entity.clone();
        let shortcut: SharedString = format!("Ctrl+{level}").into();
        let label: SharedString = format!("{level} 级标题").into();
        menu = menu.child(
            MenuItem::new(("tb-heading", level as usize), label)
                .checkmark(active)
                .selected(active)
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

    let para_active = snapshot.block == ToolbarBlockKind::Paragraph;
    let para_owner = entity.clone();
    menu = menu
        .child(
            MenuItem::new("tb-paragraph", "段落")
                .checkmark(para_active)
                .selected(para_active)
                .shortcut("Ctrl+0")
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
    let alert_sub_open = state.open_submenu == Some(ToolbarSubmenu::Alert);
    let alert_hover_owner = entity.clone();
    let alert_click_owner = entity.clone();
    let rule_active = snapshot.block == ToolbarBlockKind::Rule;
    let rule_owner = entity.clone();

    let alert_row = {
        let mut row = div().relative().child(
            MenuItem::new("tb-alert-parent", "警告块")
                .checkmark(alert_active)
                .selected(alert_active || alert_sub_open)
                .trailing_icon(icons::CHEVRON_RIGHT)
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        alert_hover_owner.update(cx, |this, cx| {
                            this.editor_toolbar
                                .set_submenu(Some(ToolbarSubmenu::Alert), cx);
                        });
                    }
                })
                .on_click(move |_, _, cx| {
                    alert_click_owner.update(cx, |this, cx| {
                        let next = (this.editor_toolbar.open_submenu != Some(ToolbarSubmenu::Alert))
                            .then_some(ToolbarSubmenu::Alert);
                        this.editor_toolbar.set_submenu(next, cx);
                    });
                }),
        );
        if alert_sub_open {
            let mut sub = MenuSurface::new("tb-alert-submenu").width(172.).padding(5.);
            let kinds = [
                (AlertKind::Note, "Note（提示）"),
                (AlertKind::Tip, "Tip（技巧）"),
                (AlertKind::Important, "Important（重要）"),
                (AlertKind::Warning, "Warning（警告）"),
                (AlertKind::Caution, "Caution（注意）"),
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
            row = row.child(
                div()
                    .absolute()
                    .left_full()
                    .bottom_0()
                    .pl(px(6.))
                    .child(sub),
            );
        }
        row
    };

    menu = menu
        .child(
            MenuItem::new("tb-table", "表格")
                .checkmark(table_active)
                .selected(table_active)
                .shortcut("Ctrl+T")
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    table_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::Table, window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-code-block", "代码块")
                .checkmark(code_active)
                .selected(code_active)
                .shortcut("Ctrl+Shift+K")
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    code_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.editor
                            .update(cx, |ed, cx| ed.insert_code_block(window, cx));
                    });
                }),
        )
        .child(
            MenuItem::new("tb-math-block", "公式块")
                .checkmark(math_active)
                .selected(math_active)
                .shortcut("Ctrl+Shift+M")
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    math_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.editor
                            .update(cx, |ed, cx| ed.insert_math_block_cmd(window, cx));
                    });
                }),
        )
        .child(alert_row)
        .child(
            MenuItem::new("tb-hr", "分割线")
                .checkmark(rule_active)
                .selected(rule_active)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    rule_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::HorizontalRule, window, cx);
                    });
                }),
        );

    wrap_menu_with_dismiss(menu, state, "tb-block-menu-anim", entity)
}

fn render_list_menu_items(
    snapshot: EditorToolbarSnapshot,
    prefix: &'static str,
    entity: &Entity<Workspace>,
) -> Vec<AnyElement> {
    let items = [
        (
            "ordered",
            "有序列表",
            "Ctrl+Shift+[",
            icons::LIST_ORDERED,
            snapshot.list == Some(ToolbarListKind::Ordered),
            FormatCmd::OrderedList,
        ),
        (
            "unordered",
            "无序列表",
            "Ctrl+Shift+]",
            icons::LIST_BULLET,
            snapshot.list == Some(ToolbarListKind::Unordered),
            FormatCmd::UnorderedList,
        ),
        (
            "task",
            "任务列表",
            "",
            icons::LIST_CHECK,
            snapshot.list == Some(ToolbarListKind::Task),
            FormatCmd::TaskList,
        ),
    ];

    items
        .into_iter()
        .map(|(suffix, label, shortcut, icon_path, active, cmd)| {
            let owner = entity.clone();
            let id: SharedString = format!("{prefix}-{suffix}").into();
            MenuItem::new(id, label)
                .checkmark(active)
                .selected(active)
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
        .collect()
}

fn render_list_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    _cx: &App,
) -> AnyElement {
    let menu = MenuSurface::new("tb-list-menu")
        .width(196.)
        .padding(5.)
        .children(render_list_menu_items(snapshot, "tb-list-opt", entity));
    wrap_menu_with_dismiss(menu, state, "tb-list-menu-anim", entity)
}

fn render_more_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    collapsed: &[ToolbarButton],
    entity: &Entity<Workspace>,
    _cx: &App,
) -> AnyElement {
    let mut menu = MenuSurface::new("tb-more-menu").width(224.).padding(5.);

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
            match btn {
                ToolbarButton::Bold => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-bold", "加粗")
                            .checkmark(snapshot.bold)
                            .selected(snapshot.bold)
                            .leading_icon(icons::BOLD)
                            .shortcut("Ctrl+B")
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
                            .leading_icon(icons::ITALIC)
                            .shortcut("Ctrl+I")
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
                        MenuItem::new("tb-more-code", "行内代码")
                            .checkmark(snapshot.code)
                            .selected(snapshot.code)
                            .leading_icon(icons::CODE)
                            .shortcut("Ctrl+Shift+`")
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
                            .leading_icon(icons::LINK)
                            .shortcut("Ctrl+K")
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
                        MenuItem::new("tb-more-image", "插入图像")
                            .checkmark(false)
                            .leading_icon(icons::IMAGE)
                            .shortcut("Ctrl+Shift+I")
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
                            .leading_icon(icons::QUOTE)
                            .shortcut("Ctrl+Shift+Q")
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
                    let sub_open = state.open_submenu == Some(ToolbarSubmenu::CollapsedList);
                    let list_active = snapshot.list.is_some();
                    let hover_owner = entity.clone();
                    let click_owner = entity.clone();
                    let mut row = div().relative().child(
                        MenuItem::new("tb-more-list", "列表")
                            .checkmark(list_active)
                            .selected(list_active || sub_open)
                            .leading_icon(icons::LIST_BULLET)
                            .trailing_icon(icons::CHEVRON_RIGHT)
                            .on_hover(move |hovered, _, cx| {
                                if *hovered {
                                    hover_owner.update(cx, |this, cx| {
                                        this.editor_toolbar
                                            .set_submenu(Some(ToolbarSubmenu::CollapsedList), cx);
                                    });
                                }
                            })
                            .on_click(move |_, _, cx| {
                                click_owner.update(cx, |this, cx| {
                                    let next = (this.editor_toolbar.open_submenu
                                        != Some(ToolbarSubmenu::CollapsedList))
                                    .then_some(ToolbarSubmenu::CollapsedList);
                                    this.editor_toolbar.set_submenu(next, cx);
                                });
                            }),
                    );
                    if sub_open {
                        let sub = MenuSurface::new("tb-collapsed-list-submenu")
                            .width(196.)
                            .padding(5.)
                            .children(render_list_menu_items(snapshot, "tb-sub-list", entity));
                        row = row.child(
                            div()
                                .absolute()
                                .right_full()
                                .top_0()
                                .pr(px(6.))
                                .child(sub),
                        );
                    }
                    menu = menu.child(row);
                }
            }
        }
        menu = menu.child(Divider::horizontal().my(3.));
    }

    let source_owner = entity.clone();
    let para_before_owner = entity.clone();
    let para_after_owner = entity.clone();
    let copy_owner = entity.clone();
    let paste_owner = entity.clone();
    let copy_plain_owner = entity.clone();
    let clear_owner = entity.clone();
    let delete_owner = entity.clone();
    let hide_owner = entity.clone();

    menu = menu
        .child(
            MenuItem::new("tb-more-source", "源代码模式")
                .checkmark(snapshot.source)
                .selected(snapshot.source)
                .leading_icon(icons::MODE)
                .shortcut("Ctrl+/")
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    source_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.toggle_source_mode(window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-para-before", "在上方插入段落")
                .checkmark(false)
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
            MenuItem::new("tb-more-copy", "复制")
                .checkmark(false)
                .leading_icon(icons::COPY)
                .shortcut("Ctrl+C")
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    copy_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.editor.update(cx, |ed, cx| ed.copy_selection_cmd(cx));
                        this.editor.read(cx).focus_view(window);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-paste", "粘贴")
                .checkmark(false)
                .leading_icon(icons::PASTE)
                .shortcut("Ctrl+V")
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    paste_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.editor.update(cx, |ed, cx| ed.paste_clipboard_cmd(cx));
                        this.editor.read(cx).focus_view(window);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-copy-plain", "复制为纯文本")
                .checkmark(false)
                .shortcut("Ctrl+Shift+C")
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    copy_plain_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.editor.update(cx, |ed, cx| ed.copy_plain(cx));
                        this.editor.read(cx).focus_view(window);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-clear-format", "清除样式")
                .checkmark(false)
                .shortcut("Ctrl+\\")
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    clear_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::ClearFormat, window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-delete-block", "删除块")
                .checkmark(false)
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

    wrap_menu_with_dismiss(menu, state, "tb-more-menu-anim", entity)
}

fn apply_editor_format(
    ws: &mut Workspace,
    cmd: FormatCmd,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    ws.editor.update(cx, |ed, cx| ed.apply_format(cmd, cx));
    ws.editor.read(cx).focus_view(window);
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
}
