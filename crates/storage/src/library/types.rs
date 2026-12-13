//! 文件库、目录条目与跨文件检索的基础类型及阈值常量。

use std::{ops::Range, path::PathBuf, time::SystemTime};

/// 默认支持的文件扩展名（与 Typora 1.14.9 一致）。
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "md",
    "markdown",
    "mmd",
    "mdown",
    "mkd",
    "mdwn",
    "mdtxt",
    "mdtext",
    "txt",
    "text",
    "rmd",
    "rmarkdown",
];

/// 文件库视图触发性能保护提示的文件数上限。
pub const LIBRARY_OVERSIZE_LIMIT: usize = 500;
/// 允许直接在编辑器内打开的非默认扩展名纯文本文件体积上限（2 MiB）。
pub(super) const MAX_EDITABLE_BYTES: u64 = 2 * 1024 * 1024;
/// 最近文件夹保留数量上限。
pub const MAX_RECENT_FOLDERS: usize = 10;

/// 文件夹列表条目元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub path: PathBuf,
    /// 相对根目录的文件夹路径；根目录直属文件为 `""`。
    pub rel_dir: String,
    pub name: String,
    /// 不含扩展名的文件名主体（用于弱化扩展名渲染与 F2 默认全选）。
    pub stem: String,
    /// 含前导 `.` 的扩展名（例如 `.md`），目录或无扩展名为 `""`。
    pub ext: String,
    pub is_dir: bool,
    pub editable: bool,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
}

/// 文件库卡片条目（文件元数据 + 净化摘要）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryItem {
    pub entry: FileEntry,
    pub summary: String,
}

/// 文件库扫描结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryScanResult {
    Items(Vec<LibraryItem>),
    Oversize { limit: usize },
}

/// 移动条目遇到重名目标时的处理策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveConflict {
    KeepBoth,
    Replace,
    Abort,
}

/// 跨文件全文搜索选项。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
}

/// 跨文件搜索的单行命中记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    /// 1-based 行号。
    pub line_number: usize,
    /// 源文内 UTF-8 字节偏移（不含 BOM，可直接用于跳转）。
    pub byte_offset: usize,
    /// 裁剪后的展示行文本。
    pub line_text: String,
    /// 在 `line_text` 中的高亮 UTF-8 字节区间。
    pub highlight: Range<usize>,
}

/// 按文件归组的搜索结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSearchGroup {
    pub path: PathBuf,
    pub rel_path: String,
    pub name: String,
    pub stem: String,
    pub ext: String,
    pub hits: Vec<SearchHit>,
}
