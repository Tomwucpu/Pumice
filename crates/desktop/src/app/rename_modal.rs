//! 当前文档居中重命名模态框（基于 `ui::Modal` + `Field`，侧栏收起时亦可随时使用）。

use std::path::PathBuf;

use gpui::{prelude::*, *};
use pumice_storage::split_name_parts;

use super::Workspace;
use crate::ui::{Field, Modal};

pub struct RenameModalState {
    pub open: bool,
    pub path: Option<PathBuf>,
    pub field: Entity<Field>,
    pub error: Option<String>,
}

impl RenameModalState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let field = cx.new(|cx| Field::new("", cx).placeholder("输入新文件名…").compact());
        Self {
            open: false,
            path: None,
            field,
            error: None,
        }
    }

    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Workspace>) {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let (stem, _) = split_name_parts(&name, false);
        self.path = Some(path);
        self.error = None;
        self.open = true;
        self.field.update(cx, |f, cx| {
            f.set(&name, cx);
            f.select_range(0..stem.len(), cx);
        });
        self.field.read(cx).focus().focus(window);
    }

    pub fn close(&mut self, cx: &mut Context<Workspace>) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.path = None;
        self.error = None;
        self.field.update(cx, |f, cx| f.set("", cx));
        true
    }

    pub fn render(&self, entity: &Entity<Workspace>, _cx: &App) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let owner_cancel = entity.clone();
        let owner_confirm = entity.clone();

        Some(
            Modal::new(
                "rename-file-modal",
                "重命名当前文件",
                move |window, cx| {
                    owner_cancel.update(cx, |this, cx| this.close_rename_modal(window, cx));
                },
                move |window, cx| {
                    owner_confirm.update(cx, |this, cx| this.confirm_rename_modal(window, cx));
                },
            )
            .width(420.)
            .description("请输入新的文件名（保留或更改扩展名均可），保存后将同步更新路径与最近记录。")
            .labels("取消", "重命名")
            .child(self.field.clone())
            .error(self.error.clone().map(Into::into))
            .into_any_element(),
        )
    }
}
