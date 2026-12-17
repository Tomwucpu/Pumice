//! 图片存储与粘贴设置项渲染（统一采用 Winc 右侧轻量下拉与开关样式）。

use std::time::Instant;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, div,
    px,
};
use pumice_storage::ImageMode;

use super::{
    SettingsEvent, SettingsView, catalog::SettingId, state::SettingsDropdown,
};
use crate::ui::{DropdownOption, SelectRow, SwitchRow, bind_submit_cancel, theme::ActiveTheme};

/// 根据 `SettingId` 渲染「图片」分组下的单项设置行。
pub(super) fn render_image_item(
    view: &SettingsView,
    id: SettingId,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    match id {
        SettingId::ImageSaveMode => render_image_save_mode(view, cx),
        SettingId::ImageAllowTypora => render_allow_typora(view, cx),
        SettingId::ImagePastePng => render_paste_png(),
        _ => div().into_any_element(),
    }
}

fn render_image_save_mode(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let mode = view.images.mode;

    let options = [
        (ImageMode::PerDocument, "每篇文档的资源目录"),
        (ImageMode::SameDirectory, "与文档同目录"),
        (ImageMode::Custom, "自定义目录"),
        (ImageMode::Reference, "引用原图"),
    ]
    .into_iter()
    .map(|(choice, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, mode == choice, move |_, window, cx| {
            opt_entity.update(cx, |this, cx| {
                this.images.mode = choice;
                this.ui.dropdown_open = None;
                if choice == ImageMode::Custom {
                    this.path_field.read(cx).focus().focus(window);
                } else {
                    cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                }
                cx.notify();
            });
        })
    });

    let toggle_entity = entity.clone();
    let row = SelectRow::new(
        "图片保存位置",
        "image-mode-trigger",
        "image-mode-dropdown",
        image_mode_label(mode),
        view.ui.dropdown_open == Some(SettingsDropdown::ImageMode),
        move |_, _, cx| {
            toggle_entity.update(cx, |this, cx| {
                this.commit_pending_inputs_silent(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::ImageMode))
                .then_some(SettingsDropdown::ImageMode);
                cx.notify();
            });
        },
    )
    .detail(image_mode_detail(mode))
    .options(options);

    if mode != ImageMode::Custom {
        return row.into_any_element();
    }

    let submit_entity = entity.clone();
    let cancel_entity = entity;
    let path_input = bind_submit_cancel(
        div()
            .flex_1()
            .min_w(px(0.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(view.path_field.clone()),
        move |_, cx| {
            submit_entity.update(cx, |this, cx| {
                let _ = this.commit_custom_image_dir(true, cx);
            });
        },
        move |_, cx| {
            cancel_entity.update(cx, |this, cx| {
                let current = this.images.directory.clone();
                this.path_field.update(cx, |f, cx| f.set(&current, cx));
                cx.notify();
            });
        },
    );

    div()
        .flex()
        .flex_col()
        .child(row)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(16.))
                .pb(px(13.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.))
                                .text_color(theme.text.secondary)
                                .child("自定义目录"),
                        )
                        .child(path_input),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("支持 ${filename} 变量；绝对路径或相对文档路径，跨盘保存自动改写为文件 URI"),
                ),
        )
        .into_any_element()
}

fn render_allow_typora(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let allow_typora = view.images.allow_typora;
    let entity = cx.entity();
    SwitchRow::new(
        "typora-switch",
        "允许文档指定图片目录",
        "读取文档头部 YAML 中的 typora-copy-images-to 本地相对路径",
        view.ui.switch_progress("typora-switch", allow_typora),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui
                    .set_switch("typora-switch", allow_typora, Instant::now(), false);
                this.images.allow_typora = !this.images.allow_typora;
                cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn render_paste_png() -> AnyElement {
    SwitchRow::new(
        "paste-switch",
        "粘贴时自动保存为 PNG",
        "从剪贴板读取位图，按当前规则写入资源目录（此行为始终开启）",
        1.0,
        |_, _, _| {},
    )
    .disabled(true)
    .into_any_element()
}

fn image_mode_label(mode: ImageMode) -> &'static str {
    match mode {
        ImageMode::PerDocument => "每篇文档的资源目录",
        ImageMode::SameDirectory => "与文档同目录",
        ImageMode::Custom => "自定义目录",
        ImageMode::Reference => "引用原图",
    }
}

fn image_mode_detail(mode: ImageMode) -> &'static str {
    match mode {
        ImageMode::PerDocument => "复制到 ./${filename}.assets/，与文稿同名同目录；支持跨盘 URI 改写",
        ImageMode::SameDirectory => "图片直接保存在当前 Markdown 文档所在目录旁边",
        ImageMode::Custom => "按下方自定义绝对路径或相对文档路径落盘，支持 ${filename} 变量",
        ImageMode::Reference => "导入时不复制原图，直接引用本地文件路径",
    }
}
