//! Windows 原生自定义 OLE `IDropTarget` 接收器（支持浏览器、资源管理器与第三方桌面软件跨进程拖放）。
//!
//! 在 `Workspace::new` 中通过 `RevokeDragDrop` + `RegisterDragDrop` 替换 GPUI 0.2.2 默认处理器：
//! - 根治 GPUI `CF_HDROP` 双重解引用缺陷；
//! - 支持 `CF_HDROP`、`CF_HTML`、`FileGroupDescriptorW`+`FileContents`、内存位图（`PNG`/`GIF`/`JFIF`/`WebP`/`SVG`/`CF_DIBV5`/`CF_DIB`）、`UniformResourceLocatorW`、`CF_UNICODETEXT`；
//! - 通过内部 `AsyncQueue` 异步投递事件至 GPUI 前台任务，彻底杜绝 COM 回调重入 `AppCell`。

use std::{
    collections::VecDeque,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

use anyhow::Result;
use gpui::{Pixels, Point, Window};

use super::clipboard::CfHtmlData;

/// 单个虚拟文件（`FileContents`）体积上限（32 MiB）。
pub const MAX_VIRTUAL_FILE_BYTES: usize = 32 * 1024 * 1024;
/// 单次拖放最多提取的虚拟文件数量。
pub const MAX_VIRTUAL_FILES: usize = 32;

/// 从 `FileGroupDescriptorW` + `FileContents` 提取的虚拟文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// 从内存拖放格式提取的原始图片字节及目标扩展名。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedImageBytes {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
}

/// 一次 Windows OLE `Drop` 同步采集的纯 Rust 载荷快照。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OleDropPayload {
    pub files: Vec<PathBuf>,
    pub html: Option<CfHtmlData>,
    pub virtual_files: Vec<VirtualFile>,
    pub image_bytes: Option<DroppedImageBytes>,
    pub url: Option<String>,
    pub text: Option<String>,
}

impl OleDropPayload {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.html.is_none()
            && self.virtual_files.is_empty()
            && self.image_bytes.is_none()
            && self.url.is_none()
            && self.text.is_none()
    }
}

/// 投递给 GPUI 主线程消费的拖放事件。
#[derive(Clone, Debug)]
pub enum OleDropEvent {
    Enter {
        position: Point<Pixels>,
    },
    Over {
        position: Point<Pixels>,
    },
    Leave,
    Drop {
        position: Point<Pixels>,
        payload: OleDropPayload,
    },
}

struct QueueState {
    events: VecDeque<OleDropEvent>,
    waker: Option<Waker>,
    closed: bool,
}

#[derive(Clone)]
struct OleDropSender {
    state: Arc<Mutex<QueueState>>,
}

impl OleDropSender {
    fn send(&self, event: OleDropEvent) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return;
        }
        // 连续高频 Over 事件仅保留最新坐标，避免堆积拖慢 UI 线程。
        if matches!(event, OleDropEvent::Over { .. })
            && matches!(guard.events.back(), Some(OleDropEvent::Over { .. }))
        {
            guard.events.pop_back();
        }
        guard.events.push_back(event);
        if let Some(waker) = guard.waker.take() {
            waker.wake();
        }
    }
}

impl Drop for OleDropSender {
    fn drop(&mut self) {
        // 当只剩最后一个 Sender 引用（即 Receiver 外的全部发送端释放）时唤醒等待者。
        if Arc::strong_count(&self.state) <= 2 {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            if let Some(waker) = guard.waker.take() {
                waker.wake();
            }
        }
    }
}

/// GPUI 前台异步消费端，用于逐条接收 `OleDropEvent`。
pub struct OleDropReceiver {
    state: Arc<Mutex<QueueState>>,
}

impl OleDropReceiver {
    pub fn recv(&self) -> OleDropRecvFuture<'_> {
        OleDropRecvFuture { state: &self.state }
    }
}

pub struct OleDropRecvFuture<'a> {
    state: &'a Arc<Mutex<QueueState>>,
}

impl Future for OleDropRecvFuture<'_> {
    type Output = Option<OleDropEvent>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(event) = guard.events.pop_front() {
            Poll::Ready(Some(event))
        } else if guard.closed {
            Poll::Ready(None)
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

fn create_channel() -> (OleDropSender, OleDropReceiver) {
    let state = Arc::new(Mutex::new(QueueState {
        events: VecDeque::new(),
        waker: None,
        closed: false,
    }));
    (
        OleDropSender {
            state: state.clone(),
        },
        OleDropReceiver { state },
    )
}

/// 在指定 GPUI 窗口上安装自定义 Win32 `IDropTarget`（含 `IDropTargetHelper` 缩略图提示）。
pub fn install_drop_target(window: &Window) -> Result<OleDropReceiver> {
    #[cfg(windows)]
    {
        win32::install_drop_target(window)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        let (_tx, rx) = create_channel();
        Ok(rx)
    }
}

#[cfg(windows)]
mod win32 {
    use std::{
        ffi::c_void,
        ptr,
        sync::atomic::{AtomicBool, Ordering},
    };

    use anyhow::{Context, Result, bail};
    use gpui::{Pixels, Point, Window, point, px};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::{
        Win32::{
            Foundation::{HWND, POINT, POINTL},
            Graphics::Gdi::ScreenToClient,
            System::{
                Com::{
                    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC,
                    IDataObject, IStream, STGMEDIUM, TYMED_HGLOBAL, TYMED_ISTREAM,
                },
                Memory::{GlobalLock, GlobalSize, GlobalUnlock},
                Ole::{
                    CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY,
                    DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
                    ReleaseStgMedium, RevokeDragDrop,
                },
                SystemServices::MODIFIERKEYS_FLAGS,
            },
            UI::Shell::{
                CLSID_DragDropHelper, FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORW,
                FILEGROUPDESCRIPTORW, IDropTargetHelper,
            },
        },
        core::{Ref, implement},
    };

    use super::{
        DroppedImageBytes, MAX_VIRTUAL_FILE_BYTES, MAX_VIRTUAL_FILES, OleDropEvent, OleDropPayload,
        OleDropReceiver, OleDropSender, VirtualFile, create_channel,
    };
    use crate::ui::clipboard::{
        decode_dib_to_png, decode_utf16_nul, parse_cf_html, read_hdrop_paths, read_hglobal_bytes,
        register_clipboard_format,
    };

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
    }

    #[derive(Clone, Copy)]
    struct DropFormats {
        html: u16,
        file_group_desc_w: u16,
        file_contents: u16,
        url_w: u16,
        url_a: u16,
        png: u16,
        gif: u16,
        jfif: u16,
        webp: u16,
        svg: u16,
    }

    impl DropFormats {
        fn register() -> Self {
            let reg = |name: &str| register_clipboard_format(name).unwrap_or(0) as u16;
            Self {
                html: reg("HTML Format"),
                file_group_desc_w: reg("FileGroupDescriptorW"),
                file_contents: reg("FileContents"),
                url_w: reg("UniformResourceLocatorW"),
                url_a: reg("UniformResourceLocator"),
                png: reg("PNG"),
                gif: reg("GIF"),
                jfif: reg("JFIF"),
                webp: reg("image/webp"),
                svg: reg("image/svg+xml"),
            }
        }
    }

    #[implement(IDropTarget)]
    struct PumiceDropTarget {
        hwnd: HWND,
        sender: OleDropSender,
        helper: Option<IDropTargetHelper>,
        accepted: AtomicBool,
        formats: DropFormats,
    }

    fn format_etc(cf: u16, lindex: i32, tymed: u32) -> FORMATETC {
        FORMATETC {
            cfFormat: cf,
            ptd: ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex,
            tymed,
        }
    }

    fn screen_to_logical(hwnd: HWND, pt: &POINTL) -> Point<Pixels> {
        let mut client = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut client);
        }
        let dpi = unsafe { GetDpiForWindow(hwnd.0) };
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
        point(px(client.x as f32 / scale), px(client.y as f32 / scale))
    }

    fn has_format(data: &IDataObject, cf: u16, tymed: u32) -> bool {
        if cf == 0 {
            return false;
        }
        let fe = format_etc(cf, -1, tymed);
        unsafe { data.QueryGetData(&fe) }.is_ok()
    }

    fn probe_supported(data: &IDataObject, f: &DropFormats) -> bool {
        let hglobal = TYMED_HGLOBAL.0 as u32;
        for cf in [
            CF_HDROP.0,
            f.html,
            f.file_group_desc_w,
            f.png,
            f.gif,
            f.jfif,
            f.webp,
            f.svg,
            CF_DIBV5.0,
            CF_DIB.0,
            f.url_w,
            f.url_a,
            CF_UNICODETEXT.0,
        ] {
            if has_format(data, cf, hglobal) {
                return true;
            }
        }
        false
    }

    fn get_hglobal_bytes(data: &IDataObject, cf: u16, max_bytes: usize) -> Option<Vec<u8>> {
        if cf == 0 {
            return None;
        }
        let fe = format_etc(cf, -1, TYMED_HGLOBAL.0 as u32);
        let mut medium = unsafe { data.GetData(&fe) }.ok()?;
        let out = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let h = unsafe { medium.u.hGlobal };
            read_hglobal_bytes(h, max_bytes)
        } else {
            None
        };
        unsafe { ReleaseStgMedium(&mut medium) };
        out
    }

    fn read_stream_bounded(stream: &IStream, max_bytes: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read)) };
            if hr.is_err() {
                return None;
            }
            if read == 0 {
                break;
            }
            let next_len = out.len().saturating_add(read as usize);
            if next_len > max_bytes {
                return None;
            }
            out.extend_from_slice(&buf[..read as usize]);
        }
        Some(out)
    }

    fn extract_virtual_files(data: &IDataObject, f: &DropFormats) -> Vec<VirtualFile> {
        if f.file_group_desc_w == 0 || f.file_contents == 0 {
            return Vec::new();
        }
        let fe = format_etc(f.file_group_desc_w, -1, TYMED_HGLOBAL.0 as u32);
        let Ok(mut medium) = (unsafe { data.GetData(&fe) }) else {
            return Vec::new();
        };

        let mut descriptors: Vec<(usize, String)> = Vec::new();
        if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let h = unsafe { medium.u.hGlobal };
            if !h.is_invalid() {
                let total_size = unsafe { GlobalSize(h) };
                let ptr = unsafe { GlobalLock(h) };
                if !ptr.is_null() && total_size >= size_of::<u32>() {
                    let header = ptr.cast::<FILEGROUPDESCRIPTORW>();
                    let count = unsafe { (*header).cItems } as usize;
                    let fgd_offset = std::mem::offset_of!(FILEGROUPDESCRIPTORW, fgd);
                    let max_by_size = total_size
                        .saturating_sub(fgd_offset)
                        / size_of::<FILEDESCRIPTORW>();
                    let safe_count = count.min(max_by_size).min(MAX_VIRTUAL_FILES);
                    let items = unsafe {
                        std::slice::from_raw_parts(
                            ptr.cast::<u8>()
                                .add(fgd_offset)
                                .cast::<FILEDESCRIPTORW>(),
                            safe_count,
                        )
                    };
                    for (idx, desc) in items.iter().enumerate() {
                        // 跳过目录条目（FILE_ATTRIBUTE_DIRECTORY = 0x10）。
                        if (desc.dwFlags & FD_ATTRIBUTES.0 as u32) != 0
                            && (desc.dwFileAttributes & 0x10) != 0
                        {
                            continue;
                        }
                        // 已知大小超限时提前跳过，避免读取巨型流。
                        if (desc.dwFlags & FD_FILESIZE.0 as u32) != 0 {
                            let declared =
                                (u64::from(desc.nFileSizeHigh) << 32) | u64::from(desc.nFileSizeLow);
                            if declared > MAX_VIRTUAL_FILE_BYTES as u64 {
                                continue;
                            }
                        }
                        let name_units = desc.cFileName;
                        let nul = name_units
                            .iter()
                            .position(|&u| u == 0)
                            .unwrap_or(name_units.len());
                        let name = String::from_utf16_lossy(&name_units[..nul]);
                        if !name.trim().is_empty() {
                            descriptors.push((idx, name));
                        }
                    }
                    let _ = unsafe { GlobalUnlock(h) };
                }
            }
        }
        unsafe { ReleaseStgMedium(&mut medium) };

        let mut files = Vec::new();
        for (idx, name) in descriptors {
            let content_fe = format_etc(
                f.file_contents,
                idx as i32,
                (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0) as u32,
            );
            let Ok(mut content_med) = (unsafe { data.GetData(&content_fe) }) else {
                continue;
            };
            let bytes = extract_medium_bytes(&content_med, MAX_VIRTUAL_FILE_BYTES);
            unsafe { ReleaseStgMedium(&mut content_med) };
            if let Some(bytes) = bytes
                && !bytes.is_empty()
            {
                files.push(VirtualFile { name, bytes });
            }
        }
        files
    }

    fn extract_medium_bytes(medium: &STGMEDIUM, max_bytes: usize) -> Option<Vec<u8>> {
        if medium.tymed == TYMED_ISTREAM.0 as u32 {
            let stream_opt = unsafe { &*medium.u.pstm };
            let stream = stream_opt.as_ref()?;
            read_stream_bounded(stream, max_bytes)
        } else if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let h = unsafe { medium.u.hGlobal };
            read_hglobal_bytes(h, max_bytes)
        } else {
            None
        }
    }

    fn extract_payload(data: &IDataObject, f: &DropFormats) -> OleDropPayload {
        let mut payload = OleDropPayload::default();

        // 1. CF_HDROP
        let hdrop_fe = format_etc(CF_HDROP.0, -1, TYMED_HGLOBAL.0 as u32);
        if let Ok(mut med) = unsafe { data.GetData(&hdrop_fe) } {
            if med.tymed == TYMED_HGLOBAL.0 as u32 {
                payload.files = read_hdrop_paths(unsafe { med.u.hGlobal });
            }
            unsafe { ReleaseStgMedium(&mut med) };
        }

        // 2. CF_HTML
        if let Some(raw_html) = get_hglobal_bytes(data, f.html, 8 * 1024 * 1024) {
            payload.html = parse_cf_html(&raw_html);
        }

        // 3. FileGroupDescriptorW + FileContents（仅在无有效本地文件路径时或伴随浏览器网页拖入时提取）
        if payload.files.is_empty() {
            payload.virtual_files = extract_virtual_files(data, f);
        }

        // 4. 内存图片（PNG / GIF / JFIF / WebP / SVG / CF_DIBV5 / CF_DIB）
        let lossless = [
            (f.png, "png"),
            (f.gif, "gif"),
            (f.jfif, "jpg"),
            (f.webp, "webp"),
            (f.svg, "svg"),
        ];
        for (cf, ext) in lossless {
            if let Some(bytes) = get_hglobal_bytes(data, cf, MAX_VIRTUAL_FILE_BYTES)
                && !bytes.is_empty()
            {
                payload.image_bytes = Some(DroppedImageBytes {
                    bytes,
                    extension: ext,
                });
                break;
            }
        }
        if payload.image_bytes.is_none() {
            for cf in [CF_DIBV5.0, CF_DIB.0] {
                if let Some(dib) = get_hglobal_bytes(data, cf, MAX_VIRTUAL_FILE_BYTES)
                    && let Ok(png) = decode_dib_to_png(&dib)
                {
                    payload.image_bytes = Some(DroppedImageBytes {
                        bytes: png,
                        extension: "png",
                    });
                    break;
                }
            }
        }

        // 5. UniformResourceLocatorW / UniformResourceLocator
        if let Some(url_bytes) = get_hglobal_bytes(data, f.url_w, 64 * 1024) {
            let s = decode_utf16_nul(&url_bytes);
            if !s.trim().is_empty() {
                payload.url = Some(s.trim().to_owned());
            }
        } else if let Some(url_bytes) = get_hglobal_bytes(data, f.url_a, 64 * 1024) {
            let end = url_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(url_bytes.len());
            let s = String::from_utf8_lossy(&url_bytes[..end]);
            if !s.trim().is_empty() {
                payload.url = Some(s.trim().to_owned());
            }
        }

        // 6. CF_UNICODETEXT
        if let Some(text_bytes) = get_hglobal_bytes(data, CF_UNICODETEXT.0, 4 * 1024 * 1024) {
            let s = decode_utf16_nul(&text_bytes);
            if !s.is_empty() {
                payload.text = Some(s);
            }
        }

        payload
    }

    #[allow(non_snake_case)]
    impl IDropTarget_Impl for PumiceDropTarget_Impl {
        fn DragEnter(
            &self,
            pdataobj: Ref<'_, IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            let accepted = pdataobj
                .as_ref()
                .is_some_and(|data| probe_supported(data, &self.formats));
            self.accepted.store(accepted, Ordering::Relaxed);
            let effect = if accepted {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
            if !pdweffect.is_null() {
                unsafe {
                    *pdweffect = effect;
                }
            }
            if let (Some(helper), Some(data)) = (&self.helper, pdataobj.as_ref()) {
                let point_screen = POINT { x: pt.x, y: pt.y };
                let _ = unsafe { helper.DragEnter(self.hwnd, data, &point_screen, effect) };
            }
            if accepted {
                let position = screen_to_logical(self.hwnd, pt);
                self.sender.send(OleDropEvent::Enter { position });
            }
            Ok(())
        }

        fn DragOver(
            &self,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            let accepted = self.accepted.load(Ordering::Relaxed);
            let effect = if accepted {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
            if !pdweffect.is_null() {
                unsafe {
                    *pdweffect = effect;
                }
            }
            if let Some(helper) = &self.helper {
                let point_screen = POINT { x: pt.x, y: pt.y };
                let _ = unsafe { helper.DragOver(&point_screen, effect) };
            }
            if accepted {
                let position = screen_to_logical(self.hwnd, pt);
                self.sender.send(OleDropEvent::Over { position });
            }
            Ok(())
        }

        fn DragLeave(&self) -> windows::core::Result<()> {
            self.accepted.store(false, Ordering::Relaxed);
            if let Some(helper) = &self.helper {
                let _ = unsafe { helper.DragLeave() };
            }
            self.sender.send(OleDropEvent::Leave);
            Ok(())
        }

        fn Drop(
            &self,
            pdataobj: Ref<'_, IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            let accepted = self.accepted.swap(false, Ordering::Relaxed);
            let effect = if accepted {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
            if !pdweffect.is_null() {
                unsafe {
                    *pdweffect = effect;
                }
            }
            if let (Some(helper), Some(data)) = (&self.helper, pdataobj.as_ref()) {
                let point_screen = POINT { x: pt.x, y: pt.y };
                let _ = unsafe { helper.Drop(data, &point_screen, effect) };
            }
            if accepted && let Some(data) = pdataobj.as_ref() {
                let position = screen_to_logical(self.hwnd, pt);
                let payload = extract_payload(data, &self.formats);
                if !payload.is_empty() {
                    self.sender.send(OleDropEvent::Drop { position, payload });
                } else {
                    self.sender.send(OleDropEvent::Leave);
                }
            } else {
                self.sender.send(OleDropEvent::Leave);
            }
            Ok(())
        }
    }

    pub(super) fn install_drop_target(window: &Window) -> Result<OleDropReceiver> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|e| anyhow::anyhow!("无法获取 GPUI 窗口原生句柄：{e:?}"))?;
        let hwnd = match handle.as_raw() {
            RawWindowHandle::Win32(h) => HWND(h.hwnd.get() as *mut c_void),
            _ => bail!("当前窗口句柄不是 Win32 HWND"),
        };

        let (sender, receiver) = create_channel();
        let helper: Option<IDropTargetHelper> =
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
        let target: IDropTarget = PumiceDropTarget {
            hwnd,
            sender,
            helper,
            accepted: AtomicBool::new(false),
            formats: DropFormats::register(),
        }
        .into();

        // 撤销 GPUI 0.2.2 内置 DropTarget 并注册自定义多格式接收器。
        let _ = unsafe { RevokeDragDrop(hwnd) };
        unsafe { RegisterDragDrop(hwnd, &target) }.context("注册自定义 OLE 拖放目标失败")?;
        Ok(receiver)
    }
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Poll, Waker};

    use gpui::{point, px};

    use super::*;

    #[test]
    fn async_queue_coalesces_consecutive_over_events_and_closes_cleanly() {
        let (tx, rx) = create_channel();
        tx.send(OleDropEvent::Enter {
            position: point(px(10.0), px(20.0)),
        });
        tx.send(OleDropEvent::Over {
            position: point(px(11.0), px(21.0)),
        });
        tx.send(OleDropEvent::Over {
            position: point(px(50.0), px(60.0)),
        });
        tx.send(OleDropEvent::Leave);
        drop(tx);

        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        let mut poll_next = || {
            let mut fut = rx.recv();
            match Pin::new(&mut fut).poll(&mut cx) {
                Poll::Ready(v) => v,
                Poll::Pending => panic!("期望队列立即就绪"),
            }
        };

        assert!(matches!(poll_next(), Some(OleDropEvent::Enter { .. })));
        match poll_next() {
            Some(OleDropEvent::Over { position }) => {
                assert_eq!(position, point(px(50.0), px(60.0)));
            }
            other => panic!("期望合并后的最新 Over 事件，实际：{other:?}"),
        }
        assert!(matches!(poll_next(), Some(OleDropEvent::Leave)));
        assert!(poll_next().is_none());
    }
}
