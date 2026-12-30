//! 编译期嵌入 SVG 图标资源注册源。

use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{AssetSource, Result, SharedString};

static TRANSIENT_ASSETS: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();
static NEXT_TRANSIENT_ID: AtomicU64 = AtomicU64::new(1);

fn transient_store() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    TRANSIENT_ASSETS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 注册一次性内存资源键（供 SVG 远程图片与 `data:` URI 复用 GPUI `ImageAssetLoader`）。
pub fn insert_transient_asset(bytes: Vec<u8>) -> String {
    let id = NEXT_TRANSIENT_ID.fetch_add(1, Ordering::Relaxed);
    let key = format!("__pumice_transient/{id}");
    transient_store()
        .lock()
        .expect("内存资源锁已损坏")
        .insert(key.clone(), bytes);
    key
}

pub fn remove_transient_asset(key: &str) {
    transient_store()
        .lock()
        .expect("内存资源锁已损坏")
        .remove(key);
}

/// 全部图标在编译期嵌入可执行文件，运行时不依赖外部目录。
pub struct Assets;

macro_rules! icons {
    ($($name:literal => $file:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/icons/", $file)))),*
        ];
    };
}

icons! {
    "icons/sidebar.svg" => "sidebar.svg",
    "icons/back.svg" => "back.svg",
    "icons/sun.svg" => "sun.svg",
    "icons/moon.svg" => "moon.svg",
    "icons/settings.svg" => "settings.svg",
    "icons/minimize.svg" => "minimize.svg",
    "icons/maximize.svg" => "maximize.svg",
    "icons/restore.svg" => "restore.svg",
    "icons/close.svg" => "close.svg",
    "icons/search.svg" => "search.svg",
    "icons/arrow-up.svg" => "arrow-up.svg",
    "icons/arrow-down.svg" => "arrow-down.svg",
    "icons/chevron-down.svg" => "chevron-down.svg",
    "icons/chevron-left.svg" => "chevron-left.svg",
    "icons/split-horizontal.svg" => "split-horizontal.svg",
    "icons/merge-left.svg" => "merge-left.svg",
    "icons/merge-right.svg" => "merge-right.svg",
    "icons/chevron-right.svg" => "chevron-right.svg",
    "icons/chevrons-up-down.svg" => "chevrons-up-down.svg",
    "icons/appearance.svg" => "appearance.svg",
    "icons/image.svg" => "image.svg",
    "icons/image-off.svg" => "image-off.svg",
    "icons/markdown.svg" => "markdown.svg",
    "icons/keyboard.svg" => "keyboard.svg",
    "icons/folder.svg" => "folder.svg",
    "icons/file.svg" => "file.svg",
    "icons/outline.svg" => "outline.svg",
    "icons/mode.svg" => "mode.svg",
    "icons/eye.svg" => "eye.svg",
    "icons/view.svg" => "view.svg",
    "icons/check.svg" => "check.svg",
    "icons/align-left.svg" => "align-left.svg",
    "icons/align-center.svg" => "align-center.svg",
    "icons/align-right.svg" => "align-right.svg",
    "icons/grip-vertical.svg" => "grip-vertical.svg",
    "icons/grip-horizontal.svg" => "grip-horizontal.svg",
    "icons/plus.svg" => "plus.svg",
    "icons/minus.svg" => "minus.svg",
    "icons/fit.svg" => "fit.svg",
    "icons/more-vertical.svg" => "more-vertical.svg",
    "icons/file-tree.svg" => "file-tree.svg",
    "icons/file-list.svg" => "file-list.svg",
    "icons/folder-open.svg" => "folder-open.svg",
    "icons/pin.svg" => "pin.svg",
    "icons/trash.svg" => "trash.svg",
    "icons/refresh.svg" => "refresh.svg",
    "icons/folder-group.svg" => "folder-group.svg",
    "icons/sort-natural.svg" => "sort-natural.svg",
    "icons/sort-alpha.svg" => "sort-alpha.svg",
    "icons/sort-modified.svg" => "sort-modified.svg",
    "icons/sort-created.svg" => "sort-created.svg",
    "icons/case-sensitive.svg" => "case-sensitive.svg",
    "icons/whole-word.svg" => "whole-word.svg",
    "icons/regex.svg" => "regex.svg",
    "icons/replace.svg" => "replace.svg",
    "icons/replace-all.svg" => "replace-all.svg",
    "icons/copy.svg" => "copy.svg",
    "icons/maximize-2.svg" => "maximize-2.svg",
    "icons/menu.svg" => "menu.svg",
    "icons/new-window.svg" => "new-window.svg",
    "icons/history.svg" => "history.svg",
    "icons/save.svg" => "save.svg",
    "icons/save-as.svg" => "save-as.svg",
    "icons/rename.svg" => "rename.svg",
    "icons/bold.svg" => "bold.svg",
    "icons/italic.svg" => "italic.svg",
    "icons/code.svg" => "code.svg",
    "icons/link.svg" => "link.svg",
    "icons/quote.svg" => "quote.svg",
    "icons/list-bullet.svg" => "list-bullet.svg",
    "icons/list-ordered.svg" => "list-ordered.svg",
    "icons/list-check.svg" => "list-check.svg",
    "icons/more-horizontal.svg" => "more-horizontal.svg",
    "icons/paste.svg" => "paste.svg",
    "icons/cut.svg" => "cut.svg",
    "icons/outdent.svg" => "outdent.svg",
    "icons/indent.svg" => "indent.svg",
    "icons/alert-note.svg" => "alert-note.svg",
    "icons/alert-tip.svg" => "alert-tip.svg",
    "icons/alert-important.svg" => "alert-important.svg",
    "icons/alert-warning.svg" => "alert-warning.svg",
    "icons/alert-caution.svg" => "alert-caution.svg",
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = transient_store()
            .lock()
            .expect("内存资源锁已损坏")
            .get(path)
            .cloned()
        {
            return Ok(Some(Cow::Owned(bytes)));
        }
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path.is_empty() {
            return Ok(vec!["icons".into()]);
        }
        if path == "icons" {
            return Ok(ICONS
                .iter()
                .filter_map(|(name, _)| name.strip_prefix("icons/").map(SharedString::from))
                .collect());
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads_from_the_registry() {
        for (name, bytes) in ICONS {
            assert!(
                bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml"),
                "{name} 不是 SVG"
            );
            let loaded = Assets.load(name).unwrap().expect("图标应能加载");
            assert_eq!(loaded.len(), bytes.len(), "{name}");
        }
    }

    #[test]
    fn list_exposes_the_icon_directory() {
        let names = Assets.list("icons").unwrap();
        assert_eq!(names.len(), ICONS.len());
        assert_eq!(Assets.list("").unwrap(), vec![SharedString::from("icons")]);
        assert!(Assets.list("missing").unwrap().is_empty());
        assert!(Assets.load("icons/missing.svg").unwrap().is_none());
    }
}
