//! 图像插入规则与图片语法偏好设置项渲染（对齐 Typora 1.14.9，采用 Winc 卡片风格）。

use std::time::Instant;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, div,
    px,
};
use pumice_storage::ImageMode;

use super::{SettingsEvent, SettingsView, catalog::SettingId, state::SettingsDropdown};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, DropdownOption, SelectRow, SwitchRow, bind_submit_cancel,
    theme::ActiveTheme,
};

const DEFAULT_CUSTOM_IMAGE_DIR: &str = "./${filename}";

/// 根据 `SettingId` 渲染「图像」分组下的单项设置行。
pub(super) fn render_image_item(
    view: &SettingsView,
    id: SettingId,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    match id {
        SettingId::ImageSaveMode => render_image_save_mode(view, cx),
        SettingId::ImageApplyToLocal => render_apply_to_local(view, cx),
        SettingId::ImageApplyToWeb => render_apply_to_web(view, cx),
        SettingId::ImageAllowTypora => render_allow_typora(view, cx),
        SettingId::ImagePreferRelative => render_prefer_relative(view, cx),
        SettingId::ImageAddDotSlash => render_add_dot_slash(view, cx),
        SettingId::ImageAutoEscapeUrl => render_auto_escape_url(view, cx),
        _ => div().into_any_element(),
    }
}

fn render_image_save_mode(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let mode = view.images.mode;

    // 选项顺序对齐 Typora 1.14.9（不含无图床后端的「上传图片」）。
    let options = [
        (ImageMode::Reference, "无特殊操作"),
        (ImageMode::SameDirectory, "复制图片到当前文件夹（./）"),
        (ImageMode::AssetsFolder, "复制图片到 ./assets 文件夹"),
        (
            ImageMode::PerDocument,
            "复制图片到 ./${filename}.assets 文件夹",
        ),
        (ImageMode::Custom, "复制到指定路径"),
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
                    if !this.images.directory.trim().is_empty() {
                        cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                    }
                } else {
                    cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                }
                cx.notify();
            });
        })
    });

    let toggle_entity = entity.clone();
    let row = SelectRow::new(
        "插入图片时…",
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
    let cancel_entity = entity.clone();
    let pick_entity = entity.clone();
    let reset_entity = entity;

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

    let pick_btn = Button::new("image-dir-pick", "选择文件夹")
        .variant(ButtonVariant::Secondary)
        .size(ButtonSize::Sm)
        .on_click(move |_, window, cx| {
            pick_entity.update(cx, |this, cx| this.choose_custom_image_folder(window, cx));
        });

    let reset_btn = Button::new("image-dir-reset", "重置")
        .variant(ButtonVariant::Secondary)
        .size(ButtonSize::Sm)
        .on_click(move |_, _, cx| {
            reset_entity.update(cx, |this, cx| {
                this.images.directory = DEFAULT_CUSTOM_IMAGE_DIR.into();
                this.path_field
                    .update(cx, |field, cx| field.set(DEFAULT_CUSTOM_IMAGE_DIR, cx));
                cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                cx.notify();
            });
        });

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
                        .gap(px(8.))
                        .child(path_input)
                        .child(pick_btn)
                        .child(reset_btn),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("请输入相对路径（以 ./ 或 ../ 开头）或绝对路径（${filename} 表示当前文件名）"),
                ),
        )
        .into_any_element()
}

fn render_apply_to_local(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let apply_to_local = view.images.apply_to_local;
    let entity = cx.entity();
    SwitchRow::new(
        "image-apply-local-switch",
        "对本地位置的图片应用上述规则",
        "关闭后，插入或拖入本地图片时直接引用原图，不执行复制",
        view.ui
            .switch_progress("image-apply-local-switch", apply_to_local),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "image-apply-local-switch",
                    apply_to_local,
                    Instant::now(),
                    false,
                );
                this.images.apply_to_local = !this.images.apply_to_local;
                cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn render_apply_to_web(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let apply_to_web = view.images.apply_to_web;
    let entity = cx.entity();
    SwitchRow::new(
        "image-apply-web-switch",
        "对网络位置的图片应用上述规则",
        "粘贴含 http(s):// 图片链接的文本时异步下载到本地规则目录，失败则保留原链接",
        view.ui
            .switch_progress("image-apply-web-switch", apply_to_web),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "image-apply-web-switch",
                    apply_to_web,
                    Instant::now(),
                    false,
                );
                this.images.apply_to_web = !this.images.apply_to_web;
                cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn render_allow_typora(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let allow_typora = view.images.allow_typora;
    let entity = cx.entity();
    SwitchRow::new(
        "typora-switch",
        "允许文档 YAML 指定图片目录",
        "读取文档头部 YAML 中的 typora-copy-images-to（支持相对/绝对路径）与 typora-root-url",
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

fn render_prefer_relative(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let prefer_relative = view.images.prefer_relative_path;
    let entity = cx.entity();
    SwitchRow::new(
        "image-prefer-relative-switch",
        "优先使用相对路径",
        "已保存文档且图片同盘时输出相对路径（支持 ./ 与 ../）及 typora-root-url 根路径；其余情况输出绝对路径",
        view.ui
            .switch_progress("image-prefer-relative-switch", prefer_relative),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "image-prefer-relative-switch",
                    prefer_relative,
                    Instant::now(),
                    false,
                );
                this.images.prefer_relative_path = !this.images.prefer_relative_path;
                cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn render_add_dot_slash(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let add_dot_slash = view.images.add_dot_slash;
    let disabled = !view.images.prefer_relative_path;
    let entity = cx.entity();
    SwitchRow::new(
        "image-dot-slash-switch",
        "为相对路径添加 ./",
        "开启时使用 ./assets/image.png 而非 assets/image.png",
        view.ui
            .switch_progress("image-dot-slash-switch", add_dot_slash),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "image-dot-slash-switch",
                    add_dot_slash,
                    Instant::now(),
                    false,
                );
                this.images.add_dot_slash = !this.images.add_dot_slash;
                cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                cx.notify();
            });
        },
    )
    .disabled(disabled)
    .into_any_element()
}

fn render_auto_escape_url(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let auto_escape = view.images.auto_escape_url;
    let entity = cx.entity();
    SwitchRow::new(
        "image-auto-escape-switch",
        "插入时自动转义图片 URL",
        "开启时将 Windows 反斜杠转为 / 并对空格、中文与括号执行百分号编码；关闭时保留可读路径（不加 <...>）",
        view.ui
            .switch_progress("image-auto-escape-switch", auto_escape),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "image-auto-escape-switch",
                    auto_escape,
                    Instant::now(),
                    false,
                );
                this.images.auto_escape_url = !this.images.auto_escape_url;
                cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn image_mode_label(mode: ImageMode) -> &'static str {
    match mode {
        ImageMode::Reference => "无特殊操作",
        ImageMode::SameDirectory => "复制图片到当前文件夹（./）",
        ImageMode::AssetsFolder => "复制图片到 ./assets 文件夹",
        ImageMode::PerDocument => "复制图片到 ./${filename}.assets 文件夹",
        ImageMode::Custom => "复制到指定路径",
    }
}

fn image_mode_detail(mode: ImageMode) -> &'static str {
    match mode {
        ImageMode::Reference => {
            "插入本地图片时不复制原图；已保存文档粘贴截图写入 ./${filename}.assets，未保存文档写入临时目录，保存时不自动迁移"
        }
        ImageMode::SameDirectory => "图片直接保存在当前 Markdown 文档所在目录旁边",
        ImageMode::AssetsFolder => "将图片集中保存到文档同级的 ./assets 目录",
        ImageMode::PerDocument => "复制到 ./${filename}.assets，与文稿同名同目录",
        ImageMode::Custom => "按下方自定义绝对路径或相对文档路径落盘，支持 ${filename} 变量",
    }
}
