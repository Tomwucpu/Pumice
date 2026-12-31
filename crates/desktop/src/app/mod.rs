//! 桌面端应用根编排层：快捷键绑定、窗口外壳与子模块集合。

pub mod bindings;
mod content_footer;
mod drop;
mod editor_context_menu;
mod editor_toolbar;
mod empty_workspace;
mod file_menu;
mod files;
mod find_bar;
pub mod http;
pub mod hub;
mod image_folder_modal;
mod palette;
mod quick_open;
mod rename_modal;
mod settings_window;
mod sidebar_hover;
mod table_modal;
mod tabs_bar;
mod titlebar;
mod toast;
mod view_menu;
mod welcome;
pub mod workspace;
mod zoom_bar;

pub use hub::{AppHub, WindowLaunch};
pub use settings_window::SettingsWindow;
pub use workspace::Workspace;
