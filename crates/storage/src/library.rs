use std::{
    cmp::Ordering,
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Read,
    ops::Range,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        mpsc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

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
const MAX_EDITABLE_BYTES: u64 = 2 * 1024 * 1024;
/// 跨文件全文搜索扫描文件数上限。
const SEARCH_MAX_FILES: usize = 2000;
/// 跨文件全文搜索单文件命中条数上限。
const SEARCH_MAX_HITS_PER_FILE: usize = 50;
/// 跨文件全文搜索全局命中条数上限。
const SEARCH_MAX_TOTAL_HITS: usize = 1000;
/// 最近文件夹保留数量上限。
pub const MAX_RECENT_FOLDERS: usize = 10;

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
    /// 源文内 UTF-8 字节偏移（不含 BOM，可直接用于 `Workspace::jump`）。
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

/// 编译后的文件过滤器。
#[derive(Clone, Debug)]
pub struct FileFilter {
    mode: CompiledMode,
    show_hidden: bool,
    include_path: GlobSet,
    include_name: GlobSet,
    exclude_path: GlobSet,
    exclude_name: GlobSet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompiledMode {
    Supported,
    Custom,
    All,
}

impl FileFilter {
    /// 编译文件树过滤器。
    pub fn compile_tree(settings: &SidebarSettings) -> Result<Self> {
        match settings.tree_filter_mode {
            TreeFilterMode::Supported => Ok(Self::supported(settings.show_hidden_files)),
            TreeFilterMode::All => Ok(Self::all(settings.show_hidden_files)),
            TreeFilterMode::Custom => {
                Self::custom(settings.show_hidden_files, &settings.tree_filter_patterns)
            }
        }
    }

    /// 编译文件库过滤器。
    pub fn compile_library(settings: &SidebarSettings) -> Result<Self> {
        match settings.library_filter_mode {
            LibraryFilterMode::Supported => Ok(Self::supported(settings.show_hidden_files)),
            LibraryFilterMode::Custom => {
                Self::custom(settings.show_hidden_files, &settings.library_filter_patterns)
            }
        }
    }

    fn supported(show_hidden: bool) -> Self {
        Self {
            mode: CompiledMode::Supported,
            show_hidden,
            include_path: GlobSet::empty(),
            include_name: GlobSet::empty(),
            exclude_path: GlobSet::empty(),
            exclude_name: GlobSet::empty(),
        }
    }

    fn all(show_hidden: bool) -> Self {
        Self {
            mode: CompiledMode::All,
            show_hidden,
            include_path: GlobSet::empty(),
            include_name: GlobSet::empty(),
            exclude_path: GlobSet::empty(),
            exclude_name: GlobSet::empty(),
        }
    }

    fn custom(show_hidden: bool, patterns: &[String]) -> Result<Self> {
        let mut inc_path = GlobSetBuilder::new();
        let mut inc_name = GlobSetBuilder::new();
        let mut exc_path = GlobSetBuilder::new();
        let mut exc_name = GlobSetBuilder::new();

        for raw in patterns {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix('!') {
                let pat = rest.trim();
                if pat.is_empty() {
                    bail!("排除规则 \"!\" 后不能为空");
                }
                let glob = build_glob(pat)?;
                if pat.contains('/') || pat.contains('\\') {
                    exc_path.add(glob);
                } else {
                    exc_name.add(glob.clone());
                    exc_path.add(glob);
                }
            } else {
                let glob = build_glob(trimmed)?;
                if trimmed.contains('/') || trimmed.contains('\\') {
                    inc_path.add(glob);
                } else {
                    inc_name.add(glob.clone());
                    inc_path.add(glob);
                }
            }
        }

        Ok(Self {
            mode: CompiledMode::Custom,
            show_hidden,
            include_path: inc_path.build()?,
            include_name: inc_name.build()?,
            exclude_path: exc_path.build()?,
            exclude_name: exc_name.build()?,
        })
    }

    /// 判断目录是否允许展示或递归进入。
    pub fn allows_dir(&self, rel_path: &str, name: &str, hidden: bool) -> bool {
        if !self.show_hidden && hidden {
            return false;
        }
        if self.mode == CompiledMode::Custom && self.is_excluded(rel_path, name) {
            return false;
        }
        true
    }

    /// 判断文件是否符合过滤规则。
    pub fn allows_file(&self, rel_path: &str, name: &str, path: &Path, hidden: bool) -> bool {
        if !self.show_hidden && hidden {
            return false;
        }
        match self.mode {
            CompiledMode::Supported => is_supported_extension(path),
            CompiledMode::All => true,
            CompiledMode::Custom => {
                if self.is_excluded(rel_path, name) {
                    return false;
                }
                is_supported_extension(path)
                    || self.include_name.is_match(name)
                    || self.include_path.is_match(rel_path)
            }
        }
    }

    fn is_excluded(&self, rel_path: &str, name: &str) -> bool {
        self.exclude_name.is_match(name) || self.exclude_path.is_match(rel_path)
    }
}

fn build_glob(pattern: &str) -> Result<Glob> {
    let normalized = pattern.replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    GlobBuilder::new(normalized)
        .case_insensitive(cfg!(windows))
        .build()
        .with_context(|| format!("无效的 glob 规则：{pattern}"))
}

/// 校验设置页输入的自定义 glob 规则列表，不合法时返回明确中文错误。
pub fn validate_glob_patterns(patterns: &[String]) -> Result<()> {
    for raw in patterns {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let pat = trimmed.strip_prefix('!').map(str::trim).unwrap_or(trimmed);
        if pat.is_empty() {
            bail!("排除规则 \"!\" 后不能为空");
        }
        build_glob(pat)?;
    }
    Ok(())
}

/// 判断文件扩展名是否属于默认支持的 Markdown / 纯文本格式。
pub fn is_supported_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|supported| ext.eq_ignore_ascii_case(supported))
        })
}

/// 判断条目是否为隐藏文件或隐藏目录。
pub fn is_hidden(path: &Path, metadata: Option<&fs::Metadata>) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && name.starts_with('.')
        && name != "."
        && name != ".."
    {
        return true;
    }
    #[cfg(windows)]
    if let Some(meta) = metadata {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
            return true;
        }
    }
    let _ = metadata;
    false
}

/// 判断文件是否可在编辑器内直接打开编辑。
///
/// 支持扩展名直接返回 `true`；其余文件需满足大小 ≤ 2 MiB、前 8 KiB 无 NUL 字节且全量为有效 UTF-8。
pub fn is_editable_text(path: &Path) -> bool {
    if is_supported_extension(path) {
        return true;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > MAX_EDITABLE_BYTES {
        return false;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    if file.read_to_end(&mut bytes).is_err() {
        return false;
    }
    let head = &bytes[..bytes.len().min(8192)];
    if head.contains(&0) {
        return false;
    }
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    std::str::from_utf8(text).is_ok()
}

/// 将文件名拆分为主体与弱化扩展名（含 `.`）。
pub fn split_name_parts(name: &str, is_dir: bool) -> (String, String) {
    if is_dir {
        return (name.to_owned(), String::new());
    }
    if let Some(dot) = name.rfind('.')
        && dot > 0
        && dot + 1 < name.len()
    {
        return (name[..dot].to_owned(), name[dot..].to_owned());
    }
    (name.to_owned(), String::new())
}

/// 自然排序比较：ASCII 不区分大小写，连续数字按数值大小比较（避免 `10` 排在 `2` 前面）。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = 0;
    let mut ib = 0;
    let ba = a.as_bytes();
    let bb = b.as_bytes();

    while ia < ba.len() && ib < bb.len() {
        if ba[ia].is_ascii_digit() && bb[ib].is_ascii_digit() {
            let start_a = ia;
            while ia < ba.len() && ba[ia].is_ascii_digit() {
                ia += 1;
            }
            let start_b = ib;
            while ib < bb.len() && bb[ib].is_ascii_digit() {
                ib += 1;
            }
            let digits_a = &a[start_a..ia];
            let digits_b = &b[start_b..ib];
            let trimmed_a = digits_a.trim_start_matches('0');
            let trimmed_b = digits_b.trim_start_matches('0');
            let ord = trimmed_a
                .len()
                .cmp(&trimmed_b.len())
                .then_with(|| trimmed_a.cmp(trimmed_b))
                // 数值相等时比较前导零长度（更多位数略靠后，保证全序确定性）。
                .then_with(|| digits_a.len().cmp(&digits_b.len()));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ca = a[ia..].chars().next().unwrap();
            let cb = b[ib..].chars().next().unwrap();
            let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            ia += ca.len_utf8();
            ib += cb.len_utf8();
        }
    }

    ba.len().cmp(&bb.len()).then_with(|| a.cmp(b))
}

fn compare_entry_core(a: &FileEntry, b: &FileEntry, sort_by: SortBy, sort_order: SortOrder) -> Ordering {
    let base = match sort_by {
        SortBy::Natural => natural_cmp(&a.name, &b.name),
        SortBy::Name => a
            .name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name)),
        SortBy::Modified => cmp_opt_time(a.modified, b.modified)
            .then_with(|| natural_cmp(&a.name, &b.name)),
        SortBy::Created => cmp_opt_time(a.created, b.created)
            .then_with(|| natural_cmp(&a.name, &b.name)),
    };
    let ordered = match sort_order {
        SortOrder::Asc => base,
        SortOrder::Desc => base.reverse(),
    };
    ordered.then_with(|| a.path.cmp(&b.path))
}

fn cmp_opt_time(a: Option<SystemTime>, b: Option<SystemTime>) -> Ordering {
    match (a, b) {
        (Some(ta), Some(tb)) => ta.cmp(&tb),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

/// 按给定模式与分组选项对树或库条目排序。
pub fn sort_entries(
    entries: &mut [FileEntry],
    sort_by: SortBy,
    sort_order: SortOrder,
    group_by_folder: bool,
) {
    entries.sort_by(|a, b| {
        if group_by_folder {
            let dir_ord = (!a.is_dir)
                .cmp(&!b.is_dir)
                .then_with(|| natural_cmp(&a.rel_dir, &b.rel_dir));
            if dir_ord != Ordering::Equal {
                return dir_ord;
            }
        }
        compare_entry_core(a, b, sort_by, sort_order)
    });
}

fn relative_slash(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

fn relative_dir_slash(root: &Path, path: &Path) -> String {
    let Some(parent) = path.parent() else {
        return String::new();
    };
    if parent == root {
        return String::new();
    }
    relative_slash(root, parent)
}

fn build_file_entry(
    root: &Path,
    path: PathBuf,
    is_dir: bool,
    metadata: Option<&fs::Metadata>,
) -> FileEntry {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = split_name_parts(&name, is_dir);
    let editable = !is_dir && is_editable_text(&path);
    let rel_dir = relative_dir_slash(root, &path);
    let modified = metadata.and_then(|m| m.modified().ok());
    let created = metadata.and_then(|m| m.created().ok());
    FileEntry {
        path,
        rel_dir,
        name,
        stem,
        ext,
        is_dir,
        editable,
        modified,
        created,
    }
}

/// 列出单个目录的直接子项（用于文件树按需展开）。
pub fn list_folder(
    dir: &Path,
    root: &Path,
    filter: &FileFilter,
    sort_by: SortBy,
    sort_order: SortOrder,
    group_by_folder: bool,
) -> Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(dir).with_context(|| format!("无法读取目录 {}", dir.display()))? {
        let item = item?;
        let file_type = item.file_type()?;
        let path = item.path();
        let meta = item.metadata().ok();
        let is_dir = file_type.is_dir() || (file_type.is_symlink() && meta.as_ref().is_some_and(|m| m.is_dir()));
        let is_file = file_type.is_file() || (file_type.is_symlink() && meta.as_ref().is_some_and(|m| m.is_file()));
        if !is_dir && !is_file {
            continue;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        let rel_path = relative_slash(root, &path);
        let hidden = is_hidden(&path, meta.as_ref());
        if is_dir {
            if !filter.allows_dir(&rel_path, &name, hidden) {
                continue;
            }
        } else if !filter.allows_file(&rel_path, &name, &path, hidden) {
            continue;
        }
        entries.push(build_file_entry(root, path, is_dir, meta.as_ref()));
    }
    sort_entries(&mut entries, sort_by, sort_order, group_by_folder);
    Ok(entries)
}

fn should_skip_special_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case("node_modules") || name.eq_ignore_ascii_case(".asar")
}

/// 递归扫描文件库（带摘要提取与 `max_count` 超量保护）。
pub fn scan_library(
    root: &Path,
    filter: &FileFilter,
    sort_by: SortBy,
    sort_order: SortOrder,
    group_by_folder: bool,
    max_count: usize,
) -> Result<LibraryScanResult> {
    let mut stack = vec![root.to_path_buf()];
    let mut visited = HashSet::new();
    let mut items = Vec::new();

    while let Some(dir) = stack.pop() {
        if let Ok(canon) = fs::canonicalize(&dir)
            && !visited.insert(canon)
        {
            continue;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read_dir.flatten() {
            let Ok(file_type) = item.file_type() else {
                continue;
            };
            let path = item.path();
            let meta = item.metadata().ok();
            let name = item.file_name().to_string_lossy().into_owned();
            let rel_path = relative_slash(root, &path);
            let hidden = is_hidden(&path, meta.as_ref());

            if file_type.is_dir() {
                if should_skip_special_dir(&name) || !filter.allows_dir(&rel_path, &name, hidden) {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                if !filter.allows_file(&rel_path, &name, &path, hidden) {
                    continue;
                }
                if items.len() >= max_count {
                    return Ok(LibraryScanResult::Oversize { limit: max_count });
                }
                let entry = build_file_entry(root, path, false, meta.as_ref());
                let summary = if entry.editable {
                    extract_summary(&entry.path, &entry.stem)
                } else {
                    String::new()
                };
                items.push(LibraryItem { entry, summary });
            }
        }
    }

    items.sort_by(|a, b| {
        if group_by_folder {
            let dir_ord = natural_cmp(&a.entry.rel_dir, &b.entry.rel_dir);
            if dir_ord != Ordering::Equal {
                return dir_ord;
            }
        }
        compare_entry_core(&a.entry, &b.entry, sort_by, sort_order)
    });
    Ok(LibraryScanResult::Items(items))
}

/// 从文件头部提取最多 2 行净化正文摘要（只读前 2 KiB，跳过 YAML front matter 与冗余标题）。
pub fn extract_summary(path: &Path, title: &str) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let mut buf = vec![0u8; 2048];
    let Ok(n) = file.read(&mut buf) else {
        return String::new();
    };
    buf.truncate(n);
    let raw = match std::str::from_utf8(&buf) {
        Ok(s) => s,
        Err(err) => {
            let valid = err.valid_up_to();
            std::str::from_utf8(&buf[..valid]).unwrap_or("")
        }
    };
    extract_summary_from_text(raw, title)
}

/// 从给定文本提取净化摘要（纯函数，便于单元测试）。
pub fn extract_summary_from_text(raw: &str, title: &str) -> String {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let body = strip_front_matter(text);
    let mut parts = Vec::new();
    let mut total_chars = 0usize;
    let mut skipped_title = false;
    let mut in_fence = false;

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence && trimmed.is_empty() {
            continue;
        }
        let cleaned = clean_summary_line(trimmed);
        if cleaned.is_empty() {
            continue;
        }
        if !skipped_title && parts.is_empty() {
            skipped_title = true;
            if cleaned.eq_ignore_ascii_case(title.trim()) {
                continue;
            }
        }
        total_chars += cleaned.chars().count();
        parts.push(cleaned);
        if total_chars >= 180 || parts.len() >= 4 {
            break;
        }
    }

    parts.join(" ")
}

fn strip_front_matter(text: &str) -> &str {
    let Some(rest) = text
        .strip_prefix("---\r\n")
        .or_else(|| text.strip_prefix("---\n"))
    else {
        return text;
    };
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\r', '\n']);
        offset += line.len();
        if stripped == "---" || stripped == "..." {
            return &rest[offset..];
        }
    }
    text
}

fn clean_summary_line(line: &str) -> String {
    let mut s = line.trim();
    if s.is_empty() {
        return String::new();
    }
    // 跳过 Setext 标题下划线和水平分隔线。
    if s.len() >= 3 && (s.chars().all(|c| c == '-' || c == ' ') || s.chars().all(|c| c == '=' || c == ' ') || s.chars().all(|c| c == '*' || c == ' ')) {
        return String::new();
    }
    // 去掉标题 `#`、引用 `>` 与常见列表前缀。
    loop {
        let before = s;
        s = s.trim_start_matches(['#', '>']).trim_start();
        if let Some(rest) = s
            .strip_prefix("- [ ] ")
            .or_else(|| s.strip_prefix("- [x] "))
            .or_else(|| s.strip_prefix("- [X] "))
            .or_else(|| s.strip_prefix("* [ ] "))
            .or_else(|| s.strip_prefix("* [x] "))
            .or_else(|| s.strip_prefix("* [X] "))
            .or_else(|| s.strip_prefix("- "))
            .or_else(|| s.strip_prefix("* "))
            .or_else(|| s.strip_prefix("+ "))
        {
            s = rest.trim_start();
        } else if let Some(dot) = s.find(". ")
            && dot > 0
            && dot <= 4
            && s[..dot].bytes().all(|b| b.is_ascii_digit())
        {
            s = s[dot + 2..].trim_start();
        }
        if s == before {
            break;
        }
    }

    // 去掉 Markdown 图片 `![alt](url)` 并展开链接 `[text](url)` -> `text`。
    let s = strip_markdown_links(s);
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if matches!(ch, '*' | '_' | '`' | '~' | '=') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_owned()
}

fn strip_markdown_links(mut input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    while let Some(idx) = input.find('[') {
        let is_image = idx > 0 && input.as_bytes()[idx - 1] == b'!';
        let prefix_end = if is_image { idx - 1 } else { idx };
        out.push_str(&input[..prefix_end]);
        let after_bracket = &input[idx + 1..];
        if let Some(close_bracket) = after_bracket.find(']') {
            let label = &after_bracket[..close_bracket];
            let after_close = &after_bracket[close_bracket + 1..];
            if let Some(rest) = after_close.strip_prefix('(')
                && let Some(close_paren) = rest.find(')')
            {
                if !is_image {
                    out.push_str(label);
                }
                input = &rest[close_paren + 1..];
                continue;
            }
        }
        if is_image {
            out.push('!');
        }
        out.push('[');
        input = after_bracket;
    }
    out.push_str(input);
    out
}

/// 将文件时间戳格式化为自然中文相对时间（如「刚刚」「5 分钟前」「昨天」「12/01」）。
pub fn format_relative_time(time: SystemTime, now: SystemTime) -> String {
    let Ok(delta) = now.duration_since(time) else {
        return "刚刚".to_owned();
    };
    let secs = delta.as_secs();
    if secs < 60 {
        return "刚刚".to_owned();
    }
    if secs < 3600 {
        return format!("{} 分钟前", secs / 60);
    }
    if secs < 86_400 {
        return format!("{} 小时前", secs / 3600);
    }
    if secs < 172_800 {
        return "昨天".to_owned();
    }
    if secs < 7 * 86_400 {
        return format!("{} 天前", secs / 86_400);
    }
    let (y, m, d) = utc_date_from_system_time(time);
    let (ny, _, _) = utc_date_from_system_time(now);
    if y == ny {
        format!("{m:02}/{d:02}")
    } else {
        format!("{y}/{m:02}/{d:02}")
    }
}

fn utc_date_from_system_time(time: SystemTime) -> (i64, u32, u32) {
    // 加上本地大致偏移 +8h 的常见偏移仅作日期展示，或按 Unix 秒转公历日期。
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    civil_from_days(days)
}

/// Howard Hinnant 公历日期转换算法（自 1970-01-01 起的天数 -> `(年, 月, 日)`）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

/// 校验单个文件或文件夹名称是否合法（不含路径分隔符与 Windows 禁用字符）。
pub fn validate_entry_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        bail!("名称不能为空或为 \".\" / \"..\"");
    }
    if trimmed.ends_with(['.', ' ']) {
        bail!("名称不能以空格或句点结尾");
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())
    {
        bail!("名称包含不支持的字符：\\ / : * ? \" < > |");
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        bail!("名称使用了系统保留字：{trimmed}");
    }
    Ok(trimmed.to_owned())
}

/// 在指定目录下创建新文件；若无扩展名默认补充 `.md`。
pub fn create_file(dir: &Path, name: &str) -> Result<PathBuf> {
    let mut valid = validate_entry_name(name)?;
    if !valid.contains('.') {
        valid.push_str(".md");
    }
    let target = dir.join(&valid);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .with_context(|| format!("无法创建文件 {}", target.display()))?;
    Ok(target)
}

/// 在指定目录下创建新文件夹。
pub fn create_folder(dir: &Path, name: &str) -> Result<PathBuf> {
    let valid = validate_entry_name(name)?;
    let target = dir.join(&valid);
    if target.exists() {
        bail!("目标路径已存在同名项目：{}", target.display());
    }
    fs::create_dir(&target).with_context(|| format!("无法创建文件夹 {}", target.display()))?;
    Ok(target)
}

/// 同目录重命名文件或文件夹；在 Windows 上处理仅大小写变化的重命名。
pub fn rename_entry(from: &Path, new_name: &str) -> Result<PathBuf> {
    let valid = validate_entry_name(new_name)?;
    let parent = from.parent().context("找不到目标父目录")?;
    let to = parent.join(&valid);
    if from == to {
        return Ok(to);
    }
    let case_only = from
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|old| old.eq_ignore_ascii_case(&valid));
    if case_only {
        let mut temp = parent.join(format!(".pumice-rename-{valid}"));
        let mut idx = 0usize;
        while temp.exists() {
            idx += 1;
            temp = parent.join(format!(".pumice-rename-{idx}-{valid}"));
        }
        fs::rename(from, &temp).with_context(|| format!("重命名失败：{}", from.display()))?;
        if let Err(err) = fs::rename(&temp, &to) {
            let _ = fs::rename(&temp, from);
            return Err(err).with_context(|| format!("重命名失败：{}", to.display()));
        }
        return Ok(to);
    }
    if to.exists() {
        bail!("目标路径已存在同名项目：{}", to.display());
    }
    fs::rename(from, &to).with_context(|| format!("重命名失败：{}", from.display()))?;
    Ok(to)
}

/// 创建同目录文件副本，按 `name (copy).ext` / `name (copy 2).ext` 命名。
pub fn duplicate_file(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("找不到父目录")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("无效文件名")?;
    let (stem, ext) = split_name_parts(name, false);
    let mut candidate = parent.join(format!("{stem} (copy){ext}"));
    let mut n = 2usize;
    while candidate.exists() {
        candidate = parent.join(format!("{stem} (copy {n}){ext}"));
        n += 1;
    }
    fs::copy(path, &candidate).with_context(|| format!("创建副本失败：{}", path.display()))?;
    Ok(candidate)
}

fn next_keep_both_path(target_dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    let (stem, ext) = split_name_parts(name, is_dir);
    let mut candidate = target_dir.join(format!("{stem} (copy){ext}"));
    let mut n = 2usize;
    while candidate.exists() {
        candidate = target_dir.join(format!("{stem} (copy {n}){ext}"));
        n += 1;
    }
    candidate
}

/// 将文件或文件夹移动至目标目录；禁止移动到自身或子目录中。
pub fn move_entry(from: &Path, target_dir: &Path, conflict: MoveConflict) -> Result<Option<PathBuf>> {
    if !target_dir.is_dir() {
        bail!("目标位置不是文件夹：{}", target_dir.display());
    }
    if from.parent() == Some(target_dir) {
        return Ok(Some(from.to_path_buf()));
    }
    let canon_from = fs::canonicalize(from).unwrap_or_else(|_| from.to_path_buf());
    let canon_target = fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
    if from.is_dir() && (canon_target == canon_from || canon_target.starts_with(&canon_from)) {
        bail!("不能将文件夹移动到自身或其子目录中");
    }

    let name = from
        .file_name()
        .and_then(|n| n.to_str())
        .context("无效的文件名")?;
    let mut dest = target_dir.join(name);
    if dest.exists() {
        match conflict {
            MoveConflict::Abort => return Ok(None),
            MoveConflict::KeepBoth => {
                dest = next_keep_both_path(target_dir, name, from.is_dir());
            }
            MoveConflict::Replace => {
                trash::delete(&dest).with_context(|| format!("无法替换已有项目：{}", dest.display()))?;
            }
        }
    }
    fs::rename(from, &dest).with_context(|| format!("移动失败：{}", from.display()))?;
    Ok(Some(dest))
}

/// 将文件或文件夹移入系统回收站。
pub fn trash_entry(path: &Path) -> Result<()> {
    trash::delete(path).with_context(|| format!("无法将 {} 移至回收站", path.display()))
}

/// 在 Windows 资源管理器中定位并选中指定文件或目录。
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .with_context(|| format!("无法打开资源管理器定位 {}", path.display()))?;
    Ok(())
}

/// 使用系统默认关联程序打开不可编辑的外部文件（图片、PDF、二进制等）。
pub fn open_with_default_app(path: &Path) -> Result<()> {
    Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .with_context(|| format!("无法使用默认程序打开 {}", path.display()))?;
    Ok(())
}

/// 跨文件全文搜索（支持区分大小写、全字匹配与正则表达式，以及原子取消标记）。
pub fn search_folder(
    root: &Path,
    query: &str,
    options: &SearchOptions,
    filter: &FileFilter,
    cancel: &AtomicBool,
) -> Result<Vec<FileSearchGroup>> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let base = if options.use_regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    let pattern = if options.whole_word {
        format!(r"\b(?:{base})\b")
    } else {
        base
    };
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .context("无效的正则表达式")?;

    let mut stack = vec![root.to_path_buf()];
    let mut visited = HashSet::new();
    let mut files = Vec::new();

    while let Some(dir) = stack.pop() {
        if cancel.load(AtomicOrdering::Relaxed) {
            return Ok(Vec::new());
        }
        if let Ok(canon) = fs::canonicalize(&dir)
            && !visited.insert(canon)
        {
            continue;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read_dir.flatten() {
            let Ok(file_type) = item.file_type() else {
                continue;
            };
            let path = item.path();
            let meta = item.metadata().ok();
            let name = item.file_name().to_string_lossy().into_owned();
            let rel_path = relative_slash(root, &path);
            let hidden = is_hidden(&path, meta.as_ref());

            if file_type.is_dir() {
                if should_skip_special_dir(&name) || !filter.allows_dir(&rel_path, &name, hidden) {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                if !filter.allows_file(&rel_path, &name, &path, hidden) {
                    continue;
                }
                if meta.as_ref().is_some_and(|m| m.len() > MAX_EDITABLE_BYTES) {
                    continue;
                }
                files.push((path, rel_path, name));
                if files.len() >= SEARCH_MAX_FILES {
                    break;
                }
            }
        }
        if files.len() >= SEARCH_MAX_FILES {
            break;
        }
    }

    files.sort_by(|a, b| natural_cmp(&a.1, &b.1));

    let mut groups = Vec::new();
    let mut total_hits = 0usize;

    for (path, rel_path, name) in files {
        if cancel.load(AtomicOrdering::Relaxed) || total_hits >= SEARCH_MAX_TOTAL_HITS {
            break;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.len() as u64 > MAX_EDITABLE_BYTES {
            continue;
        }
        if bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        let body_bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        let Ok(text) = std::str::from_utf8(body_bytes) else {
            continue;
        };

        let mut file_hits = Vec::new();
        let mut offset = 0usize;
        for (line_idx, raw_line) in text.split_inclusive('\n').enumerate() {
            let line = raw_line.trim_end_matches(['\r', '\n']);
            for m in regex.find_iter(line) {
                if m.start() == m.end() {
                    continue;
                }
                let (line_text, highlight) = clip_search_line(line, m.start()..m.end());
                file_hits.push(SearchHit {
                    line_number: line_idx + 1,
                    byte_offset: offset + m.start(),
                    line_text,
                    highlight,
                });
                total_hits += 1;
                if file_hits.len() >= SEARCH_MAX_HITS_PER_FILE || total_hits >= SEARCH_MAX_TOTAL_HITS {
                    break;
                }
            }
            offset += raw_line.len();
            if file_hits.len() >= SEARCH_MAX_HITS_PER_FILE || total_hits >= SEARCH_MAX_TOTAL_HITS {
                break;
            }
        }

        if !file_hits.is_empty() {
            let (stem, ext) = split_name_parts(&name, false);
            groups.push(FileSearchGroup {
                path,
                rel_path,
                name,
                stem,
                ext,
                hits: file_hits,
            });
        }
    }

    Ok(groups)
}

fn clip_search_line(line: &str, range: Range<usize>) -> (String, Range<usize>) {
    const MAX_CHARS: usize = 120;
    let total_chars = line.chars().count();
    if total_chars <= MAX_CHARS {
        let trimmed_start = line.len() - line.trim_start().len();
        let trimmed = line.trim();
        let start = range.start.saturating_sub(trimmed_start).min(trimmed.len());
        let end = range.end.saturating_sub(trimmed_start).min(trimmed.len());
        let start = floor_char_boundary(trimmed, start);
        let end = ceil_char_boundary(trimmed, end).max(start);
        return (trimmed.to_owned(), start..end);
    }

    let match_start_char = line[..range.start].chars().count();
    let window_start_char = match_start_char.saturating_sub(32);
    let mut byte_start = line
        .char_indices()
        .nth(window_start_char)
        .map_or(0, |(idx, _)| idx);
    let window_end_char = (window_start_char + MAX_CHARS).min(total_chars);
    let byte_end = line
        .char_indices()
        .nth(window_end_char)
        .map_or(line.len(), |(idx, _)| idx);

    let prefix = if byte_start > 0 { "…" } else { "" };
    let suffix = if byte_end < line.len() { "…" } else { "" };
    let slice = &line[byte_start..byte_end];
    let trimmed_slice = slice.trim_start();
    byte_start += slice.len() - trimmed_slice.len();
    let trimmed_slice = trimmed_slice.trim_end();

    let mut result = String::with_capacity(prefix.len() + trimmed_slice.len() + suffix.len());
    result.push_str(prefix);
    result.push_str(trimmed_slice);
    result.push_str(suffix);

    let hl_start = prefix.len() + range.start.saturating_sub(byte_start).min(trimmed_slice.len());
    let hl_end = prefix.len() + range.end.saturating_sub(byte_start).min(trimmed_slice.len());
    let hl_start = floor_char_boundary(&result, hl_start);
    let hl_end = ceil_char_boundary(&result, hl_end).max(hl_start);
    (result, hl_start..hl_end)
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index < s.len() && !s.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// 递归目录监听器：将变更事件合并推送到非阻塞通道，供 UI 防抖刷新。
pub struct FolderWatcher {
    _watcher: RecommendedWatcher,
    rx: mpsc::Receiver<()>,
}

impl FolderWatcher {
    /// 开始监听指定根目录及其子目录的文件增删改/重命名。
    pub fn watch(root: &Path) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && !matches!(event.kind, EventKind::Access(_))
            {
                let _ = tx.send(());
            }
        })
        .context("无法初始化目录监听")?;
        watcher
            .watch(root, RecursiveMode::Recursive)
            .with_context(|| format!("无法监听目录 {}", root.display()))?;
        Ok(Self {
            _watcher: watcher,
            rx,
        })
    }

    /// 消费并清空当前积压的所有变更信号，若有至少一次变更则返回 `true`。
    pub fn take_changed(&self) -> bool {
        let mut changed = false;
        while self.rx.try_recv().is_ok() {
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::Settings;

    #[test]
    fn settings_backward_compatible_with_missing_sidebar_field() {
        let legacy: Settings = serde_json::from_str(r#"{"appearance":"dark"}"#).unwrap();
        assert_eq!(legacy.sidebar, SidebarSettings::default());
        assert_eq!(legacy.sidebar.view_mode, SidebarViewMode::Tree);
        assert_eq!(legacy.sidebar.width, 268.0);
        assert!(legacy.sidebar.group_by_folder);
        assert!(!legacy.sidebar.show_hidden_files);
    }

    #[test]
    fn filter_supports_supported_custom_exclude_and_all_modes() {
        let mut settings = SidebarSettings::default();
        let supported = FileFilter::compile_tree(&settings).unwrap();
        assert!(supported.allows_file("note.md", "note.md", Path::new("note.md"), false));
        assert!(supported.allows_file("sub/a.txt", "a.txt", Path::new("sub/a.txt"), false));
        assert!(!supported.allows_file("data.csv", "data.csv", Path::new("data.csv"), false));
        assert!(!supported.allows_file(".secret.md", ".secret.md", Path::new(".secret.md"), true));

        settings.tree_filter_mode = TreeFilterMode::Custom;
        settings.tree_filter_patterns = vec!["*.csv".into(), "!**/draft-*.md".into()];
        let custom = FileFilter::compile_tree(&settings).unwrap();
        assert!(custom.allows_file("note.md", "note.md", Path::new("note.md"), false));
        assert!(custom.allows_file("sub/data.csv", "data.csv", Path::new("sub/data.csv"), false));
        assert!(!custom.allows_file("draft-1.md", "draft-1.md", Path::new("draft-1.md"), false));
        assert!(!custom.allows_file(
            "sub/draft-2.md",
            "draft-2.md",
            Path::new("sub/draft-2.md"),
            false
        ));

        settings.tree_filter_mode = TreeFilterMode::All;
        settings.show_hidden_files = true;
        let all = FileFilter::compile_tree(&settings).unwrap();
        assert!(all.allows_file("pic.png", "pic.png", Path::new("pic.png"), false));
        assert!(all.allows_file(".env", ".env", Path::new(".env"), true));
    }

    #[test]
    fn glob_validation_rejects_empty_exclusion_and_bad_syntax() {
        assert!(validate_glob_patterns(&["*.csv".into(), "!**/draft-*.md".into()]).is_ok());
        assert!(validate_glob_patterns(&["!".into()]).is_err());
        assert!(validate_glob_patterns(&["[unclosed".into()]).is_err());
    }

    #[test]
    fn natural_cmp_orders_numbers_numerically_and_case_insensitively() {
        let mut names = vec!["第10章.md", "第2章.md", "第1章.md", "b.md", "A.md"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["A.md", "b.md", "第1章.md", "第2章.md", "第10章.md"]);
    }

    #[test]
    fn sort_entries_respects_group_by_folder_and_order() {
        let mk = |name: &str, rel_dir: &str, is_dir: bool| FileEntry {
            path: PathBuf::from(rel_dir).join(name),
            rel_dir: rel_dir.to_owned(),
            name: name.to_owned(),
            stem: name.to_owned(),
            ext: String::new(),
            is_dir,
            editable: !is_dir,
            modified: None,
            created: None,
        };
        let mut list = vec![
            mk("a.md", "", false),
            mk("dir_b", "", true),
            mk("dir_a", "", true),
        ];
        sort_entries(&mut list, SortBy::Natural, SortOrder::Desc, true);
        assert_eq!(
            list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["dir_b", "dir_a", "a.md"]
        );

        sort_entries(&mut list, SortBy::Natural, SortOrder::Asc, false);
        assert_eq!(
            list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["a.md", "dir_a", "dir_b"]
        );
    }

    #[test]
    fn editable_text_distinguishes_utf8_and_binary() {
        let temp = tempfile::tempdir().unwrap();
        let json_path = temp.path().join("config.json");
        fs::write(&json_path, "{\"key\":\"中文\"}").unwrap();
        assert!(is_editable_text(&json_path));

        let png_path = temp.path().join("img.png");
        fs::write(&png_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        assert!(!is_editable_text(&png_path));
    }

    #[test]
    fn summary_strips_front_matter_title_and_markdown_noise() {
        let raw = "\u{feff}---\ntitle: Demo\ntags: [a, b]\n---\n\n# 笔记标题\n\n> 第一行 **加粗** 与 `代码` 和 [链接](https://a.com)\n![图片](img.png)\n- [x] 第二行任务\n";
        let summary = extract_summary_from_text(raw, "笔记标题");
        assert_eq!(summary, "第一行 加粗 与 代码 和 链接 第二行任务");
    }

    #[test]
    fn relative_time_formats_chinese_buckets() {
        let now = UNIX_EPOCH + Duration::from_secs(1_760_000_000);
        assert_eq!(format_relative_time(now - Duration::from_secs(15), now), "刚刚");
        assert_eq!(
            format_relative_time(now - Duration::from_secs(5 * 60), now),
            "5 分钟前"
        );
        assert_eq!(
            format_relative_time(now - Duration::from_secs(3 * 3600), now),
            "3 小时前"
        );
        assert_eq!(
            format_relative_time(now - Duration::from_secs(30 * 3600), now),
            "昨天"
        );
        assert_eq!(
            format_relative_time(now - Duration::from_secs(4 * 86_400), now),
            "4 天前"
        );
    }

    #[test]
    fn library_scan_triggers_oversize_guard_and_skips_node_modules() {
        let temp = tempfile::tempdir().unwrap();
        let nm = temp.path().join("node_modules");
        fs::create_dir(&nm).unwrap();
        fs::write(nm.join("ignored.md"), "skip").unwrap();
        for i in 0..6 {
            fs::write(temp.path().join(format!("note-{i}.md")), format!("# note-{i}\nhello {i}")).unwrap();
        }
        let filter = FileFilter::compile_library(&SidebarSettings::default()).unwrap();
        let ok = scan_library(temp.path(), &filter, SortBy::Natural, SortOrder::Asc, true, 10).unwrap();
        match ok {
            LibraryScanResult::Items(items) => assert_eq!(items.len(), 6),
            LibraryScanResult::Oversize { .. } => panic!("不应超限"),
        }
        let over = scan_library(temp.path(), &filter, SortBy::Natural, SortOrder::Asc, true, 5).unwrap();
        assert_eq!(over, LibraryScanResult::Oversize { limit: 5 });
    }

    #[test]
    fn file_crud_and_move_conflicts_work_safely() {
        let temp = tempfile::tempdir().unwrap();
        let created = create_file(temp.path(), "笔记").unwrap();
        assert_eq!(created.file_name().unwrap(), "笔记.md");
        fs::write(&created, "content").unwrap();

        let renamed = rename_entry(&created, "NOTE.md").unwrap();
        let case_renamed = rename_entry(&renamed, "note.md").unwrap();
        assert_eq!(case_renamed.file_name().unwrap(), "note.md");

        let copy = duplicate_file(&case_renamed).unwrap();
        assert_eq!(copy.file_name().unwrap(), "note (copy).md");

        let sub = create_folder(temp.path(), "sub").unwrap();
        assert!(move_entry(&sub, &sub, MoveConflict::Abort).is_err());

        fs::write(sub.join("note.md"), "existing").unwrap();
        assert!(move_entry(&case_renamed, &sub, MoveConflict::Abort).unwrap().is_none());
        let kept = move_entry(&case_renamed, &sub, MoveConflict::KeepBoth)
            .unwrap()
            .unwrap();
        assert_eq!(kept.file_name().unwrap(), "note (copy).md");

        let replaced = move_entry(&copy, &sub, MoveConflict::Replace)
            .unwrap()
            .unwrap();
        assert_eq!(replaced.file_name().unwrap(), "note (copy).md");
        let _ = fs::read_to_string(&replaced).unwrap();
    }

    #[test]
    fn search_folder_supports_case_whole_word_regex_and_cancel() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.md"), "\u{feff}Alpha alpha\nalphabet 123\n").unwrap();
        fs::write(temp.path().join("b.md"), "Alpha-99\n").unwrap();
        let filter = FileFilter::compile_tree(&SidebarSettings::default()).unwrap();
        let cancel = AtomicBool::new(false);

        let exact = search_folder(
            temp.path(),
            "Alpha",
            &SearchOptions {
                case_sensitive: true,
                whole_word: true,
                use_regex: false,
            },
            &filter,
            &cancel,
        )
        .unwrap();
        assert_eq!(exact.len(), 2);
        assert_eq!(exact[0].hits.len(), 1);
        assert_eq!(exact[0].hits[0].byte_offset, 0);
        assert_eq!(exact[1].hits.len(), 1);

        let regex_hits = search_folder(
            temp.path(),
            r"Alpha-\d+",
            &SearchOptions {
                case_sensitive: true,
                whole_word: false,
                use_regex: true,
            },
            &filter,
            &cancel,
        )
        .unwrap();
        assert_eq!(regex_hits.len(), 1);
        assert_eq!(regex_hits[0].name, "b.md");

        cancel.store(true, AtomicOrdering::Relaxed);
        let cancelled = search_folder(
            temp.path(),
            "Alpha",
            &SearchOptions::default(),
            &filter,
            &cancel,
        )
        .unwrap();
        assert!(cancelled.is_empty());
    }
}
