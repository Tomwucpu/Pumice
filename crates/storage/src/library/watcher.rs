//! 递归目录文件变更监听器（过滤高频构建/版本目录并支持事件驱动阻塞唤醒）。

use std::{path::Path, sync::mpsc, time::Duration};

use anyhow::{Context, Result};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// 过滤无需触发侧栏刷新的高频构建或版本控制目录。
pub(super) fn is_ignored_watch_path(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component.as_os_str().to_str(),
            Some(".git" | "target" | "node_modules" | ".svn" | ".hg")
        )
    })
}

/// 递归目录监听器句柄：保持系统监听存活，释放时自动关闭对应接收端。
pub struct FolderWatcher {
    _watcher: RecommendedWatcher,
}

/// 事件驱动的目录变更接收端，可在后台线程阻塞等待并按防抖窗口合并突发变更。
pub struct FolderWatchReceiver {
    rx: mpsc::Receiver<()>,
}

impl FolderWatcher {
    /// 开始监听指定根目录及其子目录的文件增删改/重命名，并返回监听句柄与事件接收端。
    pub fn watch_split(root: &Path) -> Result<(Self, FolderWatchReceiver)> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && !matches!(event.kind, EventKind::Access(_))
                && (event.paths.is_empty()
                    || event.paths.iter().any(|p| !is_ignored_watch_path(p)))
            {
                let _ = tx.send(());
            }
        })
        .context("无法初始化目录监听")?;
        watcher
            .watch(root, RecursiveMode::Recursive)
            .with_context(|| format!("无法监听目录 {}", root.display()))?;
        Ok((Self { _watcher: watcher }, FolderWatchReceiver { rx }))
    }
}

impl FolderWatchReceiver {
    /// 阻塞等待至少一次变更，并在 `debounce` 静默期内合并连续事件；
    /// 监听句柄释放导致通道断开时返回 `false`。
    pub fn wait_debounced(&self, debounce: Duration) -> bool {
        if self.rx.recv().is_err() {
            return false;
        }
        loop {
            match self.rx.recv_timeout(debounce) {
                Ok(()) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => return true,
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
    }
}
