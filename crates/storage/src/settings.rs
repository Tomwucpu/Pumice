//! 持久化配置 DTO（`settings.json`），严格保持既有字段名与序列化格式向后兼容。

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::shortcuts::ShortcutSettings;

pub(crate) const DEFAULT_IMAGE_DIRECTORY: &str = "./${filename}.assets";
pub(crate) const DEFAULT_ASSETS_DIRECTORY: &str = "./assets";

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

/// 自定义字号默认值与有效区间（px，对齐 Typora 9–24 px 约束）。
pub const DEFAULT_CUSTOM_FONT_SIZE: u16 = 14;
pub const MIN_CUSTOM_FONT_SIZE: u16 = 9;
pub const MAX_CUSTOM_FONT_SIZE: u16 = 24;

/// 编辑器缩放默认值与有效区间。
pub const DEFAULT_ZOOM_FACTOR: f32 = 1.0;
pub const MIN_ZOOM_FACTOR: f32 = 0.5;
pub const MAX_ZOOM_FACTOR: f32 = 2.0;

/// 字数统计阅读速度默认值与有效区间（词每分钟）。
pub const DEFAULT_WORDS_PER_MINUTE: u16 = 382;
pub const MIN_WORDS_PER_MINUTE: u16 = 1;
pub const MAX_WORDS_PER_MINUTE: u16 = 999;

/// 缩放档位预设（对齐 Typora 10 档缩放选项）。
pub const ZOOM_PRESETS: &[f32] = &[0.5, 0.67, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];

/// 阅读速度预设（对齐 Typora 慢/中/快 3 档预设）。
pub const WPM_PRESETS: &[(u16, &str)] = &[
    (120, "120 词每分钟（较慢）"),
    (240, "240 词每分钟（中等）"),
    (382, "382 词每分钟（较快）"),
];

fn default_true() -> bool {
    true
}

fn default_custom_font_size() -> u16 {
    DEFAULT_CUSTOM_FONT_SIZE
}

fn default_zoom_factor() -> f32 {
    DEFAULT_ZOOM_FACTOR
}

fn default_words_per_minute() -> u16 {
    DEFAULT_WORDS_PER_MINUTE
}

fn default_extension() -> String {
    "md".into()
}

/// 外观扩展显示设置（字号、缩放、状态栏、阅读速度与编辑器工具栏），保持字段级向后兼容。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct AppearanceSettings {
    pub use_custom_font_size: bool,
    #[serde(default = "default_custom_font_size")]
    pub custom_font_size: u16,
    #[serde(default = "default_zoom_factor")]
    pub zoom_factor: f32,
    pub zoom_by_mouse: bool,
    #[serde(default = "default_true")]
    pub show_status_bar: bool,
    #[serde(default = "default_words_per_minute")]
    pub words_per_minute: u16,
    pub show_toolbar: bool,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            use_custom_font_size: false,
            custom_font_size: DEFAULT_CUSTOM_FONT_SIZE,
            zoom_factor: DEFAULT_ZOOM_FACTOR,
            zoom_by_mouse: false,
            show_status_bar: true,
            words_per_minute: DEFAULT_WORDS_PER_MINUTE,
            show_toolbar: false,
        }
    }
}

impl AppearanceSettings {
    /// 返回裁剪后的自定义字号（9–24 px）。
    pub fn effective_custom_font_size(&self) -> u16 {
        self.custom_font_size
            .clamp(MIN_CUSTOM_FONT_SIZE, MAX_CUSTOM_FONT_SIZE)
    }

    /// 返回编辑器基础正文字号（自动模式 16 px，自定义模式 9–24 px）。
    pub fn effective_base_font_px(&self) -> f32 {
        if self.use_custom_font_size {
            self.effective_custom_font_size() as f32
        } else {
            16.0
        }
    }

    /// 返回裁剪后的缩放倍率（0.5–2.0；非有限值回退 1.0）。
    pub fn effective_zoom_factor(&self) -> f32 {
        if self.zoom_factor.is_finite() {
            self.zoom_factor.clamp(MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR)
        } else {
            DEFAULT_ZOOM_FACTOR
        }
    }

    /// 返回裁剪后的阅读速度（1–999 词每分钟）。
    pub fn effective_words_per_minute(&self) -> u16 {
        self.words_per_minute
            .clamp(MIN_WORDS_PER_MINUTE, MAX_WORDS_PER_MINUTE)
    }

    /// 返回当前缩放倍率对应的整数百分比（如 `125`）。
    pub fn zoom_percent(&self) -> u16 {
        (self.effective_zoom_factor() * 100.0).round() as u16
    }

    /// 按 `ZOOM_PRESETS` 档位步进缩放（`delta > 0` 放大，`delta < 0` 缩小）。
    pub fn step_zoom(&self, delta: i32) -> f32 {
        let cur = self.effective_zoom_factor();
        if delta == 0 {
            return cur;
        }
        const EPS: f32 = 0.005;
        if delta > 0 {
            let Some(first_gt) = ZOOM_PRESETS.iter().position(|&p| p > cur + EPS) else {
                return *ZOOM_PRESETS.last().unwrap_or(&MAX_ZOOM_FACTOR);
            };
            let target = (first_gt + (delta as usize - 1)).min(ZOOM_PRESETS.len() - 1);
            ZOOM_PRESETS[target]
        } else {
            let Some(last_lt) = ZOOM_PRESETS.iter().rposition(|&p| p < cur - EPS) else {
                return ZOOM_PRESETS[0];
            };
            let steps = delta.unsigned_abs() as usize - 1;
            let target = last_lt.saturating_sub(steps);
            ZOOM_PRESETS[target]
        }
    }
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

/// 块级公式自动编号策略（对标 Typora 1.14.9：`none` / `ams` / `all`）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MathAutoNumbering {
    /// 关闭自动编号（手动 `\tag{...}` 仍可用）。
    #[default]
    None,
    /// 仅 AMS 编号环境自动编号。
    Ams,
    /// 全部块级公式自动编号。
    All,
}

impl From<MathAutoNumbering> for pumice_core::MathAutoNumbering {
    fn from(value: MathAutoNumbering) -> Self {
        match value {
            MathAutoNumbering::None => Self::None,
            MathAutoNumbering::Ams => Self::Ams,
            MathAutoNumbering::All => Self::All,
        }
    }
}

impl From<pumice_core::MathAutoNumbering> for MathAutoNumbering {
    fn from(value: pumice_core::MathAutoNumbering) -> Self {
        match value {
            pumice_core::MathAutoNumbering::None => Self::None,
            pumice_core::MathAutoNumbering::Ams => Self::Ams,
            pumice_core::MathAutoNumbering::All => Self::All,
        }
    }
}

/// 默认缩进大小（严格对齐 Typora 1.14.9 `indentSize`）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum IndentSize {
    Auto,
    #[default]
    Spaces2,
    Spaces3,
    Spaces4,
    Spaces5,
    Tab,
}

impl From<IndentSize> for pumice_core::IndentSize {
    fn from(value: IndentSize) -> Self {
        match value {
            IndentSize::Auto => Self::Auto,
            IndentSize::Spaces2 => Self::Spaces2,
            IndentSize::Spaces3 => Self::Spaces3,
            IndentSize::Spaces4 => Self::Spaces4,
            IndentSize::Spaces5 => Self::Spaces5,
            IndentSize::Tab => Self::Tab,
        }
    }
}

impl From<pumice_core::IndentSize> for IndentSize {
    fn from(value: pumice_core::IndentSize) -> Self {
        match value {
            pumice_core::IndentSize::Auto => Self::Auto,
            pumice_core::IndentSize::Spaces2 => Self::Spaces2,
            pumice_core::IndentSize::Spaces3 => Self::Spaces3,
            pumice_core::IndentSize::Spaces4 => Self::Spaces4,
            pumice_core::IndentSize::Spaces5 => Self::Spaces5,
            pumice_core::IndentSize::Tab => Self::Tab,
        }
    }
}

/// 新文件的默认换行符（Windows 平台默认 CRLF，对齐 Typora 1.14.9）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DefaultLineEnding {
    Lf,
    #[default]
    Crlf,
}

impl DefaultLineEnding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }
}

impl From<DefaultLineEnding> for pumice_core::LineEnding {
    fn from(value: DefaultLineEnding) -> Self {
        match value {
            DefaultLineEnding::Lf => Self::Lf,
            DefaultLineEnding::Crlf => Self::Crlf,
        }
    }
}

/// 编辑器行为设置（完整复刻 Typora 1.14.9「编辑器」分组，不含拼写检查）。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct EditorSettings {
    pub indent_size: IndentSize,
    pub pretty_indent: bool,
    /// 自动配对括号和引号（默认开，对齐 Typora `no_pairing_match: false`）。
    #[serde(default = "default_true")]
    pub auto_pair_brackets: bool,
    /// 自动配对 Markdown 行内符号（默认关，关闭括号配对时自动失效）。
    pub auto_pair_markdown: bool,
    /// 开启 Emoji 自动补全（默认开，对齐 Typora `noEmojiAutoComplete: false`）。
    #[serde(default = "default_true")]
    pub enable_emoji_autocomplete: bool,
    /// 聚焦时显示简单块元素源码（如标题、链接/脚注定义；默认开，对齐 Typora `expandSimpleBlock`）。
    #[serde(default = "default_true")]
    pub expand_simple_block: bool,
    /// 当复制纯文本时复制 Markdown 源码（默认开，对齐 Typora `copyMarkdownByDefault`）。
    #[serde(default = "default_true")]
    pub copy_markdown_by_default: bool,
    /// 无选区时复制或剪切整行（默认关，对齐 Typora `lineWiseCopyCut`）。
    pub line_wise_copy_cut: bool,
    /// 新文件的默认换行符（默认 CRLF）。
    pub default_line_ending: DefaultLineEnding,
    /// 打字机模式（默认关，`F9` 切换）。
    pub typewriter_mode: bool,
    /// 专注模式（默认关，`F8` 切换）。
    pub focus_mode: bool,
    /// 在打字机模式下始终保证光标在屏幕中间（默认开，对齐 Typora `scrollWithCursor`）。
    #[serde(default = "default_true")]
    pub always_keep_caret_in_middle: bool,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            indent_size: IndentSize::Spaces2,
            pretty_indent: false,
            auto_pair_brackets: true,
            auto_pair_markdown: false,
            enable_emoji_autocomplete: true,
            expand_simple_block: true,
            copy_markdown_by_default: true,
            line_wise_copy_cut: false,
            default_line_ending: DefaultLineEnding::Crlf,
            typewriter_mode: false,
            focus_mode: false,
            always_keep_caret_in_middle: true,
        }
    }
}

impl EditorSettings {
    /// 转换为 core 缩进选项。
    pub fn indent_options(self) -> pumice_core::IndentOptions {
        pumice_core::IndentOptions {
            size: self.indent_size.into(),
            pretty: self.pretty_indent,
        }
    }

    /// 运行时有效的 Markdown 自动配对开关（关闭括号配对时自动失效）。
    pub const fn effective_auto_pair_markdown(self) -> bool {
        self.auto_pair_brackets && self.auto_pair_markdown
    }
}

/// Typora 风格的 Markdown 扩展语法与中文标点兼容偏好，保持字段级向后兼容。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MarkdownSettings {
    pub enable_highlight: bool,
    pub enable_superscript: bool,
    pub enable_subscript: bool,
    /// 行内公式开关（默认开启，对齐 Typora 1.14.9；已有显式 `false` 配置予以保留）。
    #[serde(default = "default_true")]
    pub enable_inline_math: bool,
    /// 块级公式自动编号模式（默认关闭，对齐 Typora 1.14.9）。
    #[serde(default)]
    pub auto_numbering_for_math: MathAutoNumbering,
    /// 启用 MathJax `physics` 宏包（默认关闭，对齐 Typora `allowPhysicsConflict`）。
    #[serde(default)]
    pub allow_physics_conflict: bool,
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
            enable_inline_math: true,
            auto_numbering_for_math: MathAutoNumbering::None,
            allow_physics_conflict: false,
            remap_cjk_punctuation: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum ImageMode {
    #[default]
    PerDocument,
    SameDirectory,
    AssetsFolder,
    Custom,
    Reference,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ImageSettings {
    pub mode: ImageMode,
    pub directory: String,
    pub allow_typora: bool,
    /// 对本地位置的图片应用上述保存规则（默认开启，对齐 Typora 1.14.9）。
    #[serde(default = "default_true")]
    pub apply_to_local: bool,
    /// 对网络位置的图片应用上述保存规则（默认关闭，对齐 Typora 1.14.9）。
    pub apply_to_web: bool,
    /// 优先使用相对路径（默认开启，对齐 Typora 1.14.9）。
    #[serde(default = "default_true")]
    pub prefer_relative_path: bool,
    /// 为相对路径添加 `./` 前缀（默认开启，对齐 Typora 1.14.9；依赖 `prefer_relative_path`）。
    #[serde(default = "default_true")]
    pub add_dot_slash: bool,
    /// 插入时自动转义图片 URL（默认关闭，对齐 Typora 1.14.9）。
    pub auto_escape_url: bool,
}

impl Default for ImageSettings {
    fn default() -> Self {
        Self {
            mode: ImageMode::PerDocument,
            directory: DEFAULT_IMAGE_DIRECTORY.into(),
            allow_typora: false,
            apply_to_local: true,
            apply_to_web: false,
            prefer_relative_path: true,
            add_dot_slash: true,
            auto_escape_url: false,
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
#[serde(default, from = "RawSettings")]
pub struct Settings {
    pub images: ImageSettings,
    pub recent: Vec<PathBuf>,
    pub appearance: Appearance,
    /// 遗留表格列宽设置（已改用内容自适应列宽，仅保留字段以兼容旧版 `settings.json` 反序列化）。
    pub table_widths: BTreeMap<String, Vec<f32>>,
    /// 左侧边栏视图、根目录、排序与过滤设置。
    pub sidebar: SidebarSettings,
    /// Markdown 扩展内联语法偏好设置。
    pub markdown: MarkdownSettings,
    /// 文件管理、启动行为、自动保存与窗口拖放设置。
    pub file: FileSettings,
    /// 外观扩展显示设置（字号、缩放、状态栏、阅读速度与编辑器工具栏）。
    #[serde(default)]
    pub display: AppearanceSettings,
    /// 编辑器行为设置（缩进、配对、补全、即时渲染、复制行为、换行符、打字机/专注模式）。
    #[serde(default)]
    pub editor: EditorSettings,
    /// 用户自定义快捷键差异覆盖表（仅保存与默认值不同的命令）。
    #[serde(default)]
    pub shortcuts: ShortcutSettings,
}

/// 兼容旧版 `settings.json` 的中间反序列化结构，用于无损迁移 `markdown.auto_pair_*` 到 `editor`。
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawSettings {
    images: ImageSettings,
    recent: Vec<PathBuf>,
    appearance: Appearance,
    table_widths: BTreeMap<String, Vec<f32>>,
    sidebar: SidebarSettings,
    markdown: RawMarkdownSettings,
    file: FileSettings,
    display: AppearanceSettings,
    editor: RawEditorSettings,
    shortcuts: ShortcutSettings,
}

#[derive(Deserialize)]
#[serde(default)]
struct RawMarkdownSettings {
    enable_highlight: bool,
    enable_superscript: bool,
    enable_subscript: bool,
    #[serde(default = "default_true")]
    enable_inline_math: bool,
    #[serde(default)]
    auto_numbering_for_math: MathAutoNumbering,
    #[serde(default)]
    allow_physics_conflict: bool,
    auto_pair_brackets: Option<bool>,
    auto_pair_markdown: Option<bool>,
    #[serde(default = "default_true")]
    remap_cjk_punctuation: bool,
}

impl Default for RawMarkdownSettings {
    fn default() -> Self {
        Self {
            enable_highlight: false,
            enable_superscript: false,
            enable_subscript: false,
            enable_inline_math: true,
            auto_numbering_for_math: MathAutoNumbering::None,
            allow_physics_conflict: false,
            auto_pair_brackets: None,
            auto_pair_markdown: None,
            remap_cjk_punctuation: true,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct RawEditorSettings {
    indent_size: IndentSize,
    pretty_indent: bool,
    auto_pair_brackets: Option<bool>,
    auto_pair_markdown: Option<bool>,
    #[serde(default = "default_true")]
    enable_emoji_autocomplete: bool,
    #[serde(default = "default_true")]
    expand_simple_block: bool,
    #[serde(default = "default_true")]
    copy_markdown_by_default: bool,
    line_wise_copy_cut: bool,
    default_line_ending: DefaultLineEnding,
    typewriter_mode: bool,
    focus_mode: bool,
    #[serde(default = "default_true")]
    always_keep_caret_in_middle: bool,
}

impl Default for RawEditorSettings {
    fn default() -> Self {
        Self {
            indent_size: IndentSize::Spaces2,
            pretty_indent: false,
            auto_pair_brackets: None,
            auto_pair_markdown: None,
            enable_emoji_autocomplete: true,
            expand_simple_block: true,
            copy_markdown_by_default: true,
            line_wise_copy_cut: false,
            default_line_ending: DefaultLineEnding::Crlf,
            typewriter_mode: false,
            focus_mode: false,
            always_keep_caret_in_middle: true,
        }
    }
}

impl From<RawSettings> for Settings {
    fn from(raw: RawSettings) -> Self {
        let editor = EditorSettings {
            indent_size: raw.editor.indent_size,
            pretty_indent: raw.editor.pretty_indent,
            auto_pair_brackets: raw
                .editor
                .auto_pair_brackets
                .or(raw.markdown.auto_pair_brackets)
                .unwrap_or(true),
            auto_pair_markdown: raw
                .editor
                .auto_pair_markdown
                .or(raw.markdown.auto_pair_markdown)
                .unwrap_or(false),
            enable_emoji_autocomplete: raw.editor.enable_emoji_autocomplete,
            expand_simple_block: raw.editor.expand_simple_block,
            copy_markdown_by_default: raw.editor.copy_markdown_by_default,
            line_wise_copy_cut: raw.editor.line_wise_copy_cut,
            default_line_ending: raw.editor.default_line_ending,
            typewriter_mode: raw.editor.typewriter_mode,
            focus_mode: raw.editor.focus_mode,
            always_keep_caret_in_middle: raw.editor.always_keep_caret_in_middle,
        };
        let markdown = MarkdownSettings {
            enable_highlight: raw.markdown.enable_highlight,
            enable_superscript: raw.markdown.enable_superscript,
            enable_subscript: raw.markdown.enable_subscript,
            enable_inline_math: raw.markdown.enable_inline_math,
            auto_numbering_for_math: raw.markdown.auto_numbering_for_math,
            allow_physics_conflict: raw.markdown.allow_physics_conflict,
            remap_cjk_punctuation: raw.markdown.remap_cjk_punctuation,
        };
        Self {
            images: raw.images,
            recent: raw.recent,
            appearance: raw.appearance,
            table_widths: raw.table_widths,
            sidebar: raw.sidebar,
            markdown,
            file: raw.file,
            display: raw.display,
            editor,
            shortcuts: raw.shortcuts,
        }
    }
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
        assert_eq!(legacy.display, AppearanceSettings::default());
        assert_eq!(legacy.editor, EditorSettings::default());
        assert_eq!(legacy.shortcuts, ShortcutSettings::default());
        assert!(!legacy.display.use_custom_font_size);
        assert_eq!(legacy.display.custom_font_size, DEFAULT_CUSTOM_FONT_SIZE);
        assert_eq!(legacy.display.zoom_factor, DEFAULT_ZOOM_FACTOR);
        assert!(!legacy.display.zoom_by_mouse);
        assert!(legacy.display.show_status_bar);
        assert_eq!(legacy.display.words_per_minute, DEFAULT_WORDS_PER_MINUTE);
        assert!(!legacy.display.show_toolbar);
        assert!(legacy.file.outline_collapsible);
        assert!(legacy.file.remember_recent);
        assert_eq!(legacy.file.effective_extension(), "md");
        assert_eq!(
            legacy.file.startup_action,
            StartupAction::RestoreLastFilesAndFolders
        );
        assert!(legacy.markdown.enable_inline_math);
        assert_eq!(
            legacy.markdown.auto_numbering_for_math,
            MathAutoNumbering::None
        );
        assert!(!legacy.markdown.allow_physics_conflict);
        assert!(legacy.editor.auto_pair_brackets);
        assert!(!legacy.editor.auto_pair_markdown);
        assert!(legacy.editor.enable_emoji_autocomplete);
        assert!(legacy.editor.expand_simple_block);
        assert!(legacy.editor.copy_markdown_by_default);
        assert!(!legacy.editor.line_wise_copy_cut);
        assert_eq!(legacy.editor.default_line_ending, DefaultLineEnding::Crlf);
        assert!(!legacy.editor.typewriter_mode);
        assert!(!legacy.editor.focus_mode);
        assert!(legacy.editor.always_keep_caret_in_middle);
        assert!(legacy.markdown.remap_cjk_punctuation);
        assert!(legacy.recent.is_empty());
        assert!(legacy.table_widths.is_empty());

        // 仅含旧版 markdown 字段的 settings.json 反序列化时，缺省 enable_inline_math 迁移为 true，
        // 显式写入 false 则予以保留，新字段回退到默认值。
        let partial_md: Settings = serde_json::from_str(
            r#"{"markdown":{"enable_highlight":true}}"#,
        )
        .unwrap();
        assert!(partial_md.markdown.enable_highlight);
        assert!(partial_md.markdown.enable_inline_math);
        assert_eq!(
            partial_md.markdown.auto_numbering_for_math,
            MathAutoNumbering::None
        );
        assert!(!partial_md.markdown.allow_physics_conflict);
        assert!(partial_md.editor.auto_pair_brackets);
        assert!(!partial_md.editor.auto_pair_markdown);
        assert!(partial_md.markdown.remap_cjk_punctuation);

        // 旧版 markdown.auto_pair_* 在无 editor 节时必须无损迁移至 settings.editor。
        let migrated: Settings = serde_json::from_str(
            r#"{"markdown":{"auto_pair_brackets":false,"auto_pair_markdown":true}}"#,
        )
        .unwrap();
        assert!(!migrated.editor.auto_pair_brackets);
        assert!(migrated.editor.auto_pair_markdown);
        assert!(!migrated.editor.effective_auto_pair_markdown());
        assert!(migrated.editor.enable_emoji_autocomplete);
        assert_eq!(migrated.editor.default_line_ending, DefaultLineEnding::Crlf);

        // 新版 editor 节显式字段优先于旧版 markdown 残留字段。
        let editor_wins: Settings = serde_json::from_str(
            r#"{"markdown":{"auto_pair_brackets":false,"auto_pair_markdown":true},"editor":{"auto_pair_brackets":true,"auto_pair_markdown":false}}"#,
        )
        .unwrap();
        assert!(editor_wins.editor.auto_pair_brackets);
        assert!(!editor_wins.editor.auto_pair_markdown);

        let explicit_off: Settings = serde_json::from_str(
            r#"{"markdown":{"enable_inline_math":false,"auto_numbering_for_math":"all","allow_physics_conflict":true}}"#,
        )
        .unwrap();
        assert!(!explicit_off.markdown.enable_inline_math);
        assert_eq!(
            explicit_off.markdown.auto_numbering_for_math,
            MathAutoNumbering::All
        );
        assert!(explicit_off.markdown.allow_physics_conflict);
        // 仅含旧版 images 字段的 settings.json 反序列化时，新字段应回退到对齐 Typora 的默认值。
        let partial_img: Settings = serde_json::from_str(
            r#"{"images":{"mode":"Custom","directory":"./img","allow_typora":true}}"#,
        )
        .unwrap();
        assert_eq!(partial_img.images.mode, ImageMode::Custom);
        assert_eq!(partial_img.images.directory, "./img");
        assert!(partial_img.images.allow_typora);
        assert!(partial_img.images.apply_to_local);
        assert!(!partial_img.images.apply_to_web);
        assert!(partial_img.images.prefer_relative_path);
        assert!(partial_img.images.add_dot_slash);
        assert!(!partial_img.images.auto_escape_url);
    }

    #[test]
    fn settings_round_trips_full_payload() {
        let mut original = Settings {
            images: ImageSettings {
                mode: ImageMode::AssetsFolder,
                directory: "./assets/${filename}".into(),
                allow_typora: true,
                apply_to_local: false,
                apply_to_web: true,
                prefer_relative_path: false,
                add_dot_slash: false,
                auto_escape_url: true,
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
                auto_numbering_for_math: MathAutoNumbering::Ams,
                allow_physics_conflict: true,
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
            display: AppearanceSettings {
                use_custom_font_size: true,
                custom_font_size: 18,
                zoom_factor: 1.25,
                zoom_by_mouse: true,
                show_status_bar: false,
                words_per_minute: 240,
                show_toolbar: true,
            },
            editor: EditorSettings {
                indent_size: IndentSize::Spaces4,
                pretty_indent: true,
                auto_pair_brackets: false,
                auto_pair_markdown: true,
                enable_emoji_autocomplete: false,
                expand_simple_block: false,
                copy_markdown_by_default: false,
                line_wise_copy_cut: true,
                default_line_ending: DefaultLineEnding::Lf,
                typewriter_mode: true,
                focus_mode: true,
                always_keep_caret_in_middle: false,
            },
            shortcuts: ShortcutSettings {
                overrides: BTreeMap::from([
                    ("format.bold".into(), vec![]),
                    ("file.save".into(), vec!["ctrl-alt-s".into()]),
                ]),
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
        assert_eq!(restored.display, original.display);
        assert_eq!(restored.editor, original.editor);
        assert_eq!(restored.shortcuts, original.shortcuts);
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

    #[test]
    fn appearance_settings_defaults_clamp_and_step_zoom() {
        // 部分字段反序列化时，缺失字段应回退到准确默认值。
        let partial: Settings =
            serde_json::from_str(r#"{"display":{"use_custom_font_size":true}}"#).unwrap();
        assert!(partial.display.use_custom_font_size);
        assert_eq!(partial.display.custom_font_size, 14);
        assert_eq!(partial.display.zoom_factor, 1.0);
        assert!(!partial.display.zoom_by_mouse);
        assert!(partial.display.show_status_bar);
        assert_eq!(partial.display.words_per_minute, 382);
        assert!(!partial.display.show_toolbar);

        // 越界值应被有效裁剪，非有限缩放值回退 1.0。
        let clamped = AppearanceSettings {
            use_custom_font_size: true,
            custom_font_size: 3,
            zoom_factor: f32::NAN,
            zoom_by_mouse: false,
            show_status_bar: true,
            words_per_minute: 0,
            show_toolbar: false,
        };
        assert_eq!(clamped.effective_custom_font_size(), 9);
        assert_eq!(clamped.effective_base_font_px(), 9.0);
        assert_eq!(clamped.effective_zoom_factor(), 1.0);
        assert_eq!(clamped.zoom_percent(), 100);
        assert_eq!(clamped.effective_words_per_minute(), 1);

        let high = AppearanceSettings {
            use_custom_font_size: true,
            custom_font_size: 99,
            zoom_factor: 5.0,
            words_per_minute: 5000,
            ..Default::default()
        };
        assert_eq!(high.effective_custom_font_size(), 24);
        assert_eq!(high.effective_base_font_px(), 24.0);
        assert_eq!(high.effective_zoom_factor(), 2.0);
        assert_eq!(high.zoom_percent(), 200);
        assert_eq!(high.effective_words_per_minute(), 999);

        let auto_font = AppearanceSettings {
            use_custom_font_size: false,
            custom_font_size: 12,
            ..Default::default()
        };
        assert_eq!(auto_font.effective_base_font_px(), 16.0);

        // 缩放档位步进测试。
        let mut s = AppearanceSettings::default();
        assert_eq!(s.step_zoom(0), 1.0);
        assert_eq!(s.step_zoom(1), 1.1);
        assert_eq!(s.step_zoom(2), 1.25);
        assert_eq!(s.step_zoom(-1), 0.9);
        assert_eq!(s.step_zoom(-2), 0.8);

        // 位于两档之间的自定义倍率，放大/缩小应吸附到相邻档位。
        s.zoom_factor = 1.05;
        assert_eq!(s.step_zoom(1), 1.1);
        assert_eq!(s.step_zoom(-1), 1.0);

        // 边界不越界。
        s.zoom_factor = 2.0;
        assert_eq!(s.step_zoom(1), 2.0);
        s.zoom_factor = 0.5;
        assert_eq!(s.step_zoom(-1), 0.5);
    }
}
