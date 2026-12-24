//! 顶部窗口标题栏与文档快捷控制按钮。

use std::{cell::Cell, rc::Rc};

use gpui::{prelude::*, *};
use pumice_storage::ShortcutCommandId;

use super::Workspace;
use crate::ui::{
    AppShortcuts, IconButton, IconButtonSize, anim, icons,
    theme::{ActiveTheme, fade, metrics},
};

const LEFT_CONTROLS_W: f32 = 10.0 + 28.0 + 4.0 + 28.0 + 4.0 + 28.0;
const TITLE_OFFSET_AFTER_SIDEBAR: f32 = 14.0;
const TITLE_GAP_AFTER_ICONS: f32 = 10.0;

/// 根据当前侧边栏实时宽度计算左侧按钮与文档标题之间的占位宽度，
/// 展开时将标题对齐到内容区左侧，收缩时紧靠左侧图标且不发生重叠。
pub fn title_spacer_width(sidebar_w: f32) -> f32 {
    (sidebar_w + TITLE_OFFSET_AFTER_SIDEBAR - LEFT_CONTROLS_W).max(TITLE_GAP_AFTER_ICONS)
}

pub struct TitlebarProps {
    pub doc_name: String,
    pub dirty: bool,
    pub file_menu_open: bool,
    pub file_menu_trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub view_menu_open: bool,
    pub view_menu_trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub sidebar_generation: usize,
    pub is_dark: bool,
    pub is_maximized: bool,
}

pub fn render_titlebar(
    props: TitlebarProps,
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

    let title = if props.dirty {
        format!("{} •", props.doc_name)
    } else {
        props.doc_name
    };

    div()
        .id("titlebar")
        .h(px(metrics::TITLEBAR_H))
        .w_full()
        .flex_shrink_0()
        .bg(theme.surfaces.window_bg)
        .border_b_1()
        .border_color(fade(theme.borders.subtle, 0.8))
        .flex()
        .items_center()
        .child(
            div()
                .w(px(10.))
                .h_full()
                .flex_shrink_0()
                .window_control_area(WindowControlArea::Drag),
        )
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
                ),
        )
        .child({
            let sidebar_open = props.sidebar_open;
            let sidebar_width = props.sidebar_width;
            let generation = props.sidebar_generation;
            div()
                .id("tb-title-spacer")
                .h_full()
                .flex_shrink_0()
                .window_control_area(WindowControlArea::Drag)
                .with_animation(
                    ("tb-title-spacer", generation),
                    anim::eased(anim::SIDEBAR),
                    move |el, delta| {
                        let current_w = if generation == 0 {
                            if sidebar_open { sidebar_width } else { 0.0 }
                        } else if sidebar_open {
                            anim::lerp(0.0, sidebar_width, delta)
                        } else {
                            anim::lerp(sidebar_width, 0.0, delta)
                        };
                        el.w(px(title_spacer_width(current_w)))
                    },
                )
        })
        .child(
            div()
                .flex_1()
                .h_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_start()
                .pr(px(12.))
                .window_control_area(WindowControlArea::Drag)
                .child(
                    div()
                        .max_w_full()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text.secondary)
                        .child(title),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    IconButton::new(
                        "tb-theme",
                        if props.is_dark { icons::SUN } else { icons::MOON },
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
                        .tooltip(cx.tooltip_with_shortcut(
                            "偏好设置",
                            ShortcutCommandId::AppOpenSettings,
                        ))
                        .on_click(move |_, window, cx| {
                            owner_settings.update(cx, |this, cx| this.open_settings(window, cx));
                        }),
                ),
        )
        .child(
            div()
                .w(px(8.))
                .h_full()
                .flex_shrink_0()
                .window_control_area(WindowControlArea::Drag),
        )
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
    use super::{LEFT_CONTROLS_W, TITLE_OFFSET_AFTER_SIDEBAR, title_spacer_width};

    #[test]
    fn title_spacer_tracks_sidebar_and_clamps_near_left_icons() {
        assert_eq!(title_spacer_width(0.0), 10.0);
        assert_eq!(title_spacer_width(40.0), 10.0);
        assert_eq!(title_spacer_width(268.0), 180.0);
        assert_eq!(
            LEFT_CONTROLS_W + title_spacer_width(268.0),
            268.0 + TITLE_OFFSET_AFTER_SIDEBAR
        );
    }
}
