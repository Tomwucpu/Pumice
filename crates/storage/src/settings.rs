//! 持久化配置 DTO（`settings.json`），严格保持既有字段名与序列化格式向后兼容。

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

pub(crate) const DEFAULT_IMAGE_DIRECTORY: &str = "./${filename}.assets";

/// 最近打开文件列表保留上限（对齐 Typora 1.14.9 菜单体验与方案约定）。
pub const MAX_RECENT_FILES: usize = 8;

/// 界面外观偏好。`System` 跟随窗口外观，其余为用户显式选择。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

fn default_true() -> bool {
    true
}

fn default_extension() -> String {
    "md".into()
}

/// 启动选项（严格对齐 Typora 1.14.9 `restoreWhenLaunch` 4 项）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StartupAction {
    /// 打开新文件（空白文档，不挂载目录）。
    NewFile,
    /// 重新打开上次使用的目录（挂载上次根目录 + 空白文档）。
    RestoreLastFolders,
    /// 重新打开上次使用的文件和目录（默认；首次运行无记录时展示示例文档）。
    #[default]
    RestoreLastFilesAndFolders,
    /// 打开指定目录（挂载 `startup_folder` + 空白文档）。
    OpenCustomFolder,
}

/// 默认文件类型下拉预设（对齐 Typora 1.14.9：3 预设 + 自定义扩展名）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultExtensionPreset {
    Md,
    Markdown,
    Text,
    Custom,
}

/// 拖入文件夹行为（对齐 Typora 1.14.9 `actionWhenDropFolder`）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DropFolderAction {
    #[default]
    OpenInApp,
    InsertFolderLink,
}

/// 拖入 Markdown 文件行为（对齐 Typora 1.14.9 `actionWhenDropFile`）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DropMarkdownAction {
    #[default]
    OpenInApp,
    InsertFileLink,
}

/// 拖入图片 / 其他文件行为（适配 Pumice 实际能力，替代无 Pandoc 后端的导入项）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DropOtherAction {
    /// 图片按当前图片规则插入，其他文件插入链接。
    #[default]
    InsertMediaOrLink,
    /// 统一插入文件链接。
    InsertFileLink,
}

/// 文件管理设置（启动、大纲折叠、默认扩展名、保存恢复、最近历史与窗口拖放）。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct FileSettings {
    pub startup_action: StartupAction,
    pub startup_folder: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub outline_collapsible: bool,
    #[serde(default = "default_extension")]
    pub default_extension: String,
    pub auto_save: bool,
    pub auto_save_on_switch: bool,
    #[serde(default = "default_true")]
    pub remember_recent: bool,
    pub drop_folder_action: DropFolderAction,
    pub drop_markdown_action: DropMarkdownAction,
    pub drop_other_action: DropOtherAction,
    pub last_opened_file: Option<PathBuf>,
    pub has_launched: bool,
}

impl Default for FileSettings {
    fn default() -> Self {
        Self {
            startup_action: StartupAction::RestoreLastFilesAndFolders,
            startup_folder: None,
            outline_collapsible: true,
            default_extension: default_extension(),
            auto_save: false,
            auto_save_on_switch: false,
            remember_recent: true,
            drop_folder_action: DropFolderAction::OpenInApp,
            drop_markdown_action: DropMarkdownAction::OpenInApp,
            drop_other_action: DropOtherAction::InsertMediaOrLink,
            last_opened_file: None,
            has_launched: false,
        }
    }
}

/// 按 Typora 规则规范化默认扩展名：小写、去除前导 `.` 与非法字符，允许 `[a-z0-9_-]` 及点分隔复合扩展，空值回退 `"md"`。
pub fn normalize_default_extension(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let trimmed = lower.trim_start_matches('.');
    let segments: Vec<String> = trimmed
        .split('.')
        .map(|seg| {
            seg.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect::<String>()
        })
        .filter(|seg| !seg.is_empty())
        .collect();
    if segments.is_empty() {
        "md".into()
    } else {
        segments.join(".")
    }
}

fn is_canonical_extension(ext: &str) -> bool {
    !ext.is_empty()
        && ext.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        })
}

impl FileSettings {
    /// 返回合法有效的默认扩展名（不含前导 `.`），非法或空值时回退 `"md"`。
    pub fn effective_extension(&self) -> &str {
        if is_canonical_extension(&self.default_extension) {
            &self.default_extension
        } else {
            "md"
        }
    }

    /// 将当前有效扩展名映射到下拉预设枚举。
    pub fn extension_preset(&self) -> DefaultExtensionPreset {
        match self.effective_extension() {
            "md" => DefaultExtensionPreset::Md,
            "markdown" => DefaultExtensionPreset::Markdown,
            "text" => DefaultExtensionPreset::Text,
            _ => DefaultExtensionPreset::Custom,
        }
    }
}

/// Typora 风格的 Markdown 扩展语法与输入配对偏好，保持字段级向后兼容。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MarkdownSettings {
    pub enable_highlight: bool,
    pub enable_superscript: bool,
    pub enable_subscript: bool,
    pub enable_inline_math: bool,
    /// 自动配对括号和引号（默认开，对齐 Typora 1.14.9）。
    #[serde(default = "default_true")]
    pub auto_pair_brackets: bool,
    /// 自动配对 Markdown 行内符号（默认关，对齐 Typora 1.14.9）。
    pub auto_pair_markdown: bool,
    /// 中文全角标点兼容（默认开）。
    #[serde(default = "default_true")]
    pub remap_cjk_punctuation: bool,
}

impl Default for MarkdownSettings {
    fn default() -> Self {
        Self {
            enable_highlight: false,
            enable_superscript: false,
            enable_subscript: false,
            enable_inline_math: false,
            auto_pair_brackets: true,
            auto_pair_markdown: false,
            remap_cjk_punctuation: true,
        }
    }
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
    /// 文件管理、启动行为、自动保存与窗口拖放设置。
    pub file: FileSettings,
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
        assert_eq!(legacy.file, FileSettings::default());
        assert!(legacy.file.outline_collapsible);
        assert!(legacy.file.remember_recent);
        assert_eq!(legacy.file.effective_extension(), "md");
        assert_eq!(
            legacy.file.startup_action,
            StartupAction::RestoreLastFilesAndFolders
        );
        assert!(legacy.markdown.auto_pair_brackets);
        assert!(!legacy.markdown.auto_pair_markdown);
        assert!(legacy.markdown.remap_cjk_punctuation);
        assert!(legacy.recent.is_empty());
        assert!(legacy.table_widths.is_empty());

        // 仅含旧版 markdown 字段的 settings.json 反序列化时，新字段应回退到默认值。
        let partial_md: Settings = serde_json::from_str(
            r#"{"markdown":{"enable_highlight":true,"enable_inline_math":true}}"#,
        )
        .unwrap();
        assert!(partial_md.markdown.enable_highlight);
        assert!(partial_md.markdown.enable_inline_math);
        assert!(partial_md.markdown.auto_pair_brackets);
        assert!(!partial_md.markdown.auto_pair_markdown);
        assert!(partial_md.markdown.remap_cjk_punctuation);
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
                auto_pair_brackets: false,
                auto_pair_markdown: true,
                remap_cjk_punctuation: false,
            },
            file: FileSettings {
                startup_action: StartupAction::OpenCustomFolder,
                startup_folder: Some(PathBuf::from(r"C:\notes")),
                outline_collapsible: false,
                default_extension: "rmarkdown".into(),
                auto_save: true,
                auto_save_on_switch: true,
                remember_recent: false,
                drop_folder_action: DropFolderAction::InsertFolderLink,
                drop_markdown_action: DropMarkdownAction::InsertFileLink,
                drop_other_action: DropOtherAction::InsertFileLink,
                last_opened_file: Some(PathBuf::from(r"C:\notes\a.md")),
                has_launched: true,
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
        assert_eq!(restored.file, original.file);
        original.sidebar.view_mode = SidebarViewMode::Tree;
        assert_ne!(restored.sidebar, original.sidebar);
    }

    #[test]
    fn normalize_default_extension_and_presets_follow_typora_rules() {
        assert_eq!(normalize_default_extension(""), "md");
        assert_eq!(normalize_default_extension("   "), "md");
        assert_eq!(normalize_default_extension("..."), "md");
        assert_eq!(normalize_default_extension("中文"), "md");
        assert_eq!(normalize_default_extension(".MD"), "md");
        assert_eq!(normalize_default_extension("  .Markdown  "), "markdown");
        assert_eq!(normalize_default_extension("TEXT"), "text");
        assert_eq!(normalize_default_extension("*.mmd"), "mmd");
        assert_eq!(normalize_default_extension("..note_1-2..txt.."), "note_1-2.txt");

        let mut file = FileSettings::default();
        assert_eq!(file.extension_preset(), DefaultExtensionPreset::Md);
        file.default_extension = "markdown".into();
        assert_eq!(file.extension_preset(), DefaultExtensionPreset::Markdown);
        file.default_extension = "text".into();
        assert_eq!(file.extension_preset(), DefaultExtensionPreset::Text);
        file.default_extension = "rmd".into();
        assert_eq!(file.extension_preset(), DefaultExtensionPreset::Custom);
        assert_eq!(file.effective_extension(), "rmd");
        file.default_extension = "  ".into();
        assert_eq!(file.effective_extension(), "md");
        assert_eq!(file.extension_preset(), DefaultExtensionPreset::Md);

        // 部分字段反序列化时，缺失布尔开关应回退为正确的默认值（true）。
        let partial: Settings =
            serde_json::from_str(r#"{"file":{"auto_save":true}}"#).unwrap();
        assert!(partial.file.auto_save);
        assert!(!partial.file.auto_save_on_switch);
        assert!(partial.file.outline_collapsible);
        assert!(partial.file.remember_recent);
        assert_eq!(partial.file.effective_extension(), "md");
    }
}
