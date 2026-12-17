//! 基于 Windows 原生 COM（`IFileOpenDialog` / `IFileSaveDialog`）的文件与文件夹选择弹窗封装。
//!
//! 必须在 GPUI 主 UI 线程（`cx.spawn_in` / `foreground_executor`）且未持有 `AppCell` 借用时调用，
//! 避免 Win32 模态消息循环重入触发 `BorrowMutError` 或跨线程 `HWND` 挂载崩溃。

use std::path::{Path, PathBuf};

use anyhow::Result;
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// 可安全跨异步闭包边界传递的父窗口句柄包装。
#[derive(Clone, Copy, Debug)]
pub struct ParentHwnd(pub isize);

/// 从 GPUI `Window` 提取 Win32 原生窗口句柄（非 Windows 平台返回 `None`）。
pub fn parent_hwnd(window: &Window) -> Option<ParentHwnd> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(ParentHwnd(handle.hwnd.get())),
        _ => None,
    }
}

/// 文件选择弹窗的扩展名过滤器条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFilter {
    pub label: String,
    pub extensions: Vec<String>,
}

impl FileFilter {
    pub fn new(label: impl Into<String>, extensions: &[&str]) -> Self {
        Self {
            label: label.into(),
            extensions: extensions.iter().map(|ext| (*ext).to_owned()).collect(),
        }
    }
}

/// 打开文件弹窗配置。
#[derive(Clone, Debug, Default)]
pub struct OpenFileOptions {
    pub title: Option<String>,
    pub filters: Vec<FileFilter>,
    pub directory: Option<PathBuf>,
}

/// 选择文件夹弹窗配置。
#[derive(Clone, Debug, Default)]
pub struct PickFolderOptions {
    pub title: Option<String>,
    pub directory: Option<PathBuf>,
}

/// 另存为弹窗配置。
#[derive(Clone, Debug, Default)]
pub struct SaveFileOptions {
    pub title: Option<String>,
    pub filters: Vec<FileFilter>,
    pub directory: Option<PathBuf>,
    pub file_name: Option<String>,
    pub default_extension: Option<String>,
}

/// 将扩展名列表规范化为 Windows `COMDLG_FILTERSPEC::pszSpec` 格式（如 `*.md;*.txt` 或 `*.*`）。
fn format_filter_pattern(extensions: &[String]) -> String {
    let parts: Vec<String> = extensions
        .iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            if trimmed == "*" || trimmed == "*.*" {
                return Some("*.*".to_owned());
            }
            let ext = trimmed.trim_start_matches("*.").trim_start_matches('.');
            if ext.is_empty() {
                None
            } else {
                Some(format!("*.{ext}"))
            }
        })
        .collect();
    if parts.is_empty() {
        "*.*".to_owned()
    } else {
        parts.join(";")
    }
}

/// 剥离 Win32 长路径前缀（`\\?\` / `\\?\UNC\`），便于 `SHCreateItemFromParsingName` 与地址栏展示。
fn strip_verbatim_prefix(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.into_owned()
    }
}

/// 弹出“打开单个文件”系统对话框；用户取消返回 `Ok(None)`。
pub fn pick_file(parent: Option<ParentHwnd>, options: OpenFileOptions) -> Result<Option<PathBuf>> {
    #[cfg(windows)]
    {
        win32::pick_file(parent, options)
    }
    #[cfg(not(windows))]
    {
        let _ = (parent, options);
        anyhow::bail!("当前平台不支持原生文件选择对话框")
    }
}

/// 弹出“选择文件夹”系统对话框；用户取消返回 `Ok(None)`。
pub fn pick_folder(
    parent: Option<ParentHwnd>,
    options: PickFolderOptions,
) -> Result<Option<PathBuf>> {
    #[cfg(windows)]
    {
        win32::pick_folder(parent, options)
    }
    #[cfg(not(windows))]
    {
        let _ = (parent, options);
        anyhow::bail!("当前平台不支持原生文件夹选择对话框")
    }
}

/// 弹出“另存为”系统对话框；用户取消返回 `Ok(None)`。
pub fn save_file(parent: Option<ParentHwnd>, options: SaveFileOptions) -> Result<Option<PathBuf>> {
    #[cfg(windows)]
    {
        win32::save_file(parent, options)
    }
    #[cfg(not(windows))]
    {
        let _ = (parent, options);
        anyhow::bail!("当前平台不支持原生保存文件对话框")
    }
}

#[cfg(windows)]
mod win32 {
    use std::path::{Path, PathBuf};

    use anyhow::{Context as _, Result};
    use windows::{
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND, RPC_E_CHANGED_MODE},
            System::Com::{
                CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize,
            },
            UI::Shell::{
                Common::COMDLG_FILTERSPEC, FILEOPENDIALOGOPTIONS, FOS_FILEMUSTEXIST,
                FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_NOREADONLYRETURN, FOS_OVERWRITEPROMPT,
                FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog,
                IFileOpenDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName,
                SIGDN_FILESYSPATH,
            },
        },
        core::{HRESULT, HSTRING, Interface as _, PCWSTR},
    };

    use super::{
        FileFilter, OpenFileOptions, ParentHwnd, PickFolderOptions, SaveFileOptions,
        format_filter_pattern, strip_verbatim_prefix,
    };

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        /// 确保当前线程处于 STA 套间；GPUI 主线程已调用 `OleInitialize`，此处保持同套间模型。
        fn enter_sta() -> Result<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr.is_ok() {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(windows::core::Error::from(hr)).context("初始化 Windows COM 失败")
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn to_hwnd(parent: Option<ParentHwnd>) -> Option<HWND> {
        parent.map(|ParentHwnd(raw)| HWND(raw as *mut _))
    }

    fn is_cancelled(err: &windows::core::Error) -> bool {
        err.code() == HRESULT::from_win32(ERROR_CANCELLED.0)
    }

    fn set_initial_folder(dialog: &IFileDialog, directory: Option<&Path>) {
        let Some(dir) = directory.filter(|d| !d.as_os_str().is_empty()) else {
            return;
        };
        let clean = strip_verbatim_prefix(dir);
        let item: windows::core::Result<IShellItem> =
            unsafe { SHCreateItemFromParsingName(&HSTRING::from(clean), None) };
        if let Ok(item) = item {
            unsafe {
                let _ = dialog.SetFolder(&item);
            }
        }
    }

    fn build_filter_strings(filters: &[FileFilter]) -> Vec<(HSTRING, HSTRING)> {
        if filters.is_empty() {
            return vec![(HSTRING::from("所有文件"), HSTRING::from("*.*"))];
        }
        filters
            .iter()
            .map(|f| {
                let pattern = format_filter_pattern(&f.extensions);
                (HSTRING::from(f.label.as_str()), HSTRING::from(pattern))
            })
            .collect()
    }

    fn run_modal_dialog(
        dialog: &IFileDialog,
        parent: Option<ParentHwnd>,
        add_flags: FILEOPENDIALOGOPTIONS,
        title: Option<&str>,
        directory: Option<&Path>,
        filters: Option<&[FileFilter]>,
        file_name: Option<&str>,
        default_extension: Option<&str>,
    ) -> Result<Option<PathBuf>> {
        unsafe {
            let current = dialog.GetOptions().context("读取文件对话框选项失败")?;
            dialog
                .SetOptions(current | add_flags)
                .context("设置文件对话框选项失败")?;

            if let Some(title) = title.filter(|t| !t.is_empty()) {
                dialog
                    .SetTitle(&HSTRING::from(title))
                    .context("设置文件对话框标题失败")?;
            }

            set_initial_folder(dialog, directory);

            if let Some(ext) = default_extension.filter(|e| !e.is_empty()) {
                let clean = ext.trim_start_matches('.');
                if !clean.is_empty() {
                    dialog
                        .SetDefaultExtension(&HSTRING::from(clean))
                        .context("设置默认扩展名失败")?;
                }
            }

            if let Some(name) = file_name.filter(|n| !n.is_empty()) {
                dialog
                    .SetFileName(&HSTRING::from(name))
                    .context("设置默认文件名失败")?;
            }

            // 保持 HSTRING 切片生命周期覆盖 SetFileTypes 与 Show 全过程。
            let owned_filters = filters.map(build_filter_strings);
            let specs: Option<Vec<COMDLG_FILTERSPEC>> = owned_filters.as_ref().map(|pairs| {
                pairs
                    .iter()
                    .map(|(label, pattern)| COMDLG_FILTERSPEC {
                        pszName: PCWSTR::from_raw(label.as_ptr()),
                        pszSpec: PCWSTR::from_raw(pattern.as_ptr()),
                    })
                    .collect()
            });
            if let Some(specs) = specs.as_deref() {
                dialog
                    .SetFileTypes(specs)
                    .context("设置文件类型过滤器失败")?;
            }

            if let Err(err) = dialog.Show(to_hwnd(parent)) {
                if is_cancelled(&err) {
                    return Ok(None);
                }
                return Err(err).context("显示系统文件对话框失败");
            }

            let item = dialog.GetResult().context("读取所选路径失败")?;
            let pwstr = item
                .GetDisplayName(SIGDN_FILESYSPATH)
                .context("获取文件系统路径失败")?;
            let path_str = pwstr.to_string();
            CoTaskMemFree(Some(pwstr.0 as _));
            let path_str = path_str.context("解码所选路径 UTF-16 失败")?;
            Ok(Some(PathBuf::from(path_str)))
        }
    }

    pub(super) fn pick_file(
        parent: Option<ParentHwnd>,
        options: OpenFileOptions,
    ) -> Result<Option<PathBuf>> {
        let _com = ComGuard::enter_sta()?;
        let dialog: IFileOpenDialog = unsafe {
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)
                .context("创建系统打开文件对话框失败")?
        };
        let base: IFileDialog = dialog.cast()?;
        let flags = FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST;
        run_modal_dialog(
            &base,
            parent,
            flags,
            options.title.as_deref(),
            options.directory.as_deref(),
            Some(&options.filters),
            None,
            None,
        )
    }

    pub(super) fn pick_folder(
        parent: Option<ParentHwnd>,
        options: PickFolderOptions,
    ) -> Result<Option<PathBuf>> {
        let _com = ComGuard::enter_sta()?;
        let dialog: IFileOpenDialog = unsafe {
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)
                .context("创建系统选择文件夹对话框失败")?
        };
        let base: IFileDialog = dialog.cast()?;
        let flags = FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_PATHMUSTEXIST;
        run_modal_dialog(
            &base,
            parent,
            flags,
            options.title.as_deref(),
            options.directory.as_deref(),
            None,
            None,
            None,
        )
    }

    pub(super) fn save_file(
        parent: Option<ParentHwnd>,
        options: SaveFileOptions,
    ) -> Result<Option<PathBuf>> {
        let _com = ComGuard::enter_sta()?;
        let dialog: IFileSaveDialog = unsafe {
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL)
                .context("创建系统保存文件对话框失败")?
        };
        let base: IFileDialog = dialog.cast()?;
        let flags = FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST | FOS_NOREADONLYRETURN | FOS_NOCHANGEDIR;
        run_modal_dialog(
            &base,
            parent,
            flags,
            options.title.as_deref(),
            options.directory.as_deref(),
            Some(&options.filters),
            options.file_name.as_deref(),
            options.default_extension.as_deref(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{format_filter_pattern, strip_verbatim_prefix};

    #[test]
    fn filter_patterns_normalize_wildcards_and_extensions() {
        assert_eq!(format_filter_pattern(&["*".into()]), "*.*");
        assert_eq!(format_filter_pattern(&["*.*".into()]), "*.*");
        assert_eq!(
            format_filter_pattern(&["md".into(), ".markdown".into(), "*.txt".into()]),
            "*.md;*.markdown;*.txt"
        );
        assert_eq!(format_filter_pattern(&[]), "*.*");
    }

    #[test]
    fn strips_win32_verbatim_prefixes() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Notes\test.md")),
            r"C:\Notes\test.md"
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\notes")),
            r"\\server\share\notes"
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"D:\Workspace\Pumice")),
            r"D:\Workspace\Pumice"
        );
    }
}
