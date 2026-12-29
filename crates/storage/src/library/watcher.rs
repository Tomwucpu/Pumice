//! 递归目录文件变更监听器，支持事件驱动阻塞唤醒。

use std::{
    path::{Component, Path},
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

pub(super) fn should_refresh(root: &Path, event: &Event) -> bool {
    // 文件树可以显示构建目录和隐藏目录，因此目录名不能作为通用排除规则。
    !matches!(event.kind, EventKind::Access(_))
        && (event.paths.is_empty()
            || event.paths.iter().any(|path| {
                path.strip_prefix(root).is_ok_and(|relative| {
                    relative
                        .components()
                        .all(|component| matches!(component, Component::Normal(_)))
                })
            }))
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
        let root = std::path::absolute(root).context("无法解析目录监听路径")?;
        let watched_root = root.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && should_refresh(&watched_root, &event)
            {
                // 已有待处理信号时合并后续事件，避免高频变更累积无界队列。
                let _ = tx.try_send(());
            }
        })
        .context("无法初始化目录监听")?;
        watcher
            .watch(&root, RecursiveMode::Recursive)
            .with_context(|| format!("无法监听目录 {}", root.display()))?;
        Ok((Self { _watcher: watcher }, FolderWatchReceiver { rx }))
    }
}

impl FolderWatchReceiver {
    /// 阻塞等待至少一次变更，并在 `debounce` 静默期内合并连续事件；持续写入时最多再等待四个静默期。
    /// 监听句柄释放导致通道断开时返回 `false`。
    pub fn wait_debounced(&self, debounce: Duration) -> bool {
        if self.rx.recv().is_err() {
            return false;
        }
        let start = Instant::now();
        let max_delay = debounce.saturating_mul(4);
        while let Some(remaining) = max_delay.checked_sub(start.elapsed()) {
            match self.rx.recv_timeout(debounce.min(remaining)) {
                Ok(()) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => return true,
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
        true
    }
}
