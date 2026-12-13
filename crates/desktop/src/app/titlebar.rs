//! 顶部窗口标题栏与文档快捷控制按钮。

use gpui::{prelude::*, *};

use super::Workspace;
use crate::ui::{
    IconButton, IconButtonSize, icons,
    theme::{ActiveTheme, fade, metrics},
};

pub struct TitlebarProps {
    pub doc_name: String,
    pub dirty: bool,
    pub sidebar_open: bool,
    pub show_settings: bool,
    pub is_dark: bool,
    pub is_maximized: bool,
}

pub fn render_titlebar(
    props: TitlebarProps,
    entity: &Entity<Workspace>,
    cx: &App,
) -> AnyElement {
    let theme = *cx.theme();
    let owner_sidebar = entity.clone();
    let owner_new = entity.clone();
    let owner_open = entity.clone();
    let owner_save = entity.clone();
    let owner_theme = entity.clone();
    let owner_settings = entity.clone();

    let title = if props.show_settings {
        "设置".to_string()
    } else if props.dirty {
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
                        .active(props.sidebar_open && !props.show_settings)
                        .tooltip("切换侧边栏 (Ctrl+Shift+L)")
                        .on_click(move |_, window, cx| {
                            owner_sidebar.update(cx, |this, cx| this.toggle_sidebar(window, cx));
                        }),
                )
                .child(
                    IconButton::new("tb-new", icons::PLUS)
                        .size(IconButtonSize::Lg)
                        .tooltip("新建文档 (Ctrl+N)")
                        .on_click(move |_, window, cx| {
                            owner_new.update(cx, |this, cx| {
                                this.visit(super::files::Destination::New, window, cx);
                            });
                        }),
                )
                .child(
                    IconButton::new("tb-open", icons::FOLDER_OPEN)
                        .size(IconButtonSize::Lg)
                        .tooltip("打开文件 (Ctrl+O)")
                        .on_click(move |_, window, cx| {
                            owner_open.update(cx, |this, cx| this.open_dialog(window, cx));
                        }),
                )
                .child(
                    IconButton::new("tb-save", icons::CHECK)
                        .size(IconButtonSize::Lg)
                        .active(props.dirty)
                        .tooltip("保存 (Ctrl+S)")
                        .on_click(move |_, window, cx| {
                            owner_save.update(cx, |this, cx| this.save(false, None, window, cx));
                        }),
                ),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .px(px(12.))
                .window_control_area(WindowControlArea::Drag)
                .child(
                    div()
                        .max_w(px(360.))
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
                        .active(props.show_settings)
                        .tooltip("偏好设置")
                        .on_click(move |_, window, cx| {
                            owner_settings.update(cx, |this, cx| this.toggle_settings(window, cx));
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
