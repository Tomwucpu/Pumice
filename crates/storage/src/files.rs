//! 文档与草稿的原子读写、SHA-256 校验以及本地 Store。

use std::{
    collections::HashSet,
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{PendingPicture, Settings, normalize_default_extension};

/// 可读草稿归档文件最大保留份数。
pub const MAX_DRAFT_ARCHIVES: usize = 30;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Draft {
    pub path: Option<PathBuf>,
    pub bom: bool,
    pub disk_hash: Option<[u8; 32]>,
    #[serde(default)]
    pub source: String,
    /// 可选指向 `drafts/` 内同名可读原文 `.md` 归档文件；存在时元数据 JSON 免于转义存储整篇正文，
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

    // 将内容校验放在提交之前，避免覆盖已经发现的外部变更。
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
        self.write_draft_archive_inner(archive_name, &draft.source, draft.bom, true)?;
        let meta = Draft {
            path: draft.path.clone(),
            bom: draft.bom,
            disk_hash: draft.disk_hash,
            source: String::new(),
            content_file: Some(archive_name.to_owned()),
            pictures: draft.pictures.clone(),
            caret: draft.caret,
        };
        let path = self.tab_draft_path(window_id, tab_id);
        // 正文归档已完成 `sync_all` 持久化，此处仅原子替换轻量元数据文件避免双次强刷。
        prepare_file_with_sync(&path, &serde_json::to_vec(&meta)?, false)?.persist(&path)?;
        let _ = self.prune_draft_archives(MAX_DRAFT_ARCHIVES);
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
        self.save_tab_draft_with_archive(window_id, tab_id, draft, archive_name)?;
        if !self.is_tab_draft_path(window_id, tab_id, old_path) {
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
            if content_file.is_empty()
                || content_file.contains(['/', '\\'])
                || content_file == "."
                || content_file == ".."
            {
                return None;
            }
            let content_path = self.drafts_dir().join(content_file);
            let bytes = fs::read(&content_path).ok()?;
            let text = if let Some(rest) = bytes.strip_prefix(b"\xef\xbb\xbf") {
                std::str::from_utf8(rest).ok()?.to_owned()
            } else {
                String::from_utf8(bytes).ok()?
            };
            draft.source = text;
        }
        Some(draft)
    }

    /// 启动时收集所有待恢复草稿（包含新版拆分式 `drafts/session-*.json`、旧版内联 `session-*.json` 与遗留 `draft.json`），按修改时间倒序排列。
    pub fn list_pending_drafts(&self) -> Result<Vec<(PathBuf, Draft)>> {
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

    fn write_draft_archive_inner(
        &self,
        archive_name: &str,
        source: &str,
        bom: bool,
        sync: bool,
    ) -> Result<PathBuf> {
        if archive_name.is_empty()
            || archive_name.contains(['/', '\\'])
            || archive_name == "."
            || archive_name == ".."
        {
            bail!("无效的草稿归档文件名：{archive_name}");
        }
        let dir = self.ensure_drafts_dir()?;
        let path = dir.join(archive_name);
        let mut file = tempfile::NamedTempFile::new_in(&dir)
            .with_context(|| format!("无法写入 {}", dir.display()))?;
        if bom {
            file.write_all(b"\xef\xbb\xbf")?;
        }
        file.write_all(source.as_bytes())?;
        if sync {
            file.as_file().sync_all()?;
        }
        file.persist(&path)?;
        Ok(path)
    }

    /// 原子写入可读草稿归档文件并按修改时间淘汰超过 30 份的最旧归档。
    pub fn write_draft_archive(
        &self,
        archive_name: &str,
        source: &str,
        bom: bool,
    ) -> Result<PathBuf> {
        let path = self.write_draft_archive_inner(archive_name, source, bom, true)?;
        self.prune_draft_archives(MAX_DRAFT_ARCHIVES)?;
        Ok(path)
    }

    fn active_draft_content_files(&self) -> HashSet<String> {
        let mut protected = HashSet::new();
        let dir = self.drafts_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return protected;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_session_draft_name(name) {
                continue;
            }
            if let Ok(bytes) = fs::read(&path)
                && let Ok(draft) = serde_json::from_slice::<Draft>(&bytes)
                && let Some(content_file) = draft.content_file
            {
                protected.insert(content_file);
            }
        }
        protected
    }

    fn prune_draft_archives(&self, max_keep: usize) -> Result<()> {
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
        if archives.len() <= max_keep {
            return Ok(());
        }
        let protected = self.active_draft_content_files();
        // 最新修改的排在前面，同时用文件名倒序做同时间戳确定性排序。
        archives.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, name, old_path) in archives.into_iter().skip(max_keep) {
            if !protected.contains(&name) {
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

        // 即使后续写入 35 份新归档，被活跃会话引用的 archive_name 也不得被淘汰。
        for i in 0..35 {
            let name = format!("2026-04-05 较新归档 0001{i:02}.md");
            store
                .write_draft_archive(&name, &format!("归档 {i}"), false)
                .unwrap();
        }
        assert!(store.drafts_dir().join(archive_name).exists());

        // 再放入一份不含 content_file 字段的旧版内联草稿 JSON，校验新旧双兼容恢复。
        let legacy_json = br#"{"path":null,"bom":false,"disk_hash":null,"source":"legacy-inline","pictures":[],"caret":3}"#;
        fs::write(temp.path().join("draft.json"), legacy_json).unwrap();

        let pending = store.list_pending_drafts().unwrap();
        assert_eq!(pending.len(), 2);
        let split_recovered = pending
            .iter()
            .find(|(_, d)| d.content_file.as_deref() == Some(archive_name))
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
        let archive_path = store.drafts_dir().join(archive_name);
        let raw = fs::read(&archive_path).unwrap();
        assert_eq!(disk_hash(&archive_path).unwrap(), Some(digest(&raw)));
    }
}
