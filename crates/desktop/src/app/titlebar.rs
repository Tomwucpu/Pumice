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
    pub source_mode: bool,
    pub find_open: bool,
    pub is_dark: bool,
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
    let owner_find = entity.clone();
    let owner_source = entity.clone();
    let owner_palette = entity.clone();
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
        .pl(px(10.))
        .pr(px(0.))
        .window_control_area(WindowControlArea::Drag)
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
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .px(px(12.))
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
                .pr(px(8.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    IconButton::new("tb-find", icons::SEARCH)
                        .size(IconButtonSize::Lg)
                        .active(props.find_open && !props.show_settings)
                        .tooltip("在文档中查找 (Ctrl+F)")
                        .on_click(move |_, window, cx| {
                            owner_find.update(cx, |this, cx| this.toggle_find(window, cx));
                        }),
                )
                .child(
                    IconButton::new("tb-source", icons::MODE)
                        .size(IconButtonSize::Lg)
                        .active(props.source_mode && !props.show_settings)
                        .tooltip("切换源码模式 (Ctrl+/)")
                        .on_click(move |_, window, cx| {
                            owner_source.update(cx, |this, cx| this.toggle_source_mode(window, cx));
                        }),
                )
                .child(
                    IconButton::new("tb-palette", icons::MODE)
                        .size(IconButtonSize::Lg)
                        .tooltip("命令面板 (Ctrl+Shift+P)")
                        .on_click(move |_, window, cx| {
                            owner_palette.update(cx, |this, cx| this.open_palette(window, cx));
                        }),
                )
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
                .flex()
                .items_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    IconButton::new("win-min", icons::MINIMIZE)
                        .window_control(WindowControlArea::Min)
                        .on_click(|_, window, _| window.minimize_window()),
                )
                .child(
                    IconButton::new("win-max", icons::MAXIMIZE)
                    .window_control(WindowControlArea::Max)
                    .on_click(|_, window, _| window.zoom_window()),
                )
                .child(
                    IconButton::new("win-close", icons::CLOSE)
                        .danger(true)
                        .window_control(WindowControlArea::Close)
                        .on_click(|_, window, _| window.remove_window()),
                ),
        )
        .into_any_element()
}
