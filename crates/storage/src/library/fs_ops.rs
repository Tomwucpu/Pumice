//! 文件与目录 CRUD、重命名、复制、移动冲突处理、回收站及 Windows 资源管理器集成。

use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};

use super::{filter::split_name_parts, types::MoveConflict};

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
    create_file_with_ext(dir, name, "md")
}

/// 在指定目录下创建新文件；若无扩展名则自动补充规范化后的 `.{default_ext}`。
pub fn create_file_with_ext(dir: &Path, name: &str, default_ext: &str) -> Result<PathBuf> {
    let mut valid = validate_entry_name(name)?;
    if !valid.contains('.') {
        let ext = crate::normalize_default_extension(default_ext);
        valid.push('.');
        valid.push_str(&ext);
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

/// 生成不冲突的副本路径：`name (copy).ext` / `name (copy 2).ext`。
pub fn next_available_copy_path(target_dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    let (stem, ext) = split_name_parts(name, is_dir);
    let mut candidate = target_dir.join(format!("{stem} (copy){ext}"));
    let mut n = 2usize;
    while candidate.exists() {
        candidate = target_dir.join(format!("{stem} (copy {n}){ext}"));
        n += 1;
    }
    candidate
}

/// 创建同目录文件副本，按 `name (copy).ext` / `name (copy 2).ext` 命名。
pub fn duplicate_file(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("找不到父目录")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("无效文件名")?;
    let candidate = next_available_copy_path(parent, name, false);
    fs::copy(path, &candidate).with_context(|| format!("创建副本失败：{}", path.display()))?;
    Ok(candidate)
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
                dest = next_available_copy_path(target_dir, name, from.is_dir());
            }
            MoveConflict::Replace => {
                trash::delete(&dest)
                    .with_context(|| format!("无法替换已有项目：{}", dest.display()))?;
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

/// 在 Windows 资源管理器中定位并选中指定文件或目录（仅 Windows 平台可用）。
#[cfg(windows)]
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .with_context(|| format!("无法打开资源管理器定位 {}", path.display()))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn reveal_in_explorer(_path: &Path) -> Result<()> {
    bail!("当前平台不支持资源管理器定位")
}

/// 使用系统默认关联程序打开不可编辑的外部文件（仅 Windows 平台可用）。
#[cfg(windows)]
pub fn open_with_default_app(path: &Path) -> Result<()> {
    Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .with_context(|| format!("无法使用默认程序打开 {}", path.display()))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn open_with_default_app(_path: &Path) -> Result<()> {
    bail!("当前平台不支持默认程序打开")
}

/// 在 Windows 资源管理器中直接打开指定文件夹（仅 Windows 平台可用）。
#[cfg(windows)]
pub fn open_folder_in_explorer(path: &Path) -> Result<()> {
    Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .with_context(|| format!("无法打开文件夹 {}", path.display()))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn open_folder_in_explorer(_path: &Path) -> Result<()> {
    bail!("当前平台不支持打开文件夹")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_path_dedup_increments_suffix_for_files_and_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let first = next_available_copy_path(temp.path(), "note.md", false);
        assert_eq!(first.file_name().unwrap(), "note (copy).md");
        fs::write(&first, "").unwrap();

        let second = next_available_copy_path(temp.path(), "note.md", false);
        assert_eq!(second.file_name().unwrap(), "note (copy 2).md");

        let dir_first = next_available_copy_path(temp.path(), "folder.v1", true);
        assert_eq!(dir_first.file_name().unwrap(), "folder.v1 (copy)");
    }

    #[test]
    fn create_file_with_ext_applies_default_or_preserves_explicit_ext() {
        let temp = tempfile::tempdir().unwrap();
        let a = create_file_with_ext(temp.path(), "日志", "markdown").unwrap();
        assert_eq!(a.file_name().unwrap(), "日志.markdown");

        let b = create_file_with_ext(temp.path(), "说明.txt", "markdown").unwrap();
        assert_eq!(b.file_name().unwrap(), "说明.txt");

        let c = create_file_with_ext(temp.path(), "回退", "   ").unwrap();
        assert_eq!(c.file_name().unwrap(), "回退.md");
    }
}
