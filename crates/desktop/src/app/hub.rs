//! 应用级多窗口管理中心 `AppHub`（GPUI `Global`）：负责文档窗口、独立设置窗口与跨窗口配置/主题同步。

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use gpui::{
    App, AppContext, Bounds, Context, Global, Point, Task, TitlebarOptions, WeakEntity, WindowBounds,
    WindowDecorations, WindowHandle, WindowOptions, px, size,
};
use pumice_storage::{MAX_RECENT_FILES, Settings, Store, WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH};

use super::{SettingsWindow, Workspace};
use crate::ui::theme::Theme;

/// 窗口启动模式：区分主窗口启动恢复流与 `Ctrl+Shift+N` 新建空白窗口。
#[derive(Clone, Debug)]
pub enum WindowLaunch {
    Primary { initial: Option<PathBuf> },
    NewBlank,
    OpenFile(PathBuf),
}

pub struct AppHub {
    next_window_id: u64,
    windows: Vec<(u64, WeakEntity<Workspace>)>,
    settings_window: Option<(WindowHandle<SettingsWindow>, WeakEntity<SettingsWindow>)>,
    settings: Settings,
    settings_writer: Arc<SettingsWriter>,
    settings_save_task: Option<Task<()>>,
}

/// 所有窗口共用一个待写快照与写入锁。快照在应用修改合并后生成，后台只领取最新的一份。
struct SettingsWriter {
    store: Option<Store>,
    pending: Mutex<Option<Settings>>,
    io: Mutex<()>,
}

impl SettingsWriter {
    fn queue(&self, settings: &Settings) {
        if self.store.is_some() {
            *self.pending.lock().unwrap() = Some(settings.clone());
        }
    }

    fn flush(&self) -> Result<()> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let _io = self.io.lock().unwrap();
        let snapshot = self.pending.lock().unwrap().take();
        if let Some(snapshot) = snapshot
            && let Err(error) = store.save_settings(&snapshot)
        {
            // 写盘期间可以接收新设置。失败时仅在没有更新快照的情况下保留旧快照供下次重试。
            self.pending.lock().unwrap().get_or_insert(snapshot);
            return Err(error);
        }
        Ok(())
    }
}

impl Global for AppHub {}

impl AppHub {
    /// 初始化全局 `AppHub`（在 `main.rs` 启动回调中调用一次）。
    pub fn init(cx: &mut App) {
        if cx.try_global::<Self>().is_none() {
            cx.set_global(Self::new(Store::local().ok()));
        }
    }

    fn new(store: Option<Store>) -> Self {
        let mut settings = store
            .as_ref()
            .and_then(|s| s.settings().ok())
            .unwrap_or_default();
        settings.recent.truncate(MAX_RECENT_FILES);
        Self {
            // 启动后恢复旧草稿时，新窗口的标签路径不可与待恢复队列重名。
            next_window_id: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default().as_micros() as u64,
            windows: Vec::new(),
            settings_window: None,
            settings,
            settings_writer: Arc::new(SettingsWriter {
                store,
                pending: Mutex::new(None),
                io: Mutex::new(()),
            }),
            settings_save_task: None,
        }
    }

    pub fn settings(cx: &App) -> &Settings {
        &cx.global::<Self>().settings
    }

    fn apply_settings(&mut self, update: impl FnOnce(&mut Settings)) -> Settings {
        update(&mut self.settings);
        self.settings_writer.queue(&self.settings);
        self.settings.clone()
    }

    /// 仅更新当前窗口几何状态并排队防抖落盘，不向其他文档窗口或设置窗口广播冗余重绘。
    pub fn update_window_bounds_settings(
        update: impl FnOnce(&mut Settings),
        cx: &mut App,
    ) -> Settings {
        cx.global_mut::<Self>().apply_settings(update)
    }

    /// 在应用的最新设置上应用本次变更，再同步其他窗口。
    pub fn update_settings(
        source_id: Option<u64>,
        update: impl FnOnce(&mut Settings),
        cx: &mut App,
    ) -> Settings {
        let settings = cx.global_mut::<Self>().apply_settings(update);
        Self::broadcast_settings(source_id, &settings, cx);
        settings
    }

    /// 频繁变更共用一个防抖任务。后台开始写入时才读取待保存的设置。
    pub fn schedule_save_settings(cx: &mut Context<Workspace>) {
        let writer = cx.global::<Self>().settings_writer.clone();
        let task = cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let result = cx
                .background_executor()
                .spawn(async move { writer.flush() })
                .await;
            if let Err(err) = result {
                _ = weak.update(cx, |workspace, cx| {
                    workspace.note(format!("无法保存设置：{err:#}"), cx);
                });
            }
        });
        cx.global_mut::<Self>().settings_save_task = Some(task);
    }

    /// 即时保存和关窗都通过同一写入锁，等待已经开始的后台写入。
    pub fn flush_settings(cx: &mut App) -> Result<()> {
        let hub = cx.global_mut::<Self>();
        hub.settings_save_task.take();
        hub.settings_writer.flush()
    }

    pub fn alloc_window_id(cx: &mut App) -> u64 {
        Self::init(cx);
        let hub = cx.global_mut::<Self>();
        let id = hub.next_window_id;
        hub.next_window_id += 1;
        id
    }

    pub fn register_window(window_id: u64, weak: WeakEntity<Workspace>, cx: &mut App) {
        Self::init(cx);
        let hub = cx.global_mut::<Self>();
        hub.windows.retain(|(id, w)| *id != window_id && w.upgrade().is_some());
        hub.windows.push((window_id, weak));
    }

    pub fn unregister_window(window_id: u64, cx: &mut App) {
        let should_close_settings = if cx.try_global::<Self>().is_some() {
            let hub = cx.global_mut::<Self>();
            hub.windows.retain(|(id, w)| *id != window_id && w.upgrade().is_some());
            hub.windows.is_empty()
        } else {
            false
        };
        // 最后一个主文档窗口关闭时连带关闭独立设置窗口，避免孤立设置窗滞留进程。
        if should_close_settings {
            Self::close_settings_window(cx);
        }
    }

    fn live_windows(cx: &mut App) -> Vec<(u64, WeakEntity<Workspace>)> {
        if cx.try_global::<Self>().is_none() {
            return Vec::new();
        }
        let hub = cx.global_mut::<Self>();
        hub.windows.retain(|(_, w)| w.upgrade().is_some());
        hub.windows.clone()
    }

    /// 创建并打开一个新的 Pumice 文档窗口，并自动注册到全局 `AppHub`。
    pub fn open_workspace_window(launch: WindowLaunch, cx: &mut App) {
        Self::init(cx);
        let existing_count = Self::live_windows(cx).len();
        let saved_window = Self::settings(cx).window.clone();
        let primary_bounds = cx.primary_display().map(|d| d.bounds());
        let (max_w, max_h) = primary_bounds.map_or((None, None), |b| {
            (Some(f32::from(b.size.width)), Some(f32::from(b.size.height)))
        });
        let (win_w, win_h) = saved_window.clamped_size(max_w, max_h);
        let mut bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
        if existing_count > 0 {
            let step = ((existing_count % 6) as f32) * 28.0;
            bounds.origin = Point {
                x: bounds.origin.x + px(step),
                y: bounds.origin.y + px(step),
            };
            // 错开偏移后保持窗口中心仍在主屏范围内，避免触发 GPUI `check_given_bounds` 丢弃已保存尺寸。
            if let Some(display) = primary_bounds {
                let max_x = (display.right() - bounds.size.width).max(display.left());
                let max_y = (display.bottom() - bounds.size.height).max(display.top());
                bounds.origin.x = bounds.origin.x.clamp(display.left(), max_x);
                bounds.origin.y = bounds.origin.y.clamp(display.top(), max_y);
            }
        }
        let window_bounds = if existing_count == 0 && saved_window.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        };
        let window_id = Self::alloc_window_id(cx);
        if let Ok(handle) = cx.open_window(
            WindowOptions {
                window_bounds: Some(window_bounds),
                window_min_size: Some(size(px(WINDOW_MIN_WIDTH), px(WINDOW_MIN_HEIGHT))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Pumice".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| Workspace::new(window_id, launch, window, cx)),
        ) {
            if let Ok(entity) = handle.entity(cx) {
                Self::register_window(window_id, entity.downgrade(), cx);
            }
        }
    }

    /// 打开或激活全局单例独立设置窗口（`860 × 640`，支持缩放与最小尺寸约束）。
    pub fn open_settings_window(cx: &mut App) {
        Self::init(cx);
        let existing = cx
            .global::<Self>()
            .settings_window
            .as_ref()
            .map(|(handle, _)| *handle);
        if let Some(handle) = existing {
            if handle
                .update(cx, |_, window, _| {
                    window.activate_window();
                })
                .is_ok()
            {
                return;
            }
            Self::unregister_settings_window(cx);
        }

        let snapshot = Self::settings(cx).clone();
        let bounds = Bounds::centered(None, size(px(860.), px(640.)), cx);
        if let Ok(handle) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(680.), px(460.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("设置 — Pumice".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| SettingsWindow::new(snapshot, window, cx)),
        ) {
            if let Ok(entity) = handle.entity(cx) {
                cx.global_mut::<Self>().settings_window = Some((handle, entity.downgrade()));
            }
        }
    }

    pub fn unregister_settings_window(cx: &mut App) {
        if cx.try_global::<Self>().is_some() {
            cx.global_mut::<Self>().settings_window = None;
        }
    }

    pub fn close_settings_window(cx: &mut App) {
        if cx.try_global::<Self>().is_none() {
            return;
        }
        let existing = cx.global_mut::<Self>().settings_window.take();
        if let Some((handle, _)) = existing {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
    }

    /// 将任一文档窗口修改后的设置实时同步到所有其他活跃文档窗口及独立设置窗口。
    fn broadcast_settings(source_id: Option<u64>, settings: &Settings, cx: &mut App) {
        let targets = Self::live_windows(cx);
        for (id, weak) in targets {
            if Some(id) == source_id {
                continue;
            }
            let snapshot = settings.clone();
            _ = weak.update(cx, |ws, cx| ws.apply_external_settings(snapshot, cx));
        }
        if source_id.is_some()
            && let Some((_, weak)) = cx.global::<Self>().settings_window.clone()
        {
            let snapshot = settings.clone();
            _ = weak.update(cx, |sw, cx| sw.sync_external_settings(snapshot, cx));
        }
    }

    pub fn broadcast_file_renamed(source_id: u64, from: &std::path::Path, to: &std::path::Path, is_dir: bool, cx: &mut App) {
        for (id, weak) in Self::live_windows(cx) {
            if id != source_id {
                _ = weak.update(cx, |ws, cx| ws.remap_tab_paths(from, to, is_dir, cx));
            }
        }
    }

    pub fn broadcast_file_trashed(source_id: u64, path: &std::path::Path, cx: &mut App) {
        for (id, weak) in Self::live_windows(cx) {
            if id != source_id {
                _ = weak.update(cx, |ws, cx| ws.detach_trashed_tabs(path, cx));
            }
        }
    }

    /// 切换主题后同步更新全局主题、清空其他窗口渲染缓存并刷新全部窗口（含独立设置窗口）。
    pub fn broadcast_theme(source_id: Option<u64>, next: Theme, cx: &mut App) {
        cx.set_global(next);
        let targets = Self::live_windows(cx);
        for (id, weak) in targets {
            if source_id == Some(id) {
                continue;
            }
            _ = weak.update(cx, |ws, cx| {
                ws.refresh_theme_views(cx);
            });
        }
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, time::SystemTime};

    use pumice_storage::{SidebarTab, Store};

    use super::AppHub;
    use crate::features::sidebar::SidebarSettingsChange;

    fn test_root() -> PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("pumice-settings-{}-{timestamp}", std::process::id()))
    }

    #[test]
    fn delayed_resize_save_preserves_settings_from_other_windows() {
        let root = test_root();
        let store = Store::from_root(root.clone());
        let mut hub = AppHub::new(Some(store.clone()));
        let old_sidebar = hub.settings.sidebar.clone();

        // 窗口 A 调整尺寸，等待防抖；窗口 B 随后用自己的侧栏状态提交显隐变更。
        hub.apply_settings(|settings| {
            settings.window.width = 1420.0;
            settings.window.height = 860.0;
        });
        let delayed_writer = hub.settings_writer.clone();
        hub.apply_settings(|settings| settings.sidebar.active_tab = SidebarTab::Outline);
        let changed_sidebar = pumice_storage::SidebarSettings {
            visible: false,
            ..old_sidebar.clone()
        };
        let change = SidebarSettingsChange::new(old_sidebar, changed_sidebar);
        hub.apply_settings(|settings| change.apply_to(&mut settings.sidebar));
        hub.settings_writer.flush().unwrap();
        delayed_writer.flush().unwrap();

        let saved = store.settings().unwrap();
        assert_eq!((saved.window.width, saved.window.height), (1420.0, 860.0));
        assert_eq!(saved.sidebar.active_tab, SidebarTab::Outline);
        assert!(!saved.sidebar.visible);
        fs::remove_file(root.join("settings.json")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn failed_settings_save_can_retry_with_new_changes() {
        let root = test_root();
        let store = Store::from_root(root.clone());
        let mut hub = AppHub::new(Some(store.clone()));
        fs::write(&root, b"blocked settings directory").unwrap();

        // 写入失败后仍可刷盘，期间修改的设置和之前的修改一起保存。
        hub.apply_settings(|settings| settings.window.width = 1350.0);
        assert!(hub.settings_writer.flush().is_err());
        assert!(hub.settings_writer.pending.lock().unwrap().is_some());
        hub.apply_settings(|settings| settings.sidebar.visible = false);
        fs::remove_file(&root).unwrap();
        hub.settings_writer.flush().unwrap();

        let saved = store.settings().unwrap();
        assert_eq!(saved.window.width, 1350.0);
        assert!(!saved.sidebar.visible);
        fs::remove_file(root.join("settings.json")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
