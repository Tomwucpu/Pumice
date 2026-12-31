//! 创建目标图片文件夹居中确认模态框（对齐 Typora 1.14.18 `#image-create-folder-confirm`）。

use std::path::PathBuf;

use gpui::{prelude::*, *};

use super::{Workspace, files::TabId};
use crate::ui::{
    Modal, icons,
    theme::{ActiveTheme, fade},
};

/// 待确认创建文件夹并复制的单个本地图片条目。
#[derive(Clone, Debug)]
pub struct PendingImageCopyItem {
    pub source_path: PathBuf,
    pub fallback_target: String,
}

/// 待确认创建文件夹并异步下载的单个网络图片条目（含可选 `FileContents` 兜底字节）。
#[derive(Clone, Debug)]
pub struct PendingWebDownloadItem {
    pub orig_url: String,
    pub referer: Option<String>,
    pub fallback_bytes: Option<Vec<u8>>,
    pub fallback_name: Option<String>,
}

/// 待确认创建文件夹的图片落盘批次类型（本地复制或网络下载）。
#[derive(Clone, Debug)]
pub enum PendingImageBatchKind {
    LocalCopy(Vec<PendingImageCopyItem>),
    WebDownload(Vec<PendingWebDownloadItem>),
}

impl PendingImageBatchKind {
    pub fn len(&self) -> usize {
        match self {
            Self::LocalCopy(items) => items.len(),
            Self::WebDownload(items) => items.len(),
        }
    }
}

/// 同一次插入/拖入中共享同一目标目录的待落盘图片批次。
#[derive(Clone, Debug)]
pub struct PendingImageCopyBatch {
    pub tab_id: TabId,
    pub doc_path: Option<PathBuf>,
    pub generation: u64,
    pub target_dir: PathBuf,
    pub kind: PendingImageBatchKind,
}

pub struct ImageFolderModalState {
    pub open: bool,
    pub batch: Option<PendingImageCopyBatch>,
    pub focus: FocusHandle,
}

impl ImageFolderModalState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            open: false,
            batch: None,
            focus: cx.focus_handle(),
        }
    }

    pub fn open(
        &mut self,
        batch: PendingImageCopyBatch,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        self.batch = Some(batch);
        self.open = true;
        self.focus.focus(window);
        cx.notify();
    }

    pub fn close(&mut self, _cx: &mut Context<Workspace>) -> Option<PendingImageCopyBatch> {
        if !self.open {
            return None;
        }
        self.open = false;
        self.batch.take()
    }

    pub fn render(&self, entity: &Entity<Workspace>, cx: &App) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let batch = self.batch.as_ref()?;
        let theme = *cx.theme();
        let target_display = batch.target_dir.display().to_string();
        let count = batch.kind.len();
        let is_web = matches!(batch.kind, PendingImageBatchKind::WebDownload(_));
        let owner_cancel = entity.clone();
        let owner_confirm = entity.clone();

        let path_card = div()
            .id("image-folder-modal-target")
            .track_focus(&self.focus)
            .px(px(12.))
            .py(px(10.))
            .rounded(px(8.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(fade(theme.borders.subtle, 0.9))
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(
                div()
                    .font_family(theme.mono())
                    .text_size(px(12.))
                    .line_height(px(17.5))
                    .text_color(theme.text.primary)
                    .child(target_display),
            )
            .when(count > 1, |el| {
                let summary = if is_web {
                    format!("本批共 {count} 张网络图片将下载到此目录")
                } else {
                    format!("本批共 {count} 张本地图片将复制到此目录")
                };
                el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.text.muted)
                        .child(summary),
                )
            });

        let description = if is_web {
            "目标图片文件夹尚不存在。是否创建该文件夹并下载图片？若取消，将保留原网络图片链接。"
        } else {
            "目标图片文件夹尚不存在。是否创建该文件夹并复制图片？若取消，将保留原图片路径引用。"
        };
        let confirm_label = if is_web {
            "创建并下载"
        } else {
            "创建并复制"
        };
        let footer_hint = if is_web {
            "Esc 保留原链接 · Enter 创建并下载"
        } else {
            "Esc 保留原路径 · Enter 创建并复制"
        };

        Some(
            Modal::new(
                "image-folder-modal",
                "创建图片文件夹",
                move |window, cx| {
                    owner_cancel.update(cx, |this, cx| this.close_image_folder_modal(window, cx));
                },
                move |window, cx| {
                    owner_confirm.update(cx, |this, cx| {
                        this.confirm_image_folder_modal(window, cx);
                    });
                },
            )
            .width(440.)
            .header_icon(icons::FOLDER)
            .description(description)
            .footer_hint(footer_hint)
            .labels("否（保留原路径）", confirm_label)
            .child(path_card)
            .into_any_element(),
        )
    }
}
