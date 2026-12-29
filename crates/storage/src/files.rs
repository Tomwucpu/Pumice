//! 文档与草稿的原子读写、SHA-256 校验以及本地 Store。

use std::{
    collections::HashSet,
    env, fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{PendingPicture, Settings, normalize_default_extension};

/// 可读草稿归档文件最大保留份数。
pub const MAX_DRAFT_ARCHIVES: usize = 30;
const MAX_ARCHIVE_BASENAME_LENGTH: usize = 255;
const MAX_ARCHIVE_REVISION_LENGTH: usize = 20;

static DOCUMENT_WRITE_COMMIT: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Draft {
    pub path: Option<PathBuf>,
    pub bom: bool,
    pub disk_hash: Option<[u8; 32]>,
    #[serde(default)]
    pub source: String,
    /// 可选指向 `drafts/` 内的可读原文归档；存在时元数据 JSON 免于转义存储整篇正文，
    /// 同时完整向后兼容旧版内联 `source` 的 `draft.json` / `session-*.json`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_file: Option<String>,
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

pub fn read_bytes(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("无法读取 {}", path.display()))
}

pub fn read_document(path: &Path) -> Result<FileText> {
    let bytes = read_bytes(path)?;
    let hash = digest(&bytes);
    let bom = bytes.starts_with(b"\xef\xbb\xbf");
    let source = if bom {
        std::str::from_utf8(&bytes[3..])
            .context("文件不是有效的 UTF-8")?
            .to_owned()
    } else {
        // 无 BOM 时直接移交读取缓冲区的所有权，避免大文件二次整块拷贝。
        String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("文件不是有效的 UTF-8"))?
    };
    Ok(FileText { source, bom, hash })
}

/// 64 KiB 流式计算磁盘文件 SHA-256，避免校验大文件时将整份文件读入堆内存。
pub fn disk_hash(path: &Path) -> Result<Option<[u8; 32]>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("无法检查 {}", path.display())),
    };
    let mut reader = io::BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .with_context(|| format!("无法读取 {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(Some(hasher.finalize().into()))
}

pub fn write_document(
    path: &Path,
    source: &str,
    bom: bool,
    expected: Option<[u8; 32]>,
) -> Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    if bom {
        hasher.update(b"\xef\xbb\xbf");
    }
    hasher.update(source.as_bytes());
    let next_hash: [u8; 32] = hasher.finalize().into();

    let directory = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(directory)
        .with_context(|| format!("无法写入 {}", directory.display()))?;
    if bom {
        temp.write_all(b"\xef\xbb\xbf")?;
    }
    temp.write_all(source.as_bytes())?;
    temp.as_file().sync_all()?;

    // 多个标签可以并行准备临时文件，同一进程内将校验与提交放在一个临界区。
    let _commit = DOCUMENT_WRITE_COMMIT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if disk_hash(path)? != expected {
        bail!("磁盘文件已更改。请重新载入或另存为。");
    }
    if expected.is_some() {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(next_hash)
}

fn prepare_file_with_sync(path: &Path, bytes: &[u8], sync: bool) -> Result<tempfile::NamedTempFile> {
    let directory = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .with_context(|| format!("无法写入 {}", directory.display()))?;
    file.write_all(bytes)?;
    if sync {
        file.as_file().sync_all()?;
    }
    Ok(file)
}

fn prepare_file(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    prepare_file_with_sync(path, bytes, true)
}

fn prepare_draft_archive(dir: &Path, source: &str, bom: bool) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("无法写入 {}", dir.display()))?;
    if bom {
        file.write_all(b"\xef\xbb\xbf")?;
    }
    file.write_all(source.as_bytes())?;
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

    /// 使用指定数据根目录构造 Store（便于测试或独立存储隔离）。
    pub fn from_root(root: PathBuf) -> Self {
        Self { root }
    }

    /// 返回草稿归档与多窗口崩溃恢复目录（`%LOCALAPPDATA%\Pumice\drafts`）。
    pub fn drafts_dir(&self) -> PathBuf {
        self.root.join("drafts")
    }

    /// 确保草稿目录存在并返回其路径。
    pub fn ensure_drafts_dir(&self) -> Result<PathBuf> {
        let dir = self.drafts_dir();
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn open_draft_lock(&self) -> Result<fs::File> {
        fs::create_dir_all(&self.root)?;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join("drafts.lock"))
            .context("无法打开草稿锁文件")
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
        let lock = self.open_draft_lock()?;
        lock.lock()?;
        self.write("draft.json", draft)
    }

    pub fn clear_draft(&self) -> Result<()> {
        match fs::remove_file(self.root.join("draft.json")) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }

    /// 返回指定窗口独立崩溃恢复草稿的路径（`drafts/session-{window_id}.json`）。
    pub fn window_draft_path(&self, window_id: u64) -> PathBuf {
        self.drafts_dir().join(format!("session-{window_id}.json"))
    }

    /// 判断给定路径是否指向指定窗口自身的崩溃恢复草稿文件。
    pub fn is_window_draft_path(&self, window_id: u64, path: &Path) -> bool {
        same_draft_path(path, &self.window_draft_path(window_id))
    }

    /// 原子写入多窗口独立崩溃恢复草稿 `drafts/session-{window_id}.json`。
    pub fn save_window_draft(&self, window_id: u64, draft: &Draft) -> Result<()> {
        let lock = self.open_draft_lock()?;
        lock.lock()?;
        let dir = self.ensure_drafts_dir()?;
        let path = dir.join(format!("session-{window_id}.json"));
        prepare_file(&path, &serde_json::to_vec(draft)?)?.persist(&path)?;
        Ok(())
    }

    /// 安全交接待恢复草稿：先原子写入当前窗口草稿，成功后再删除与目标路径不同的旧恢复记录。
    /// 若写入失败则保留旧记录不动，避免二次崩溃或磁盘错误导致自动恢复记录丢失。
    pub fn handoff_pending_draft(
        &self,
        window_id: u64,
        old_path: &Path,
        draft: &Draft,
    ) -> Result<()> {
        self.save_window_draft(window_id, draft)?;
        let target = self.window_draft_path(window_id);
        if !same_draft_path(old_path, &target) {
            let _ = self.remove_pending_draft(old_path);
        }
        Ok(())
    }

    /// 仅清理指定窗口自身的崩溃恢复会话文件，避免误删遗留根目录 `draft.json` 或其他窗口草稿。
    pub fn clear_window_draft(&self, window_id: u64) -> Result<()> {
        self.remove_pending_draft(&self.window_draft_path(window_id))
    }

    /// 标签移动到另一分屏时继续使用原草稿路径。
    pub fn tab_draft_path(&self, window_id: u64, tab_id: u64) -> PathBuf {
        self.drafts_dir().join(format!("session-{window_id}-{tab_id}.json"))
    }

    pub fn is_tab_draft_path(&self, window_id: u64, tab_id: u64, path: &Path) -> bool {
        same_draft_path(path, &self.tab_draft_path(window_id, tab_id))
    }

    pub fn save_tab_draft(&self, window_id: u64, tab_id: u64, draft: &Draft) -> Result<()> {
        let lock = self.open_draft_lock()?;
        lock.lock()?;
        self.ensure_drafts_dir()?;
        let path = self.tab_draft_path(window_id, tab_id);
        prepare_file(&path, &serde_json::to_vec(draft)?)?.persist(&path)?;
        Ok(())
    }

    /// 拆分式草稿落盘：仅将正文原样原子写入一次可读 `.md` 归档（单次 `sync_all`），
    /// `session-<window>-<tab>.json` 仅存约 200 字节轻量元数据并通过 `content_file` 引用该归档，
    /// 彻底消除大文档 JSON 全文转义、双倍磁盘写放大与双次 `sync_all`。
    pub fn save_tab_draft_with_archive(
        &self,
        window_id: u64,
        tab_id: u64,
        draft: &Draft,
        archive_name: &str,
    ) -> Result<()> {
        self.save_split_tab_draft(window_id, tab_id, draft, archive_name, false)
    }

    fn save_split_tab_draft(
        &self,
        window_id: u64,
        tab_id: u64,
        draft: &Draft,
        archive_name: &str,
        sync_metadata: bool,
    ) -> Result<()> {
        if !is_draft_archive_basename(archive_name) {
            bail!("无效的草稿归档文件名：{archive_name}");
        }
        let stem = Path::new(archive_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .context("草稿归档缺少文件名")?;
        let extension = &archive_name[stem.len()..];
        let tab_tag = format!(" [{window_id:x}-{tab_id:x}-");
        // 为标签标识、版本号和末尾方括号预留长度；Windows 按 UTF-16 码元限制单个文件名。
        let available = MAX_ARCHIVE_BASENAME_LENGTH - tab_tag.len() - MAX_ARCHIVE_REVISION_LENGTH - 1;
        let stem = truncate_archive_name(stem, available - archive_name_len(extension).min(64));
        let extension = truncate_archive_name(extension, available - archive_name_len(stem));
        let prefix = format!("{stem}{tab_tag}");
        let suffix = format!("]{}", extension.trim_end_matches([' ', '.']));
        let path = self.tab_draft_path(window_id, tab_id);

        // 归档发布、元数据切换与淘汰共用此锁，避免其他窗口读到半次提交或清理正在提交的正文。
        let lock = self.open_draft_lock()?;
        lock.lock()?;
        let dir = self.ensure_drafts_dir()?;
        // tempfile 在 Windows 上直接调用移动文件 API，使用扩展长度路径保留长归档名。
        #[cfg(windows)]
        let dir = dir.canonicalize()?;
        let previous = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Draft>(&bytes).ok())
            .and_then(|draft| draft.content_file);
        let mut revision = previous
            .as_deref()
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|rest| rest.strip_suffix(&suffix))
            .and_then(|revision| revision.parse::<u64>().ok())
            .and_then(|revision| revision.checked_add(1))
            .unwrap_or(1);
        let mut archive = prepare_draft_archive(&dir, &draft.source, draft.bom)?;
        let (content_file, archive_path) = loop {
            let name = format!("{prefix}{revision}{suffix}");
            let archive_path = dir.join(&name);
            // 旧正文可能被手动删去，仍保留原编号直到完成元数据切换。
            if previous.as_ref() != Some(&name) {
                match archive.persist_noclobber(&archive_path) {
                    Ok(_) => break (name, archive_path),
                    Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                        archive = error.file;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            revision = revision.checked_add(1).context("草稿归档版本号已用尽")?;
        };
        let meta = Draft {
            path: draft.path.clone(),
            bom: draft.bom,
            disk_hash: draft.disk_hash,
            source: String::new(),
            content_file: Some(content_file),
            pictures: draft.pictures.clone(),
            caret: draft.caret,
        };
        // 普通更新只强刷正文，交接时还需在删除旧恢复记录前强刷新元数据。
        let publish = || -> Result<()> {
            prepare_file_with_sync(&path, &serde_json::to_vec(&meta)?, sync_metadata)?
                .persist(&path)?;
            Ok(())
        };
        if let Err(error) = publish() {
            let _ = fs::remove_file(archive_path);
            return Err(error);
        }
        let _ = self.prune_draft_archives(previous.as_deref());
        Ok(())
    }

    /// 先落盘再移除原记录，失败时仍可从原路径恢复。
    pub fn handoff_pending_tab_draft(
        &self,
        window_id: u64,
        tab_id: u64,
        old_path: &Path,
        draft: &Draft,
    ) -> Result<()> {
        self.save_tab_draft(window_id, tab_id, draft)?;
        if !self.is_tab_draft_path(window_id, tab_id, old_path) {
            let _ = self.remove_pending_draft(old_path);
        }
        Ok(())
    }

    /// 拆分式交接待恢复草稿：先将新格式正文与元数据落盘，再清理与目标路径不同的旧恢复记录。
    pub fn handoff_pending_tab_draft_with_archive(
        &self,
        window_id: u64,
        tab_id: u64,
        old_path: &Path,
        draft: &Draft,
        archive_name: &str,
    ) -> Result<()> {
        let remove_original = !self.is_tab_draft_path(window_id, tab_id, old_path);
        self.save_split_tab_draft(window_id, tab_id, draft, archive_name, remove_original)?;
        if remove_original {
            let _ = self.remove_pending_draft(old_path);
        }
        Ok(())
    }

    pub fn clear_tab_draft(&self, window_id: u64, tab_id: u64) -> Result<()> {
        self.remove_pending_draft(&self.tab_draft_path(window_id, tab_id))
    }

    /// 按路径删除单条待恢复草稿元数据文件。
    pub fn remove_pending_draft(&self, path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }

    fn hydrate_draft_source(&self, mut draft: Draft) -> Option<Draft> {
        if let Some(ref content_file) = draft.content_file
            && draft.source.is_empty()
        {
            if !is_draft_archive_basename(content_file) {
                return None;
            }
            let content_path = self.drafts_dir().join(content_file);
            let bytes = fs::read(&content_path).ok()?;
            // 只有元数据标记了 BOM 时，开头的 U+FEFF 才是编码前缀。
            draft.source = if draft.bom && bytes.starts_with(b"\xef\xbb\xbf") {
                std::str::from_utf8(&bytes[3..]).ok()?.to_owned()
            } else {
                String::from_utf8(bytes).ok()?
            };
        }
        Some(draft)
    }

    /// 启动时收集所有待恢复草稿（包含新版拆分式 `drafts/session-*.json`、旧版内联 `session-*.json` 与遗留 `draft.json`），按修改时间倒序排列。
    pub fn list_pending_drafts(&self) -> Result<Vec<(PathBuf, Draft)>> {
        if !self.root.is_dir() {
            return Ok(Vec::new());
        }
        let lock = self.open_draft_lock()?;
        lock.lock_shared()?;
        let mut items: Vec<(SystemTime, PathBuf, Draft)> = Vec::new();
        let legacy = self.root.join("draft.json");
        if let Ok(bytes) = fs::read(&legacy)
            && let Ok(draft) = serde_json::from_slice::<Draft>(&bytes)
            && let Some(draft) = self.hydrate_draft_source(draft)
        {
            let modified = fs::metadata(&legacy)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            items.push((modified, legacy, draft));
        }

        let dir = self.drafts_dir();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !is_session_draft_name(name) {
                    continue;
                }
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                let Ok(draft) = serde_json::from_slice::<Draft>(&bytes) else {
                    continue;
                };
                let Some(draft) = self.hydrate_draft_source(draft) else {
                    continue;
                };
                let modified = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                items.push((modified, path, draft));
            }
        }

        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(items.into_iter().map(|(_, p, d)| (p, d)).collect())
    }

    /// 生成 Typora 1.14.9 `draftsRecover` 风格的可读草稿归档文件名：`YYYY-MM-DD <净化文档名> HHMMSS.<ext>`。
    pub fn format_draft_archive_name(doc_stem: &str, ext: &str) -> String {
        format_draft_archive_name_at(doc_stem, ext, local_date_time())
    }

    /// 原子写入可读草稿归档文件并按修改时间淘汰超过 30 份的最旧归档。
    pub fn write_draft_archive(
        &self,
        archive_name: &str,
        source: &str,
        bom: bool,
    ) -> Result<PathBuf> {
        if !is_draft_archive_basename(archive_name) {
            bail!("无效的草稿归档文件名：{archive_name}");
        }
        let lock = self.open_draft_lock()?;
        lock.lock()?;
        let dir = self.ensure_drafts_dir()?;
        let path = dir.join(archive_name);
        if self
            .active_draft_content_files()?
            .contains(&archive_name_key(archive_name))
        {
            bail!("草稿归档已被恢复记录引用：{archive_name}");
        }
        prepare_draft_archive(&dir, source, bom)?.persist(&path)?;
        self.prune_draft_archives(None)?;
        Ok(path)
    }

    fn active_draft_content_files(&self) -> Result<HashSet<String>> {
        let mut protected = HashSet::new();
        let mut metadata_paths = vec![self.root.join("draft.json")];
        for entry in fs::read_dir(self.drafts_dir())? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(is_session_draft_name)
                && !entry.file_type()?.is_dir()
            {
                metadata_paths.push(entry.path());
            }
        }
        for path in metadata_paths {
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if let Ok(draft) = serde_json::from_slice::<Draft>(&bytes)
                && let Some(content_file) = draft.content_file
            {
                protected.insert(archive_name_key(&content_file));
            }
        }
        Ok(protected)
    }

    fn prune_draft_archives(&self, previous: Option<&str>) -> Result<()> {
        let dir = self.drafts_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Ok(());
        };
        let mut archives: Vec<(SystemTime, String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_session_draft_name(name) {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            archives.push((modified, name.to_owned(), path));
        }
        if archives.len() <= MAX_DRAFT_ARCHIVES {
            return Ok(());
        }
        let mut protected = self.active_draft_content_files()?;
        if let Some(name) = previous {
            // 本次元数据原子切换后保留上一份正文，后续按正常归档规则淘汰。
            protected.insert(archive_name_key(name));
        }
        // 最新修改的排在前面，同时用文件名倒序做同时间戳确定性排序。
        archives.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, name, old_path) in archives.into_iter().skip(MAX_DRAFT_ARCHIVES) {
            if !protected.contains(&archive_name_key(&name)) {
                let _ = fs::remove_file(old_path);
            }
        }
        Ok(())
    }

    pub fn stage_picture(&self, bytes: &[u8], name: &str) -> Result<PathBuf> {
        let path = self.root.join("draft-assets").join(name);
        crate::write_picture(&path, bytes)?;
        Ok(path)
    }
}

fn is_session_draft_name(name: &str) -> bool {
    name.starts_with("session-") && name.ends_with(".json")
}

fn is_draft_archive_basename(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    ) && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.ends_with([' ', '.'])
        && !name.chars().any(char::is_control)
        && !is_session_draft_name(&archive_name_key(name))
}

fn archive_name_key(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_owned()
    }
}

fn archive_name_len(name: &str) -> usize {
    if cfg!(windows) {
        name.encode_utf16().count()
    } else {
        name.len()
    }
}

fn truncate_archive_name(name: &str, limit: usize) -> &str {
    let mut length = 0;
    for (offset, ch) in name.char_indices() {
        length += if cfg!(windows) {
            ch.len_utf16()
        } else {
            ch.len_utf8()
        };
        if length > limit {
            return &name[..offset];
        }
    }
    name
}

fn normalized_path_key(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Some(canon);
    }
    let parent = path.parent()?;
    let name = path.file_name()?;
    let canon_parent = fs::canonicalize(parent).ok()?;
    Some(canon_parent.join(name))
}

fn same_draft_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (normalized_path_key(a), normalized_path_key(b)) {
        (Some(ca), Some(cb)) => {
            #[cfg(windows)]
            {
                ca.to_string_lossy()
                    .eq_ignore_ascii_case(&cb.to_string_lossy())
            }
            #[cfg(not(windows))]
            {
                ca == cb
            }
        }
        _ => false,
    }
}

fn sanitize_draft_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches([' ', '.']);
    let truncated: String = trimmed.chars().take(80).collect();
    let truncated = truncated.trim_end_matches([' ', '.']);
    if truncated.is_empty() || is_windows_reserved_stem(truncated) {
        "未命名".into()
    } else {
        truncated.to_owned()
    }
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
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
    )
}

fn format_draft_archive_name_at(
    doc_stem: &str,
    ext: &str,
    (year, month, day, hour, minute, second): (u16, u16, u16, u16, u16, u16),
) -> String {
    let stem = sanitize_draft_stem(doc_stem);
    let ext = normalize_default_extension(ext);
    format!("{year:04}-{month:02}-{day:02} {stem} {hour:02}{minute:02}{second:02}.{ext}")
}

#[cfg(windows)]
fn local_date_time() -> (u16, u16, u16, u16, u16, u16) {
    #[repr(C)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    unsafe extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
    }
    let mut st = SystemTimeWin {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    (st.year, st.month, st.day, st.hour, st.minute, st.second)
}

#[cfg(not(windows))]
fn local_date_time() -> (u16, u16, u16, u16, u16, u16) {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = (rem / 3600) as u16;
    let minute = ((rem % 3600) / 60) as u16;
    let second = (rem % 60) as u16;
    // Howard Hinnant civil_from_days 算法
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u16;
    let year = (y + i64::from(month <= 2)) as u16;
    (year, month, day, hour, minute, second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_draft(source: &str) -> Draft {
        Draft {
            path: None,
            bom: false,
            disk_hash: None,
            source: source.into(),
            content_file: None,
            pictures: Vec::new(),
            caret: 0,
        }
    }

    #[test]
    fn document_writes_with_same_expected_hash_commit_only_once() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("notes.md");
        fs::write(&path, "初始内容").unwrap();
        let expected = disk_hash(&path).unwrap();
        let ready = std::sync::Barrier::new(2);

        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                ready.wait();
                write_document(&path, "第一个标签", false, expected)
            });
            let second = scope.spawn(|| {
                ready.wait();
                write_document(&path, "第二个标签", false, expected)
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        let committed = match (first, second) {
            (Ok(hash), Err(_)) | (Err(_), Ok(hash)) => hash,
            results => panic!("应只有一个标签成功提交：{results:?}"),
        };
        assert_eq!(disk_hash(&path).unwrap(), Some(committed));
    }

    #[test]
    fn tab_drafts_coexist_and_handoff_by_identity() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_path_buf());
        let draft = sample_draft("标签");
        store.save_draft(&draft).unwrap();
        store.save_window_draft(1, &draft).unwrap();
        store.save_tab_draft(1, 1, &draft).unwrap();
        store.save_tab_draft(1, 2, &draft).unwrap();
        assert_eq!(store.list_pending_drafts().unwrap().len(), 4);

        let source = store.tab_draft_path(1, 1);
        store.handoff_pending_tab_draft(2, 3, &source, &draft).unwrap();
        assert!(!source.exists());
        let target = store.tab_draft_path(2, 3);
        let updated = sample_draft("same-tab-updated");
        store.handoff_pending_tab_draft(2, 3, &target, &updated).unwrap();
        assert!(target.exists());
        // 遗留根目录 draft.json 交接到标签草稿时同样写新删旧。
        let legacy_path = temp.path().join("draft.json");
        store
            .handoff_pending_tab_draft(2, 4, &legacy_path, &draft)
            .unwrap();
        assert!(!legacy_path.exists());
        assert!(store.tab_draft_path(2, 4).exists());
        store.clear_tab_draft(1, 2).unwrap();
        assert_eq!(store.list_pending_drafts().unwrap().len(), 3);
        assert!(store.window_draft_path(1).exists());
        assert!(store.draft().unwrap().is_none());
    }

    #[test]
    fn multi_window_drafts_and_legacy_draft_coexist_and_clear() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_path_buf());

        store.save_draft(&sample_draft("legacy")).unwrap();
        store.save_window_draft(1, &sample_draft("win-1")).unwrap();
        store.save_window_draft(2, &sample_draft("win-2")).unwrap();

        let pending = store.list_pending_drafts().unwrap();
        assert_eq!(pending.len(), 3);

        store.clear_window_draft(1).unwrap();
        let remaining = store.list_pending_drafts().unwrap();
        assert_eq!(remaining.len(), 2);
        let sources: std::collections::BTreeSet<_> =
            remaining.iter().map(|(_, d)| d.source.as_str()).collect();
        assert!(sources.contains("legacy"));
        assert!(sources.contains("win-2"));

        for (path, _) in remaining {
            store.remove_pending_draft(&path).unwrap();
        }
        assert!(store.list_pending_drafts().unwrap().is_empty());
    }

    #[test]
    fn handoff_pending_tab_draft_preserves_old_draft_when_write_fails() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_path_buf());

        let legacy = sample_draft("must-not-lose");
        store.save_draft(&legacy).unwrap();
        let legacy_path = temp.path().join("draft.json");

        // 用普通文件占据 drafts 路径，使 save_tab_draft 必然失败。
        fs::write(store.drafts_dir(), b"not-a-directory").unwrap();

        let err = store.handoff_pending_tab_draft(1, 1, &legacy_path, &legacy);
        assert!(err.is_err());
        assert!(legacy_path.exists());
        assert_eq!(store.draft().unwrap().unwrap().source, "must-not-lose");
    }

    #[test]
    fn split_draft_handoff_keeps_source_when_metadata_publish_fails() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_path_buf());
        let draft = sample_draft("待交接正文");
        store.save_tab_draft(1, 1, &draft).unwrap();
        let original = store.tab_draft_path(1, 1);
        fs::create_dir(store.tab_draft_path(2, 1)).unwrap();

        let name = "2026-04-05 草稿 000000.md";
        assert!(
            store
                .handoff_pending_tab_draft_with_archive(2, 1, &original, &draft, name)
                .is_err()
        );
        let pending = store.list_pending_drafts().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, original);
        assert_eq!(pending[0].1.source, draft.source);
        assert_eq!(fs::read_dir(store.drafts_dir()).unwrap().count(), 2);
    }

    #[test]
    fn draft_archive_naming_sanitizes_and_prunes_to_limit() {
        assert_eq!(
            format_draft_archive_name_at("项目:规划/v1*?", ".MARKDOWN", (2026, 4, 5, 9, 8, 7)),
            "2026-04-05 项目 规划 v1 090807.markdown"
        );
        assert_eq!(
            format_draft_archive_name_at("   ...   ", "", (2026, 4, 5, 9, 8, 7)),
            "2026-04-05 未命名 090807.md"
        );
        assert_eq!(
            format_draft_archive_name_at("CON", "txt", (2026, 4, 5, 9, 8, 7)),
            "2026-04-05 未命名 090807.txt"
        );

        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_path_buf());
        store.save_window_draft(7, &sample_draft("keep")).unwrap();

        for i in 0..35 {
            let name = format!("2026-04-05 笔记 0000{i:02}.md");
            store
                .write_draft_archive(&name, &format!("内容 {i}"), false)
                .unwrap();
        }
        // session-7.json 不会被归档淘汰逻辑误删。
        assert!(store.drafts_dir().join("session-7.json").exists());
        let readable_count = fs::read_dir(store.drafts_dir())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| !is_session_draft_name(n))
            })
            .count();
        assert_eq!(readable_count, MAX_DRAFT_ARCHIVES);
    }

    #[test]
    fn split_draft_roundtrips_protects_active_archive_and_reads_legacy_json() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_path_buf());

        let big_body = "# 拆分式草稿\n\n含中文、\"引号\"、\\反斜杠\\ 与多行正文。\n".repeat(40);
        let mut draft = sample_draft(&big_body);
        draft.bom = true;
        draft.caret = 12;

        let archive_name = "2026-04-05 活跃草稿 000000.md";
        store
            .save_tab_draft_with_archive(1, 2, &draft, archive_name)
            .unwrap();

        // 元数据 JSON 必须远小于正文且包含 content_file。
        let meta_bytes = fs::read(store.tab_draft_path(1, 2)).unwrap();
        assert!(meta_bytes.len() < 512);
        let content_file = serde_json::from_slice::<Draft>(&meta_bytes)
            .unwrap()
            .content_file
            .unwrap();

        // 即使后续写入 35 份新归档，被活跃会话引用的正文也不得被淘汰。
        for i in 0..35 {
            let name = format!("2026-04-05 较新归档 0001{i:02}.md");
            store
                .write_draft_archive(&name, &format!("归档 {i}"), false)
                .unwrap();
        }
        assert!(store.drafts_dir().join(&content_file).exists());

        // 再放入一份不含 content_file 字段的旧版内联草稿 JSON，校验新旧双兼容恢复。
        let legacy_json = br#"{"path":null,"bom":false,"disk_hash":null,"source":"legacy-inline","pictures":[],"caret":3}"#;
        fs::write(temp.path().join("draft.json"), legacy_json).unwrap();

        let pending = store.list_pending_drafts().unwrap();
        assert_eq!(pending.len(), 2);
        let split_recovered = pending
            .iter()
            .find(|(_, d)| d.content_file.as_deref() == Some(content_file.as_str()))
            .expect("应成功还原拆分式草稿");
        assert_eq!(split_recovered.1.source, big_body);
        assert!(split_recovered.1.bom);
        assert_eq!(split_recovered.1.caret, 12);

        let legacy_recovered = pending
            .iter()
            .find(|(_, d)| d.content_file.is_none())
            .expect("应兼容恢复旧版内联 draft.json");
        assert_eq!(legacy_recovered.1.source, "legacy-inline");

        // 流式 disk_hash 与整文件 digest 完全一致。
        let archive_path = store.drafts_dir().join(content_file);
        let raw = fs::read(&archive_path).unwrap();
        assert_eq!(disk_hash(&archive_path).unwrap(), Some(digest(&raw)));
    }

    #[test]
    fn split_drafts_publish_separate_payloads_for_the_same_readable_name() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_owned());
        let name = "2026-04-05 未命名 000000.md";
        let mut bom_draft = sample_draft("\u{feff}窗口二正文");
        bom_draft.bom = true;
        let cases = [
            (1, 1, sample_draft("\u{feff}标签一正文")),
            (1, 2, sample_draft("标签二正文")),
            (2, 1, bom_draft),
        ];
        std::thread::scope(|scope| {
            for (window_id, tab_id, draft) in &cases {
                scope.spawn(|| {
                    store
                        .save_tab_draft_with_archive(*window_id, *tab_id, draft, name)
                        .unwrap();
                });
            }
        });

        let original = store.list_pending_drafts().unwrap();
        let mut names = HashSet::new();
        for (window_id, tab_id, draft) in cases {
            let path = store.tab_draft_path(window_id, tab_id);
            let (_, recovered) = original.iter().find(|(entry, _)| *entry == path).unwrap();
            assert_eq!(recovered.source, draft.source);
            assert_eq!(recovered.bom, draft.bom);
            assert!(names.insert(recovered.content_file.as_deref().unwrap()));
        }

        let path = store.tab_draft_path(1, 1);
        let (_, first) = original.iter().find(|(entry, _)| *entry == path).unwrap();
        let first_name = first.content_file.as_deref().unwrap();
        let updated = sample_draft("修改后的正文");
        store
            .save_tab_draft_with_archive(1, 1, &updated, name)
            .unwrap();
        let pending = store.list_pending_drafts().unwrap();
        let (_, next) = pending.iter().find(|(entry, _)| *entry == path).unwrap();
        assert_eq!(next.source, updated.source);
        assert_ne!(next.content_file.as_deref(), Some(first_name));
        assert!(store.drafts_dir().join(first_name).exists());
        for (path, draft) in pending.iter().filter(|(entry, _)| *entry != path) {
            let (_, previous) = original.iter().find(|(entry, _)| entry == path).unwrap();
            assert_eq!(draft.content_file, previous.content_file);
            assert_eq!(draft.source, previous.source);
        }
    }

    #[test]
    fn split_draft_reads_legacy_shared_archive_basename() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_owned());
        let name = "2026-04-05 旧版草稿 000000.md";
        store.write_draft_archive(name, "旧版正文", true).unwrap();
        let mut meta = sample_draft("");
        meta.bom = true;
        meta.content_file = Some(name.to_owned());
        store.save_tab_draft(1, 1, &meta).unwrap();

        let pending = store.list_pending_drafts().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1.source, "旧版正文");
    }

    #[test]
    fn split_draft_truncates_long_unicode_archive_stems_to_fit_identity() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::from_root(temp.path().to_owned());
        let name = format!("{}.md", "📝".repeat(120));
        let draft = sample_draft("正文");
        store
            .save_tab_draft_with_archive(u64::MAX, u64::MAX, &draft, &name)
            .unwrap();

        let pending = store.list_pending_drafts().unwrap();
        let restored = &pending[0].1;
        let content_file = restored.content_file.as_deref().unwrap();
        assert!(archive_name_len(content_file) <= MAX_ARCHIVE_BASENAME_LENGTH);
        assert!(content_file.ends_with(".md"));
        assert_eq!(restored.source, draft.source);
    }
}
