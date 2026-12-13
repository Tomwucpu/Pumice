//! 底部状态栏：字数、光标行列、换行符、保存脉冲与模式/冲突提示。

use gpui::{prelude::*, *};

use super::Workspace;
use crate::ui::{
    anim, icons,
    theme::{ActiveTheme, fade, metrics},
};

pub struct StatusbarProps {
    pub words: usize,
    pub line: usize,
    pub column: usize,
    pub newline: &'static str,
    pub source_mode: bool,
    pub dirty: bool,
    pub saving: bool,
    pub conflict: bool,
    pub notice: Option<String>,
}

pub fn render_statusbar(
    props: StatusbarProps,
    entity: &Entity<Workspace>,
    cx: &App,
) -> AnyElement {
    let theme = *cx.theme();
    let owner_source = entity.clone();

    let status_dot: AnyElement = if props.saving {
        div()
            .w(px(7.))
            .h(px(7.))
            .rounded_full()
            .bg(theme.accent.primary)
            .with_animation("save-pulse", anim::pulse(), |el, delta| {
                el.opacity(delta)
            })
            .into_any_element()
    } else if props.dirty {
        div()
            .w(px(6.))
            .h(px(6.))
            .rounded_full()
            .bg(theme.accent.primary)
            .into_any_element()
    } else {
        div()
            .w(px(6.))
            .h(px(6.))
            .rounded_full()
            .bg(fade(theme.text.muted, 0.45))
            .into_any_element()
    };

    let nl_label = if props.newline == "\r\n" { "CRLF" } else { "LF" };

    div()
        .id("statusbar")
        .h(px(metrics::STATUSBAR_H))
        .w_full()
        .flex_shrink_0()
        .bg(theme.surfaces.panel_bg)
        .border_t_1()
        .border_color(fade(theme.borders.subtle, 0.8))
        .px(px(14.))
        .flex()
        .items_center()
        .gap(px(12.))
        .text_size(px(11.5))
        .text_color(theme.text.muted)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(status_dot)
                .child(if props.saving {
                    "正在保存…"
                } else if props.dirty {
                    "未保存"
                } else {
                    "已保存"
                }),
        )
        .when(props.conflict, |el| {
            el.child(
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(fade(theme.accent.danger, 0.12))
                    .text_color(theme.accent.danger)
                    .child("磁盘文件已变化"),
            )
        })
        .when_some(props.notice, |el, note| {
            el.child(
                div()
                    .max_w(px(320.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(theme.text.secondary)
                    .child(note),
            )
        })
        .child(div().flex_1())
        .child(div().child(format!("{} 字", props.words)))
        .child(div().child(format!("行 {}, 列 {}", props.line, props.column)))
        .child(div().child(nl_label))
        .child(div().child("UTF-8"))
        .child(
            div()
                .id("sb-source-toggle")
                .px(px(6.))
                .py(px(2.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor(CursorStyle::PointingHand)
                .text_color(if props.source_mode {
                    theme.accent.primary
                } else {
                    theme.text.secondary
                })
                .hover(move |s| s.bg(theme.states.hover))
                .on_click(move |_, window, cx| {
                    owner_source.update(cx, |this, cx| this.toggle_source_mode(window, cx));
                })
                .child(icons::icon(
                    icons::MODE,
                    12.,
                    if props.source_mode {
                        theme.accent.primary
                    } else {
                        theme.text.muted
                    },
                ))
                .child(if props.source_mode { "源码模式" } else { "实时预览" }),
        )
        .into_any_element()
}
