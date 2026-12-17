//! 应用级多窗口管理中心 `AppHub`（GPUI `Global`）：负责窗口编号、创建与跨窗口配置/主题同步。

use std::path::PathBuf;

use gpui::{
    App, AppContext, Bounds, Global, Point, TitlebarOptions, WeakEntity, WindowBounds,
    WindowDecorations, WindowOptions, px, size,
};
use pumice_storage::Settings;

use super::Workspace;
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
}

impl Global for AppHub {}

impl AppHub {
    /// 初始化全局 `AppHub`（在 `main.rs` 启动回调中调用一次）。
    pub fn init(cx: &mut App) {
        if cx.try_global::<Self>().is_none() {
            cx.set_global(Self {
                next_window_id: 1,
                windows: Vec::new(),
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
        if cx.try_global::<Self>().is_some() {
            let hub = cx.global_mut::<Self>();
            hub.windows.retain(|(id, w)| *id != window_id && w.upgrade().is_some());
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

    /// 创建并打开一个新的 Pumice 窗口，并自动注册到全局 `AppHub`。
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

    /// 将任一窗口修改后的设置实时同步到所有其他活跃窗口。
    pub fn broadcast_settings(source_id: u64, settings: Settings, cx: &mut App) {
        let targets = Self::live_windows(cx);
        for (id, weak) in targets {
            if id == source_id {
                continue;
            }
            let snapshot = settings.clone();
            _ = weak.update(cx, |ws, cx| ws.apply_external_settings(snapshot, cx));
        }
    }

    /// 切换主题后同步更新全局主题、清空全部窗口渲染缓存并刷新窗口。
    pub fn broadcast_theme(next: Theme, cx: &mut App) {
        cx.set_global(next);
        let targets = Self::live_windows(cx);
        for (_, weak) in targets {
            _ = weak.update(cx, |ws, cx| {
                ws.editor.update(cx, |ed, cx| ed.clear_render_cache(cx));
                cx.notify();
            });
        }
        cx.refresh_windows();
    }

    /// 退出前确保其余所有活跃窗口挂起的防抖配置均已落盘。
    pub fn flush_other_windows(source_id: u64, cx: &mut App) {
        let targets = Self::live_windows(cx);
        for (id, weak) in targets {
            if id == source_id {
                continue;
            }
            _ = weak.update(cx, |ws, _| {
                ws.session.flush_settings();
            });
        }
    }
}
