//! 应用级多窗口管理中心 `AppHub`（GPUI `Global`）：负责文档窗口、独立设置窗口与跨窗口配置/主题同步。

use std::path::PathBuf;

use gpui::{
    App, AppContext, Bounds, Global, Point, TitlebarOptions, WeakEntity, WindowBounds,
    WindowDecorations, WindowHandle, WindowOptions, px, size,
};
use pumice_storage::{Settings, Store};

use super::{SettingsWindow, Workspace};
use crate::ui::theme::Theme;

/// 窗口启动模式：区分主窗口启动恢复流与 `Ctrl+Shift+N` 新建空白窗口。
#[derive(Clone, Debug)]
pub enum WindowLaunch {
    Primary { initial: Option<PathBuf> },
    NewBlank,
}

#[derive(Default)]
pub struct AppHub {
    next_window_id: u64,
    windows: Vec<(u64, WeakEntity<Workspace>)>,
    settings_window: Option<(WindowHandle<SettingsWindow>, WeakEntity<SettingsWindow>)>,
}

impl Global for AppHub {}

impl AppHub {
    /// 初始化全局 `AppHub`（在 `main.rs` 启动回调中调用一次）。
    pub fn init(cx: &mut App) {
        if cx.try_global::<Self>().is_none() {
            cx.set_global(Self {
                next_window_id: 1,
                windows: Vec::new(),
                settings_window: None,
            });
        }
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
        let mut bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
        if existing_count > 0 {
            let step = ((existing_count % 6) as f32) * 28.0;
            bounds.origin = Point {
                x: bounds.origin.x + px(step),
                y: bounds.origin.y + px(step),
            };
        }
        let window_id = Self::alloc_window_id(cx);
        if let Ok(handle) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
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
    pub fn open_settings_window(initial: Option<Settings>, cx: &mut App) {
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

        let snapshot = initial.unwrap_or_else(|| {
            Store::local()
                .ok()
                .and_then(|s| s.settings().ok())
                .unwrap_or_default()
        });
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
    pub fn broadcast_settings(source_id: u64, settings: Settings, cx: &mut App) {
        let targets = Self::live_windows(cx);
        for (id, weak) in targets {
            if id == source_id {
                continue;
            }
            let snapshot = settings.clone();
            _ = weak.update(cx, |ws, cx| ws.apply_external_settings(snapshot, cx));
        }
        let settings_target = cx
            .try_global::<Self>()
            .and_then(|hub| hub.settings_window.as_ref().map(|(_, weak)| weak.clone()));
        if let Some(weak) = settings_target {
            let snapshot = settings;
            _ = weak.update(cx, |sw, cx| sw.sync_external_settings(snapshot, cx));
        }
    }

    /// 将独立设置窗口修改后的设置实时广播到全部活跃文档窗口。
    pub fn broadcast_settings_from_settings(settings: Settings, cx: &mut App) {
        let targets = Self::live_windows(cx);
        for (_, weak) in targets {
            let snapshot = settings.clone();
            _ = weak.update(cx, |ws, cx| ws.apply_external_settings(snapshot, cx));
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
