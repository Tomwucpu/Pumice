//! 顶部窗口标题栏与文档快捷控制按钮。

use std::{cell::Cell, rc::Rc};

use gpui::{prelude::*, *};
use pumice_storage::ShortcutCommandId;

use super::{Workspace, files::PaneId};
use crate::ui::{
    AppShortcuts, IconButton, IconButtonSize, icons,
    theme::{ActiveTheme, fade, metrics},
};

pub const LEFT_CONTROLS_W: f32 = 10.0 + 28.0 * 5.0 + 4.0 * 4.0;
pub const WINDOW_CONTROLS_W: f32 = 44.0 * 3.0;

/// 侧栏展开时让标签起点与编辑区对齐。
pub fn title_spacer_width(sidebar_w: f32) -> f32 {
    (sidebar_w - LEFT_CONTROLS_W).max(10.0)
}

pub fn drag_area(id: impl Into<ElementId>, owner: &Entity<Workspace>) -> Stateful<Div> {
    let owner = owner.clone();
    div()
        .id(id)
        .h_full()
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            if event.click_count == 2 {
                cx.stop_propagation();
                owner.update(cx, |this, cx| this.new_tab(PaneId::Left, window, cx));
            }
        })
}

pub struct TitlebarProps {
    pub file_menu_open: bool,
    pub file_menu_trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub view_menu_open: bool,
    pub view_menu_trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub is_dark: bool,
    pub is_maximized: bool,
}

pub fn render_titlebar(
    props: TitlebarProps,
    tabs: AnyElement,
    entity: &Entity<Workspace>,
    cx: &App,
) -> AnyElement {
    let theme = *cx.theme();
    let owner_file_menu = entity.clone();
    let owner_view_menu = entity.clone();
    let owner_sidebar = entity.clone();
    let owner_theme = entity.clone();
    let owner_settings = entity.clone();
    let trigger_bounds = props.file_menu_trigger_bounds;
    let view_trigger_bounds = props.view_menu_trigger_bounds;

    div()
        .id("titlebar")
        .h(px(metrics::TITLEBAR_H))
        .w_full()
        .flex_shrink_0()
        .bg(theme.surfaces.titlebar_bg)
        .border_b_1()
        .border_color(fade(theme.borders.subtle, 0.8))
        .flex()
        .items_center()
        .child(drag_area("tb-left-pad", entity).w(px(10.)).flex_shrink_0())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    IconButton::new("tb-sidebar", icons::SIDEBAR)
                        .size(IconButtonSize::Lg)
                        .active(props.sidebar_open)
                        .tooltip(cx.tooltip_with_shortcut(
                            "切换侧边栏",
                            ShortcutCommandId::ViewToggleSidebar,
                        ))
                        .on_click(move |_, window, cx| {
                            owner_sidebar.update(cx, |this, cx| this.toggle_sidebar(window, cx));
                        }),
                )
                .child(
                    div()
                        .relative()
                        .child(
                            IconButton::new("tb-file-menu", icons::MENU)
                                .size(IconButtonSize::Lg)
                                .active(props.file_menu_open)
                                .tooltip(cx.tooltip_with_shortcut(
                                    "文件菜单",
                                    ShortcutCommandId::FileToggleMenu,
                                ))
                                .on_click(move |_, _, cx| {
                                    owner_file_menu
                                        .update(cx, |this, cx| this.toggle_file_menu(cx));
                                }),
                        )
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    trigger_bounds.set(bounds);
                                },
                                |_, _, _, _| (),
                            )
                            .absolute()
                            .inset_0(),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .child(
                            IconButton::new("tb-view-menu", icons::EYE)
                                .size(IconButtonSize::Lg)
                                .active(props.view_menu_open)
                                .tooltip(cx.tooltip_with_shortcut(
                                    "视图菜单",
                                    ShortcutCommandId::ViewToggleMenu,
                                ))
                                .on_click(move |_, _, cx| {
                                    owner_view_menu
                                        .update(cx, |this, cx| this.toggle_view_menu(cx));
                                }),
                        )
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    view_trigger_bounds.set(bounds);
                                },
                                |_, _, _, _| (),
                            )
                            .absolute()
                            .inset_0(),
                        ),
                )
                .child(
                    IconButton::new(
                        "tb-theme",
                        if props.is_dark {
                            icons::SUN
                        } else {
                            icons::MOON
                        },
                    )
                    .size(IconButtonSize::Lg)
                    .tooltip(if props.is_dark {
                        "切换到浅色主题"
                    } else {
                        "切换到深色主题"
                    })
                    .on_click(move |_, _, cx| {
                        owner_theme.update(cx, |this, cx| this.toggle_theme(cx));
                    }),
                )
                .child(
                    IconButton::new("tb-settings", icons::SETTINGS)
                        .size(IconButtonSize::Lg)
                        .tooltip(
                            cx.tooltip_with_shortcut(
                                "偏好设置",
                                ShortcutCommandId::AppOpenSettings,
                            ),
                        )
                        .on_click(move |_, window, cx| {
                            owner_settings.update(cx, |this, cx| this.open_settings(window, cx));
                        }),
                ),
        )
        .child(
            drag_area("tb-title-spacer", entity)
                .w(px(title_spacer_width(props.sidebar_width)))
                .flex_shrink_0(),
        )
        .child(tabs)
        .child({
            let min_btn = IconButton::new("win-min", icons::MINIMIZE)
                .window_control(WindowControlArea::Min)
                .tooltip("最小化");
            let max_btn = IconButton::new(
                "win-max",
                if props.is_maximized {
                    icons::RESTORE
                } else {
                    icons::MAXIMIZE
                },
            )
            .window_control(WindowControlArea::Max)
            .tooltip(if props.is_maximized {
                "向下还原"
            } else {
                "最大化"
            });
            let close_btn = IconButton::new("win-close", icons::CLOSE)
                .danger(true)
                .window_control(WindowControlArea::Close)
                .tooltip("关闭");

            // Windows 下由原生非客户区消息（HTMINBUTTON/HTMAXBUTTON/HTCLOSE）处理点击与还原，
            // 避免 gpui::Window::zoom_window() 无条件执行 SW_MAXIMIZE 导致无法缩小还原。
            #[cfg(not(target_os = "windows"))]
            let (min_btn, max_btn, close_btn) = (
                min_btn.on_click(|_, window, _| window.minimize_window()),
                max_btn.on_click(|_, window, _| window.zoom_window()),
                close_btn.on_click(|_, window, _| window.remove_window()),
            );

            div()
                .flex()
                .items_center()
                .child(min_btn)
                .child(max_btn)
                .child(close_btn)
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{LEFT_CONTROLS_W, title_spacer_width};

    #[test]
    fn title_spacer_tracks_sidebar_and_clamps_near_left_icons() {
        assert_eq!(title_spacer_width(0.0), 10.0);
        assert_eq!(title_spacer_width(40.0), 10.0);
        assert_eq!(LEFT_CONTROLS_W, 166.0);
        assert_eq!(title_spacer_width(268.0), 102.0);
        assert_eq!(LEFT_CONTROLS_W + title_spacer_width(268.0), 268.0);
    }
}
