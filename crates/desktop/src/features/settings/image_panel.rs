//! 图片存储与粘贴设置面板（复用 `ui::setting_row`）。

use std::time::Instant;

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div, px};
use pumice_storage::ImageMode;

use super::{SettingsEvent, SettingsView};
use crate::ui::{RadioRow, SettingCard, SettingPage, SwitchRow};

pub(super) fn render_image_panel(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let mode = view.images.mode;
    let allow_typora = view.images.allow_typora;
    let entity = cx.entity();

    let mut save_card = SettingCard::new()
        .heading("保存位置")
        .footer("支持 ${filename} 变量；跨盘保存时自动改写为文件 URI。");

    for (value, title, detail) in [
        (
            ImageMode::PerDocument,
            "每篇文档的资源目录",
            "复制到 ./${filename}.assets/，与文稿同名同目录",
        ),
        (
            ImageMode::SameDirectory,
            "与文档同目录",
            "图片直接放在 Markdown 文件旁边",
        ),
        (
            ImageMode::Custom,
            "自定义目录",
            "绝对路径，或相对于文档的路径",
        ),
        (
            ImageMode::Reference,
            "引用原图",
            "导入时不复制，直接写本地文件 URI",
        ),
    ] {
        let radio_entity = entity.clone();
        save_card = save_card.child(RadioRow::new(
            ("image-mode", value as u8 as usize),
            title,
            detail,
            value == mode,
            move |_, _, cx| {
                radio_entity.update(cx, |this, cx| {
                    this.images.mode = value;
                    cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                    cx.notify();
                });
            },
        ));
    }

    if mode == ImageMode::Custom {
        save_card = save_card.child(div().px(px(12.)).pb(px(10.)).child(view.path_field.clone()));
    }

    let typora_entity = entity;
    let typora_switch = SwitchRow::new(
        "typora-switch",
        "允许文档指定图片目录",
        "读取文档头部 YAML 中的 typora-copy-images-to 本地相对路径。",
        view.ui.switch_progress("typora-switch", allow_typora),
        move |_, _, cx| {
            typora_entity.update(cx, |this, cx| {
                this.ui
                    .set_switch("typora-switch", allow_typora, Instant::now(), false);
                this.images.allow_typora = !this.images.allow_typora;
                cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
                cx.notify();
            });
        },
    );

    let paste_switch = SwitchRow::new(
        "paste-switch",
        "粘贴时自动保存为 PNG",
        "从剪贴板读取位图，按当前规则写入资源目录。此行为始终开启。",
        1.0,
        |_, _, _| {},
    )
    .disabled(true);

    SettingPage::new()
        .intro("插入图片时的落盘位置、命名规则与剪贴板处理，都集中在这一页。")
        .section(save_card)
        .section(SettingCard::new().heading("文档覆盖").child(typora_switch))
        .section(SettingCard::new().heading("剪贴板").child(paste_switch))
        .into_any_element()
}
