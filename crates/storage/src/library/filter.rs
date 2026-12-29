//! 文件过滤规则编译（支持/自定义 Glob/全部/隐藏）、扩展名与可编辑文本检测。

use std::{fs, io::Read, path::Path};

use anyhow::{Context, Result, bail};
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};

use super::types::{MAX_EDITABLE_BYTES, SUPPORTED_EXTENSIONS};
use crate::settings::{LibraryFilterMode, SidebarSettings, TreeFilterMode};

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
/// 支持扩展名直接返回 `true`；其余文件需满足大小 ≤ 2 MiB，且仅探测前 8 KiB：
/// 无 NUL 字节且前缀为有效 UTF-8（允许在 8 KiB 截断处切分多字节字符）。
pub fn is_editable_text(path: &Path) -> bool {
    const EDITABLE_PROBE_BYTES: u64 = 8192;
    if is_supported_extension(path) {
        return true;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > MAX_EDITABLE_BYTES {
        return false;
    }
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut bytes = Vec::with_capacity(meta.len().min(EDITABLE_PROBE_BYTES) as usize);
    if file.take(EDITABLE_PROBE_BYTES).read_to_end(&mut bytes).is_err() {
        return false;
    }
    if bytes.contains(&0) {
        return false;
    }
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let truncated = meta.len() > bytes.len() as u64;
    match std::str::from_utf8(text) {
        Ok(_) => true,
        Err(err) => truncated && err.error_len().is_none(),
    }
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
