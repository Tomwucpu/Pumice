//! 持久化配置 DTO（`settings.json`），严格保持既有字段名与序列化格式向后兼容。

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

pub(crate) const DEFAULT_IMAGE_DIRECTORY: &str = "./${filename}.assets";

/// 界面外观偏好。`System` 跟随窗口外观，其余为用户显式选择。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

/// Typora 风格的 Markdown 扩展语法开关，默认全关以对齐 Typora 1.14.9。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MarkdownSettings {
    pub enable_highlight: bool,
    pub enable_superscript: bool,
    pub enable_subscript: bool,
    pub enable_inline_math: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum ImageMode {
    #[default]
    PerDocument,
    SameDirectory,
    Custom,
    Reference,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ImageSettings {
    pub mode: ImageMode,
    pub directory: String,
    pub allow_typora: bool,
}

impl Default for ImageSettings {
    fn default() -> Self {
        Self {
            mode: ImageMode::PerDocument,
            directory: DEFAULT_IMAGE_DIRECTORY.into(),
            allow_typora: false,
        }
    }
}

/// 侧栏文件面板视图模式。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SidebarViewMode {
    #[default]
    Tree,
    Library,
}

/// 文件排序维度。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    #[default]
    Natural,
    Name,
    Modified,
    Created,
}

/// 排序方向。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

/// 文件树过滤模式。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TreeFilterMode {
    #[default]
    Supported,
    Custom,
    All,
}

/// 文件库过滤模式。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LibraryFilterMode {
    #[default]
    Supported,
    Custom,
}

/// 左侧边栏持久化配置。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct SidebarSettings {
    pub view_mode: SidebarViewMode,
    pub width: f32,
    pub root_folder: Option<PathBuf>,
    pub pinned_folders: Vec<PathBuf>,
    pub recent_folders: Vec<PathBuf>,
    pub sort_by: SortBy,
    pub sort_order: SortOrder,
    pub group_by_folder: bool,
    pub show_hidden_files: bool,
    pub tree_filter_mode: TreeFilterMode,
    pub tree_filter_patterns: Vec<String>,
    pub library_filter_mode: LibraryFilterMode,
    pub library_filter_patterns: Vec<String>,
}

impl Default for SidebarSettings {
    fn default() -> Self {
        Self {
            view_mode: SidebarViewMode::Tree,
            width: 268.0,
            root_folder: None,
            pinned_folders: Vec::new(),
            recent_folders: Vec::new(),
            sort_by: SortBy::Natural,
            sort_order: SortOrder::Asc,
            group_by_folder: true,
            show_hidden_files: false,
            tree_filter_mode: TreeFilterMode::Supported,
            tree_filter_patterns: Vec::new(),
            library_filter_mode: LibraryFilterMode::Supported,
            library_filter_patterns: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub images: ImageSettings,
    pub recent: Vec<PathBuf>,
    pub appearance: Appearance,
    /// 表格列宽，键为「文档路径#表格序号」，值为每列宽度（px）。
    /// 表格在源文中的偏移会随编辑漂移，所以键用路径加序号而不是偏移。
    pub table_widths: BTreeMap<String, Vec<f32>>,
    /// 左侧边栏视图、根目录、排序与过滤设置。
    pub sidebar: SidebarSettings,
    /// Markdown 扩展内联语法偏好设置。
    pub markdown: MarkdownSettings,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_backward_compatible_with_missing_fields() {
        let legacy: Settings = serde_json::from_str(r#"{"appearance":"dark"}"#).unwrap();
        assert_eq!(legacy.appearance, Appearance::Dark);
        assert_eq!(legacy.images, ImageSettings::default());
        assert_eq!(legacy.sidebar, SidebarSettings::default());
        assert_eq!(legacy.markdown, MarkdownSettings::default());
        assert!(legacy.recent.is_empty());
        assert!(legacy.table_widths.is_empty());
    }

    #[test]
    fn settings_round_trips_full_payload() {
        let mut original = Settings {
            images: ImageSettings {
                mode: ImageMode::Custom,
                directory: "./assets/${filename}".into(),
                allow_typora: true,
            },
            recent: vec![PathBuf::from(r"C:\notes\a.md")],
            appearance: Appearance::Light,
            table_widths: BTreeMap::from([(r"C:\notes\a.md#0".into(), vec![100.0, 200.5])]),
            sidebar: SidebarSettings {
                view_mode: SidebarViewMode::Library,
                width: 312.0,
                root_folder: Some(PathBuf::from(r"C:\notes")),
                pinned_folders: vec![PathBuf::from(r"C:\notes\sub")],
                recent_folders: vec![PathBuf::from(r"C:\notes")],
                sort_by: SortBy::Modified,
                sort_order: SortOrder::Desc,
                group_by_folder: false,
                show_hidden_files: true,
                tree_filter_mode: TreeFilterMode::All,
                tree_filter_patterns: vec!["*.txt".into()],
                library_filter_mode: LibraryFilterMode::Custom,
                library_filter_patterns: vec!["!draft-*.md".into()],
            },
            markdown: MarkdownSettings {
                enable_highlight: true,
                enable_superscript: true,
                enable_subscript: false,
                enable_inline_math: false,
            },
        };
        let json = serde_json::to_string(&original).unwrap();
        let restored: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.appearance, original.appearance);
        assert_eq!(restored.images, original.images);
        assert_eq!(restored.recent, original.recent);
        assert_eq!(restored.table_widths, original.table_widths);
        assert_eq!(restored.sidebar, original.sidebar);
        assert_eq!(restored.markdown, original.markdown);
        original.sidebar.view_mode = SidebarViewMode::Tree;
        assert_ne!(restored.sidebar, original.sidebar);
    }
}
