use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ImageSettings, PendingPicture, SidebarSettings};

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

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Draft {
    pub path: Option<PathBuf>,
    pub bom: bool,
    pub disk_hash: Option<[u8; 32]>,
    pub source: String,
    pub pictures: Vec<PendingPicture>,
    pub caret: usize,
}

pub fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub struct FileText {
    pub source: String,
    pub bom: bool,
    pub hash: [u8; 32],
}

pub fn read_document(path: &Path) -> Result<FileText> {
    let bytes = fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let bom = bytes.starts_with(b"\xef\xbb\xbf");
    let source = std::str::from_utf8(if bom { &bytes[3..] } else { &bytes })
        .context("文件不是有效的 UTF-8")?
        .to_owned();
    Ok(FileText {
        source,
        bom,
        hash: digest(&bytes),
    })
}

pub fn disk_hash(path: &Path) -> Result<Option<[u8; 32]>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(digest(&bytes))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("无法检查 {}", path.display())),
    }
}

pub fn write_document(
    path: &Path,
    source: &str,
    bom: bool,
    expected: Option<[u8; 32]>,
) -> Result<[u8; 32]> {
    let mut bytes = Vec::with_capacity(source.len() + 3);
    if bom {
        bytes.extend_from_slice(b"\xef\xbb\xbf");
    }
    bytes.extend_from_slice(source.as_bytes());
    let temp = prepare_file(path, &bytes)?;
    // 将内容校验放在提交之前，避免覆盖已经发现的外部变更。
    if disk_hash(path)? != expected {
        bail!("磁盘文件已更改。请重新载入或另存为。");
    }
    if expected.is_some() {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(digest(&bytes))
}

fn prepare_file(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let directory = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .with_context(|| format!("无法写入 {}", directory.display()))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn local() -> Result<Self> {
        let root = env::var_os("LOCALAPPDATA").context("找不到本地应用数据目录")?;
        Ok(Self {
            root: PathBuf::from(root).join("Pumice"),
        })
    }

    fn read<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        match fs::read(self.root.join(name)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn write<T: Serialize>(&self, name: &str, data: &T) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        let path = self.root.join(name);
        prepare_file(&path, &serde_json::to_vec(data)?)?.persist(&path)?;
        Ok(())
    }

    pub fn settings(&self) -> Result<Settings> {
        Ok(self.read("settings.json")?.unwrap_or_default())
    }
    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        self.write("settings.json", settings)
    }
    pub fn draft(&self) -> Result<Option<Draft>> {
        self.read("draft.json")
    }
    pub fn save_draft(&self, draft: &Draft) -> Result<()> {
        self.write("draft.json", draft)
    }

    pub fn clear_draft(&self) -> Result<()> {
        match fs::remove_file(self.root.join("draft.json")) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }

    pub fn stage_picture(&self, bytes: &[u8], name: &str) -> Result<PathBuf> {
        let path = self.root.join("draft-assets").join(name);
        crate::write_picture(&path, bytes)?;
        Ok(path)
    }
}

#[derive(Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub directory: bool,
}

pub fn list_directory(path: &Path) -> Result<Vec<Entry>> {
    let mut items = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir()
            || kind.is_file()
                && path
                    .extension()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| {
                        ["md", "markdown"]
                            .iter()
                            .any(|ext| value.eq_ignore_ascii_case(ext))
                    })
        {
            items.push(Entry {
                path,
                directory: kind.is_dir(),
            });
        }
    }
    items.sort_by_key(|item| {
        (
            !item.directory,
            item.path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase(),
        )
    });
    Ok(items)
}
