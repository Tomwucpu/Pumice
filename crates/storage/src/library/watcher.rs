//! 递归目录文件变更监听器。

use std::{path::Path, sync::mpsc};

use anyhow::{Context, Result};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// 递归目录监听器：将变更事件合并推送到非阻塞通道，供 UI 防抖刷新。
pub struct FolderWatcher {
    _watcher: RecommendedWatcher,
    rx: mpsc::Receiver<()>,
}

impl FolderWatcher {
    /// 开始监听指定根目录及其子目录的文件增删改/重命名。
    pub fn watch(root: &Path) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && !matches!(event.kind, EventKind::Access(_))
            {
                let _ = tx.send(());
            }
        })
        .context("无法初始化目录监听")?;
        watcher
            .watch(root, RecursiveMode::Recursive)
            .with_context(|| format!("无法监听目录 {}", root.display()))?;
        Ok(Self {
            _watcher: watcher,
            rx,
        })
    }

    /// 消费并清空当前积压的所有变更信号，若有至少一次变更则返回 `true`。
    pub fn take_changed(&self) -> bool {
        let mut changed = false;
        while self.rx.try_recv().is_ok() {
            changed = true;
        }
        changed
    }
}
