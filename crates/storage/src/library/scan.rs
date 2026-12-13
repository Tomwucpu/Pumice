//! 目录按需展开（`list_folder`）与文件库递归扫描（`scan_library`）。

use std::{
    cmp::Ordering,
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use super::{
    filter::{FileFilter, is_editable_text, is_hidden, split_name_parts},
    sort::{compare_entry_core, natural_cmp, sort_entries},
    summary::extract_summary,
    types::{FileEntry, LibraryItem, LibraryScanResult},
};
use crate::settings::{SortBy, SortOrder};

pub(super) fn relative_slash(root: &Path, path: &Path) -> String {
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

pub(super) fn should_skip_special_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case("node_modules") || name.eq_ignore_ascii_case(".asar")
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
        let is_dir =
            file_type.is_dir() || (file_type.is_symlink() && meta.as_ref().is_some_and(|m| m.is_dir()));
        let is_file = file_type.is_file()
            || (file_type.is_symlink() && meta.as_ref().is_some_and(|m| m.is_file()));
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
