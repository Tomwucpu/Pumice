//! Windows 原生 OLE 外部文件/文件夹拖出封装（`IShellItem` + `BHID_DataObject` + `SHDoDragDrop`）。
//!
//! 必须在 GPUI 主 UI 线程（`cx.spawn_in`）且未持有 `AppCell` 借用时调用，
//! 避免 OLE 模态拖放循环重入触发 `BorrowMutError`。

use std::path::Path;

use anyhow::Result;
use gpui::{Pixels, Point, Size};

/// 判定指针离开窗口视口的容差（px），防止贴边拖动时过早交接。
pub const BOUNDARY_MARGIN_PX: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalDragOutcome {
    Copied,
    Linked,
    Cancelled,
}

/// 判断指针是否已越过当前窗口视口边界（越界后无缝切换为系统原生 OLE 拖放）。
pub fn is_outside_viewport(pointer: Point<Pixels>, viewport: Size<Pixels>) -> bool {
    let x = f32::from(pointer.x);
    let y = f32::from(pointer.y);
    let w = f32::from(viewport.width);
    let h = f32::from(viewport.height);
    w > 0.0
        && h > 0.0
        && (x < -BOUNDARY_MARGIN_PX
            || y < -BOUNDARY_MARGIN_PX
            || x > w + BOUNDARY_MARGIN_PX
            || y > h + BOUNDARY_MARGIN_PX)
}

/// 剥离 Win32 长路径前缀（`\\?\` / `\\?\UNC\`），供 `SHCreateItemFromParsingName` 解析。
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

/// 启动系统原生文件/文件夹拖出（仅允许复制与引用，防止误移动源目录文件）。
pub fn start_file_drag(path: &Path) -> Result<ExternalDragOutcome> {
    #[cfg(windows)]
    {
        win32::start_file_drag(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("当前平台不支持系统原生文件拖出")
    }
}

#[cfg(windows)]
mod win32 {
    use std::{mem::ManuallyDrop, path::Path};

    use anyhow::{Context as _, Result};
    use windows::{
        Win32::{
            Foundation::{E_INVALIDARG, GlobalFree, HGLOBAL},
            System::{
                Com::{
                    FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC,
                    IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
                },
                Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
                Ole::{
                    CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_LINK, IDropSource, ReleaseStgMedium,
                },
            },
            UI::{
                Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_LBUTTON},
                Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName, SHDoDragDrop},
            },
        },
        core::{BOOL, HRESULT, HSTRING, Ref, implement},
    };

    use super::{ExternalDragOutcome, strip_verbatim_prefix};

    /// 包装 Shell `IDataObject`，确保 `CF_HDROP` 返回的 `TYMED_HGLOBAL` 始终为 `GMEM_MOVEABLE`。
    ///
    /// `IShellItem::BindToHandler(BHID_DataObject)` 在进程内返回的 `CF_HDROP` 句柄采用 `GMEM_FIXED`
    /// 直接指针；而 GPUI 0.2.2 的 `WindowsDragDropHandler::DragEnter` 存在上游缺陷，会对
    /// `STGMEDIUM.u.hGlobal` 解引用一次（`*(hGlobal as *mut HDROP)`）再传给 `DragQueryFileW`。
    /// 当拖出后光标经过当前进程内任意 Pumice 窗口时，`GMEM_FIXED` 被解引用会得到 `DROPFILES.pFiles`
    /// （`0x14`）并在 `windows.storage.dll` 触发 `STATUS_ACCESS_VIOLATION`。
    /// 转为 `GMEM_MOVEABLE` 后，标准调用方（`DragQueryFileW(h)`）与 GPUI 0.2.2（`DragQueryFileW(*h)`）
    /// 均能安全读取文件路径。
    #[implement(IDataObject)]
    struct MoveableHdropDataObject(IDataObject);

    fn clone_hglobal_as_moveable(src: HGLOBAL) -> Option<HGLOBAL> {
        if src.is_invalid() {
            return None;
        }
        let size = unsafe { GlobalSize(src) };
        if size == 0 {
            return None;
        }
        let src_ptr = unsafe { GlobalLock(src) };
        if src_ptr.is_null() {
            return None;
        }
        let dst = match unsafe { GlobalAlloc(GMEM_MOVEABLE, size) } {
            Ok(h) => h,
            Err(_) => {
                let _ = unsafe { GlobalUnlock(src) };
                return None;
            }
        };
        let dst_ptr = unsafe { GlobalLock(dst) };
        if dst_ptr.is_null() {
            let _ = unsafe { GlobalFree(Some(dst)) };
            let _ = unsafe { GlobalUnlock(src) };
            return None;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(src_ptr.cast::<u8>(), dst_ptr.cast::<u8>(), size);
            let _ = GlobalUnlock(dst);
            let _ = GlobalUnlock(src);
        }
        Some(dst)
    }

    #[allow(non_snake_case)]
    impl IDataObject_Impl for MoveableHdropDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            if pformatetcin.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let mut medium = unsafe { self.0.GetData(pformatetcin) }?;
            let is_hdrop_hglobal = unsafe { (*pformatetcin).cfFormat == CF_HDROP.0 }
                && medium.tymed == TYMED_HGLOBAL.0 as u32;
            if is_hdrop_hglobal {
                let src = unsafe { medium.u.hGlobal };
                if let Some(moveable) = clone_hglobal_as_moveable(src) {
                    unsafe { ReleaseStgMedium(&mut medium) };
                    return Ok(STGMEDIUM {
                        tymed: TYMED_HGLOBAL.0 as u32,
                        u: STGMEDIUM_0 { hGlobal: moveable },
                        pUnkForRelease: ManuallyDrop::new(None),
                    });
                }
            }
            Ok(medium)
        }

        fn GetDataHere(
            &self,
            pformatetc: *const FORMATETC,
            pmedium: *mut STGMEDIUM,
        ) -> windows::core::Result<()> {
            unsafe { self.0.GetDataHere(pformatetc, pmedium) }
        }

        fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
            unsafe { self.0.QueryGetData(pformatetc) }
        }

        fn GetCanonicalFormatEtc(
            &self,
            pformatectin: *const FORMATETC,
            pformatetcout: *mut FORMATETC,
        ) -> HRESULT {
            unsafe { self.0.GetCanonicalFormatEtc(pformatectin, pformatetcout) }
        }

        fn SetData(
            &self,
            pformatetc: *const FORMATETC,
            pmedium: *const STGMEDIUM,
            frelease: BOOL,
        ) -> windows::core::Result<()> {
            unsafe { self.0.SetData(pformatetc, pmedium, frelease.as_bool()) }
        }

        fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
            unsafe { self.0.EnumFormatEtc(dwdirection) }
        }

        fn DAdvise(
            &self,
            pformatetc: *const FORMATETC,
            advf: u32,
            padvsink: Ref<'_, IAdviseSink>,
        ) -> windows::core::Result<u32> {
            unsafe { self.0.DAdvise(pformatetc, advf, padvsink.as_ref()) }
        }

        fn DUnadvise(&self, dwconnection: u32) -> windows::core::Result<()> {
            unsafe { self.0.DUnadvise(dwconnection) }
        }

        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            unsafe { self.0.EnumDAdvise() }
        }
    }

    pub(super) fn create_drag_data_object(path: &Path) -> Result<IDataObject> {
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let clean = strip_verbatim_prefix(&abs);
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(&HSTRING::from(clean), None) }
            .context("创建系统文件拖放条目失败")?;
        let raw: IDataObject = unsafe { item.BindToHandler(None, &BHID_DataObject) }
            .context("绑定系统文件数据对象失败")?;
        Ok(MoveableHdropDataObject(raw).into())
    }

    pub(super) fn start_file_drag(path: &Path) -> Result<ExternalDragOutcome> {
        // 若异步排程瞬间左键已松开，直接取消而不启动空拖放。
        if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0 {
            return Ok(ExternalDragOutcome::Cancelled);
        }

        let data_object = create_drag_data_object(path)?;

        // 释放 GPUI 在 WM_LBUTTONDOWN 持有的鼠标捕获，使 OLE 拖放循环正常接管。
        let _ = unsafe { ReleaseCapture() };

        let effect = unsafe {
            SHDoDragDrop(
                None,
                &data_object,
                None::<&IDropSource>,
                DROPEFFECT_COPY | DROPEFFECT_LINK,
            )
        }
        .context("执行 Windows 原生拖放失败")?;

        if effect.contains(DROPEFFECT_COPY) {
            Ok(ExternalDragOutcome::Copied)
        } else if effect.contains(DROPEFFECT_LINK) {
            Ok(ExternalDragOutcome::Linked)
        } else {
            Ok(ExternalDragOutcome::Cancelled)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui::{point, px, size};

    use super::{is_outside_viewport, strip_verbatim_prefix};

    #[test]
    fn detects_viewport_exit_with_edge_margin() {
        let vp = size(px(1200.), px(800.));
        assert!(!is_outside_viewport(point(px(0.), px(0.)), vp));
        assert!(!is_outside_viewport(point(px(-1.5), px(400.)), vp));
        assert!(!is_outside_viewport(point(px(1201.5), px(400.)), vp));
        assert!(!is_outside_viewport(point(px(600.), px(801.5)), vp));

        assert!(is_outside_viewport(point(px(-3.), px(400.)), vp));
        assert!(is_outside_viewport(point(px(1203.), px(400.)), vp));
        assert!(is_outside_viewport(point(px(600.), px(-3.)), vp));
        assert!(is_outside_viewport(point(px(600.), px(803.)), vp));

        // 未测量视口不误判越界。
        assert!(!is_outside_viewport(
            point(px(-10.), px(-10.)),
            size(px(0.), px(0.))
        ));
    }

    #[test]
    fn strips_verbatim_prefixes_for_shell_parsing() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\E:\Notes\doc.md")),
            r"E:\Notes\doc.md"
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\nas\docs\a.md")),
            r"\\nas\docs\a.md"
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"E:\Notes\doc.md")),
            r"E:\Notes\doc.md"
        );
    }

    #[cfg(windows)]
    #[test]
    fn cf_hdrop_hglobal_is_safe_for_both_standard_and_gpui_deref() {
        use windows::Win32::{
            System::{
                Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL},
                Ole::{CF_HDROP, OleInitialize, ReleaseStgMedium},
            },
            UI::Shell::{DragQueryFileW, HDROP},
        };

        let _ = unsafe { OleInitialize(None) };
        let exe = std::env::current_exe().expect("获取测试可执行文件路径失败");
        let data_object = super::win32::create_drag_data_object(&exe).expect("创建数据对象失败");
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let mut medium = unsafe { data_object.GetData(&format) }.expect("读取 CF_HDROP 失败");
        let raw_hglobal = unsafe { medium.u.hGlobal };
        assert!(!raw_hglobal.is_invalid());

        let read_first = |hdrop: HDROP| -> String {
            let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) };
            assert_eq!(count, 1);
            let len = unsafe { DragQueryFileW(hdrop, 0, None) } as usize;
            let mut buf = vec![0u16; len + 1];
            let copied = unsafe { DragQueryFileW(hdrop, 0, Some(&mut buf)) } as usize;
            String::from_utf16_lossy(&buf[..copied])
        };

        // 标准外部目标（Antigravity / VS Code / Explorer）直接把 HGLOBAL 当 HDROP 使用。
        let standard_path = read_first(HDROP(raw_hglobal.0));
        // GPUI 0.2.2 进程内 DragEnter 会先解引用一次 HGLOBAL。
        let gpui_deref_hdrop = unsafe { *(raw_hglobal.0 as *const HDROP) };
        let gpui_path = read_first(gpui_deref_hdrop);

        let expected = super::strip_verbatim_prefix(&exe);
        assert!(standard_path.eq_ignore_ascii_case(&expected));
        assert!(gpui_path.eq_ignore_ascii_case(&expected));

        unsafe { ReleaseStgMedium(&mut medium) };
    }
}
