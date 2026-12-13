//! 桌面端应用根编排层：快捷键绑定、窗口外壳与子模块集合。

pub mod bindings;
mod files;
mod find_bar;
mod palette;
mod statusbar;
mod titlebar;
mod toast;
mod welcome;
pub mod workspace;

pub use workspace::Workspace;
