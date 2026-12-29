//! 0 标签空工作区极简空状态页（新建文档 / 打开文件 / 快速打开 快捷入口与实时快捷键提示）。

use gpui::{prelude::*, *};
use pumice_storage::ShortcutCommandId;

use super::{Workspace, files::PaneId};
use crate::ui::{
    AppShortcuts, icons,
    theme::{ActiveTheme, fade},
};

pub fn render_empty_workspace(entity: &Entity<Workspace>, cx: &App) -> AnyElement {
    let theme = *cx.theme();
    let owner_new = entity.clone();
    let owner_open = entity.clone();
    let owner_quick = entity.clone();

    let action_row = |id: &'static str,
                      icon: &'static str,
                      label: &'static str,
                      shortcut: SharedString,
                      on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>| {
        div()
            .id(id)
            .w(px(264.))
            .h(px(36.))
            .px(px(12.))
            .rounded(px(8.))
            .cursor(CursorStyle::PointingHand)
            .flex()
            .items_center()
            .gap(px(10.))
            .text_size(px(13.))
            .text_color(theme.text.secondary)
            .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |ev, window, cx| on_click(ev, window, cx))
            .child(icons::inherit(icon, 14.))
            .child(div().flex_1().child(label))
            .when(!shortcut.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(7.))
                        .py(px(2.))
                        .rounded(px(5.))
                        .bg(theme.surfaces.head_bg)
                        .text_size(px(11.5))
                        .font_family(theme.mono())
                        .text_color(theme.text.muted)
                        .child(shortcut),
                )
            })
    };

    let new_shortcut = cx.shortcut_text(ShortcutCommandId::FileNew);
    let open_shortcut = cx.shortcut_text(ShortcutCommandId::FileOpen);
    let quick_shortcut = cx.shortcut_text(ShortcutCommandId::FileQuickOpen);

    div()
        .id("empty-workspace")
        .flex_1()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(18.))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .child(icons::icon(
                    icons::FILE,
                    28.,
                    fade(theme.text.muted, 0.72),
                ))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text.secondary)
                        .child("没有打开的文档"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .child(action_row(
                    "empty-action-new",
                    icons::PLUS,
                    "新建文档",
                    new_shortcut,
                    Box::new(move |_, window, cx| {
                        owner_new.update(cx, |this, cx| this.new_tab(PaneId::Left, window, cx));
                    }),
                ))
                .child(action_row(
                    "empty-action-open",
                    icons::FOLDER_OPEN,
                    "打开文件…",
                    open_shortcut,
                    Box::new(move |_, window, cx| {
                        owner_open.update(cx, |this, cx| this.open_dialog(window, cx));
                    }),
                ))
                .child(action_row(
                    "empty-action-quick-open",
                    icons::SEARCH,
                    "快速打开…",
                    quick_shortcut,
                    Box::new(move |_, window, cx| {
                        owner_quick.update(cx, |this, cx| this.open_quick_open(window, cx));
                    }),
                )),
        )
        .into_any_element()
}
