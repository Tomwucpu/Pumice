//! 桌面端应用根编排层：快捷键绑定、窗口外壳与子模块集合。

mod content_footer;
pub mod bindings;
mod files;
mod find_bar;
pub mod http;
mod palette;
mod titlebar;
mod toast;
mod welcome;
pub mod workspace;

pub use workspace::Workspace;
