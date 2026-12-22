//! 全局生效快捷键表（GPUI `Global`）与动态提示文案辅助。

use gpui::{App, Global, SharedString};
use pumice_storage::{ResolvedShortcuts, ShortcutCommandId};

/// 挂载在 GPUI `App` 上的全局生效快捷键表，由 `app::bindings::apply` 统一维护。
#[derive(Clone, Debug, Default)]
pub struct ActiveShortcuts(pub ResolvedShortcuts);

impl Global for ActiveShortcuts {}

/// 为 `gpui::App` 提供零样板的快捷键展示文案读取方法，供 `ui/`、`features/` 与 `app/` 共用。
pub trait AppShortcuts {
    /// 读取当前全局生效的快捷键解析表。
    fn shortcuts(&self) -> Option<&ResolvedShortcuts>;

    /// 读取指定命令的主快捷键展示文案（无快捷键时返回 `None`）。
    fn shortcut_display(&self, id: ShortcutCommandId) -> Option<String> {
        self.shortcuts()
            .and_then(|s| s.primary_display(id))
            .or_else(|| {
                // 测试或未初始化全局时的安全兜底：回退静态默认值。
                if self.shortcuts().is_none() {
                    ResolvedShortcuts::default().primary_display(id)
                } else {
                    None
                }
            })
    }

    /// 读取用于 `MenuItem::shortcut` 的字符串（无快捷键时返回空串，菜单自动隐藏）。
    fn shortcut_text(&self, id: ShortcutCommandId) -> SharedString {
        self.shortcut_display(id).unwrap_or_default().into()
    }

    /// 拼接带快捷键的提示文案（如 `"偏好设置 (Ctrl+,)"`）；无快捷键时仅返回标题。
    fn tooltip_with_shortcut(&self, label: &str, id: ShortcutCommandId) -> SharedString {
        match self.shortcut_display(id) {
            Some(key) => format!("{label} ({key})").into(),
            None => SharedString::from(label.to_owned()),
        }
    }
}

impl AppShortcuts for App {
    fn shortcuts(&self) -> Option<&ResolvedShortcuts> {
        self.try_global::<ActiveShortcuts>().map(|g| &g.0)
    }
}
