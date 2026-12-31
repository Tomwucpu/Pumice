//! 基于 Windows 原生 WinHTTP 的 GPUI `HttpClient` 实现，用于加载与下载远程 Markdown 图片。

use std::{
    ffi::c_void,
    future::Future,
    os::windows::ffi::OsStrExt,
    pin::Pin,
    ptr,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

use anyhow::{Context as _, Result, anyhow, bail};
use gpui::http_client::{
    AsyncBody, HttpClient, RedirectPolicy, Request, Response, StatusCode, Url,
    http::{self, HeaderValue},
};

const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const IMAGE_ACCEPT_HEADER: &str =
    "Accept: image/avif,image/webp,image/png,image/jpeg,image/gif,image/svg+xml,image/*;q=0.8\r\n";

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
const WINHTTP_OPTION_REDIRECT_POLICY_NEVER: u32 = 0;
const WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS: u32 = 2;
const WINHTTP_OPTION_DECOMPRESSION: u32 = 118;
const WINHTTP_DECOMPRESSION_FLAG_ALL: u32 = 0x0000_0003;
const WINHTTP_QUERY_CONTENT_TYPE: u32 = 1;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

/// 下载成功的远程图片数据及识别出的扩展名。
pub struct FetchedImage {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
}

#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpOpen(
        psz_agent_w: *const u16,
        dw_access_type: u32,
        psz_proxy_w: *const u16,
        psz_proxy_bypass_w: *const u16,
        dw_flags: u32,
    ) -> *mut c_void;
    fn WinHttpSetTimeouts(
        h_internet: *mut c_void,
        n_resolve_timeout: i32,
        n_connect_timeout: i32,
        n_send_timeout: i32,
        n_receive_timeout: i32,
    ) -> i32;
    fn WinHttpConnect(
        h_session: *mut c_void,
        pswz_server_name: *const u16,
        n_server_port: u16,
        dw_reserved: u32,
    ) -> *mut c_void;
    fn WinHttpOpenRequest(
        h_connect: *mut c_void,
        pwsz_verb: *const u16,
        pwsz_object_name: *const u16,
        pwsz_version: *const u16,
        pwsz_referrer: *const u16,
        ppwsz_accept_types: *const *const u16,
        dw_flags: u32,
    ) -> *mut c_void;
    fn WinHttpSetOption(
        h_internet: *mut c_void,
        dw_option: u32,
        lp_buffer: *const c_void,
        dw_buffer_length: u32,
    ) -> i32;
    fn WinHttpAddRequestHeaders(
        h_request: *mut c_void,
        lpsz_headers: *const u16,
        dw_headers_length: u32,
        dw_modifiers: u32,
    ) -> i32;
    fn WinHttpSendRequest(
        h_request: *mut c_void,
        lpsz_headers: *const u16,
        dw_headers_length: u32,
        lp_optional: *mut c_void,
        dw_optional_length: u32,
        dw_total_length: u32,
        dw_context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(h_request: *mut c_void, lp_reserved: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(
        h_request: *mut c_void,
        dw_info_level: u32,
        pwsz_name: *const u16,
        lp_buffer: *mut c_void,
        lpdw_buffer_length: *mut u32,
        lpdw_index: *mut u32,
    ) -> i32;
    fn WinHttpQueryDataAvailable(h_request: *mut c_void, lpdw_number_of_bytes_available: *mut u32)
    -> i32;
    fn WinHttpReadData(
        h_request: *mut c_void,
        lp_buffer: *mut c_void,
        dw_number_of_bytes_to_read: u32,
        lpdw_number_of_bytes_read: *mut u32,
    ) -> i32;
    fn WinHttpCloseHandle(h_internet: *mut c_void) -> i32;
}

struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn new(handle: *mut c_void) -> Result<Self> {
        if handle.is_null() {
            return Err(std::io::Error::last_os_error()).context("WinHTTP 句柄创建失败");
        }
        Ok(Self(handle))
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 对 URL 路径/查询中的未转义空格与非 ASCII 字符执行安全百分号编码（保留既有 `%XX` 与 URL 结构符号）。
pub fn normalize_http_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let with_scheme = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_owned()
    };
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(with_scheme.len());
    for b in with_scheme.bytes() {
        if b <= 0x20
            || b >= 0x7F
            || matches!(b, b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}')
        {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        } else {
            out.push(b as char);
        }
    }
    out
}

struct ThreadSlot<T> {
    result: Option<T>,
    waker: Option<Waker>,
}

struct ThreadFuture<T> {
    slot: Arc<Mutex<ThreadSlot<T>>>,
}

impl<T: Send + 'static> ThreadFuture<T> {
    fn spawn(work: impl FnOnce() -> T + Send + 'static) -> Self {
        let slot = Arc::new(Mutex::new(ThreadSlot {
            result: None,
            waker: None,
        }));
        let worker_slot = slot.clone();
        std::thread::spawn(move || {
            let value = work();
            let mut guard = worker_slot.lock().expect("WinHTTP 异步锁已损坏");
            guard.result = Some(value);
            if let Some(waker) = guard.waker.take() {
                waker.wake();
            }
        });
        Self { slot }
    }
}

impl<T> Future for ThreadFuture<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.slot.lock().expect("WinHTTP 异步锁已损坏");
        if let Some(value) = guard.result.take() {
            Poll::Ready(value)
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// 轻量 Windows 原生 HTTP 客户端，自动复用系统代理与 TLS 证书库。
pub struct WinHttpClient {
    user_agent: HeaderValue,
}

impl WinHttpClient {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            user_agent: HeaderValue::from_static(BROWSER_USER_AGENT),
        })
    }
}

impl HttpClient for WinHttpClient {
    fn type_name(&self) -> &'static str {
        std::any::type_name::<Self>()
    }

    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> Pin<Box<dyn Future<Output = Result<Response<AsyncBody>>> + Send + 'static>> {
        let uri = req.uri().to_string();
        let method = req.method().as_str().to_owned();
        let follow_redirects = !matches!(
            req.extensions().get::<RedirectPolicy>(),
            Some(RedirectPolicy::NoFollow)
        );
        let agent = self
            .user_agent
            .to_str()
            .unwrap_or(BROWSER_USER_AGENT)
            .to_owned();

        Box::pin(ThreadFuture::spawn(move || {
            execute_winhttp(&uri, &method, &agent, follow_redirects)
        }))
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }
}

/// 下载单个远程 `http(s)` 图片并校验响应状态与图片格式。
pub fn fetch_remote_image(uri: &str) -> Result<FetchedImage> {
    fetch_remote_image_with_referer(uri, None)
}

/// 下载单个远程 `http(s)` 图片：优先无 Referer 请求，若返回 403/401 且存在 `SourceURL` 则自动携带 `Referer` 重试一次。
pub fn fetch_remote_image_with_referer(uri: &str, referer: Option<&str>) -> Result<FetchedImage> {
    let normalized = normalize_http_url(uri);
    let (mut status, mut content_type, mut bytes) =
        execute_winhttp_raw(&normalized, "GET", BROWSER_USER_AGENT, None, true)?;
    if matches!(status, StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED)
        && let Some(ref_url) = referer
            .map(str::trim)
            .filter(|r| r.starts_with("http://") || r.starts_with("https://"))
    {
        let normalized_ref = normalize_http_url(ref_url);
        if let Ok(retry) =
            execute_winhttp_raw(&normalized, "GET", BROWSER_USER_AGENT, Some(&normalized_ref), true)
        {
            status = retry.0;
            content_type = retry.1;
            bytes = retry.2;
        }
    }
    if !status.is_success() {
        bail!("远程图片返回 HTTP {}", status.as_u16());
    }
    let extension = detect_image_extension(&bytes, content_type.as_deref(), &normalized)
        .context("远程资源不是受支持的图片格式")?;
    Ok(FetchedImage { bytes, extension })
}

fn execute_winhttp(
    uri: &str,
    method: &str,
    user_agent: &str,
    follow_redirects: bool,
) -> Result<Response<AsyncBody>> {
    let normalized = normalize_http_url(uri);
    let (status, _, body) =
        execute_winhttp_raw(&normalized, method, user_agent, None, follow_redirects)?;
    http::Response::builder()
        .status(status)
        .body(AsyncBody::from(body))
        .context("构造 HTTP 响应失败")
}

fn execute_winhttp_raw(
    uri: &str,
    method: &str,
    user_agent: &str,
    referer: Option<&str>,
    follow_redirects: bool,
) -> Result<(StatusCode, Option<String>, Vec<u8>)> {
    let url = Url::parse(uri).with_context(|| format!("无效的图片 URL：{uri}"))?;
    let is_https = match url.scheme() {
        "https" => true,
        "http" => false,
        other => bail!("不支持的网络协议：{other}"),
    };
    let host = url.host_str().context("URL 缺少主机名")?;
    let port = url
        .port_or_known_default()
        .context("URL 缺少有效端口")?;
    let mut path = url.path().to_owned();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }

    let agent_w = to_wide(user_agent);
    let session_raw = unsafe {
        let h = WinHttpOpen(
            agent_w.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            ptr::null(),
            ptr::null(),
            0,
        );
        if h.is_null() {
            WinHttpOpen(
                agent_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                ptr::null(),
                ptr::null(),
                0,
            )
        } else {
            h
        }
    };
    let session = WinHttpHandle::new(session_raw)?;
    unsafe {
        WinHttpSetTimeouts(session.0, 5_000, 10_000, 10_000, 20_000);
    }

    let host_w = to_wide(host);
    let connect = WinHttpHandle::new(unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) })?;

    let verb_w = to_wide(method);
    let path_w = to_wide(&path);
    let flags = if is_https { WINHTTP_FLAG_SECURE } else { 0 };
    let request = WinHttpHandle::new(unsafe {
        WinHttpOpenRequest(
            connect.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            flags,
        )
    })?;

    let redirect_policy = if follow_redirects {
        WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS
    } else {
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER
    };
    unsafe {
        WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&raw const redirect_policy).cast(),
            size_of::<u32>() as u32,
        );
        let decompression = WINHTTP_DECOMPRESSION_FLAG_ALL;
        WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_DECOMPRESSION,
            (&raw const decompression).cast(),
            size_of::<u32>() as u32,
        );
    }

    let mut headers = String::from(IMAGE_ACCEPT_HEADER);
    if let Some(ref_url) = referer {
        headers.push_str("Referer: ");
        headers.push_str(ref_url);
        headers.push_str("\r\n");
    }
    let headers_w = to_wide(&headers);
    unsafe {
        WinHttpAddRequestHeaders(request.0, headers_w.as_ptr(), u32::MAX, 0);
    }

    if unsafe { WinHttpSendRequest(request.0, ptr::null(), 0, ptr::null_mut(), 0, 0, 0) } == 0 {
        return Err(std::io::Error::last_os_error()).context("WinHTTP 发送请求失败");
    }
    if unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) } == 0 {
        return Err(std::io::Error::last_os_error()).context("WinHTTP 接收响应失败");
    }

    let mut status_code: u32 = 0;
    let mut status_size = size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            ptr::null(),
            (&raw mut status_code).cast(),
            &raw mut status_size,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("WinHTTP 读取状态码失败");
    }

    let mut content_type_buf = [0u16; 256];
    let mut content_type_bytes = (content_type_buf.len() * size_of::<u16>()) as u32;
    let content_type = if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_TYPE,
            ptr::null(),
            content_type_buf.as_mut_ptr().cast(),
            &raw mut content_type_bytes,
            ptr::null_mut(),
        )
    } != 0
    {
        let units = (content_type_bytes as usize) / size_of::<u16>();
        let text = String::from_utf16_lossy(&content_type_buf[..units.min(content_type_buf.len())]);
        let trimmed = text.trim_end_matches('\0').trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    } else {
        None
    };

    let mut body = Vec::new();
    loop {
        let mut avail: u32 = 0;
        if unsafe { WinHttpQueryDataAvailable(request.0, &raw mut avail) } == 0 {
            return Err(std::io::Error::last_os_error()).context("WinHTTP 查询响应体长度失败");
        }
        if avail == 0 {
            break;
        }
        let chunk_len = avail as usize;
        if body.len() + chunk_len > MAX_RESPONSE_BYTES {
            bail!("远程图片体积超过 32 MiB 上限");
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        let mut read: u32 = 0;
        if unsafe {
            WinHttpReadData(
                request.0,
                body[start..].as_mut_ptr().cast(),
                avail,
                &raw mut read,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error()).context("WinHTTP 读取响应体失败");
        }
        body.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }

    let status = StatusCode::from_u16(status_code as u16)
        .map_err(|err| anyhow!("无效 HTTP 状态码 {status_code}: {err}"))?;
    Ok((status, content_type, body))
}

/// 依次依据文件魔数、`Content-Type` 响应头与 URL 扩展名识别受支持的图片扩展名。
pub fn detect_image_extension(
    bytes: &[u8],
    content_type: Option<&str>,
    url: &str,
) -> Option<&'static str> {
    if let Some(ext) = extension_from_magic(bytes) {
        return Some(ext);
    }
    if let Some(ct) = content_type {
        let mime = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if let Some(ext) = extension_from_mime(&mime) {
            return Some(ext);
        }
        // 明确返回 HTML / JSON / 纯文本错误页时，不再按 URL 扩展名误判为图片。
        if mime.starts_with("text/") || mime == "application/json" {
            return None;
        }
    }
    extension_from_url(url)
}

pub fn extension_from_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.starts_with(b"BM") && bytes.len() >= 14 {
        return Some("bmp");
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Some("tif");
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) && bytes.len() >= 6 {
        return Some("ico");
    }
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && matches!(&bytes[8..12], b"avif" | b"avis")
    {
        return Some("avif");
    }
    let head_len = bytes.len().min(512);
    if let Ok(head) = std::str::from_utf8(&bytes[..head_len]) {
        let trimmed = head.trim_start_matches('\u{feff}').trim_start();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("<svg")
            || (lower.starts_with("<?xml") && lower.contains("<svg"))
        {
            return Some("svg");
        }
    }
    None
}

pub(super) fn extension_from_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" | "image/x-ms-bmp" => Some("bmp"),
        "image/tiff" => Some("tif"),
        "image/x-icon" | "image/vnd.microsoft.icon" => Some("ico"),
        "image/avif" => Some("avif"),
        "image/svg+xml" => Some("svg"),
        _ => None,
    }
}

fn extension_from_url(url: &str) -> Option<&'static str> {
    let parsed = Url::parse(url).ok()?;
    let last = parsed.path().rsplit('/').next()?;
    let ext = last.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" | "jfif" => Some("jpg"),
        "gif" => Some("gif"),
        "webp" => Some("webp"),
        "bmp" => Some("bmp"),
        "tif" | "tiff" => Some("tif"),
        "ico" => Some("ico"),
        "avif" => Some("avif"),
        "svg" => Some("svg"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_chinese_spaces_and_protocol_relative_urls() {
        assert_eq!(
            normalize_http_url("https://example.com/图 1.png?k=中文&v=1"),
            "https://example.com/%E5%9B%BE%201.png?k=%E4%B8%AD%E6%96%87&v=1"
        );
        assert_eq!(
            normalize_http_url("//cdn.example.com/a%20b.png"),
            "https://cdn.example.com/a%20b.png"
        );
    }

    #[test]
    fn detects_image_extension_from_magic_mime_and_url() {
        assert_eq!(
            detect_image_extension(
                &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0],
                Some("application/octet-stream"),
                "https://example.com/file"
            ),
            Some("png")
        );
        assert_eq!(
            detect_image_extension(
                b"\xFF\xD8\xFF\xE0data",
                None,
                "https://example.com/photo.png"
            ),
            Some("jpg")
        );
        assert_eq!(
            detect_image_extension(
                b"RIFF\x00\x00\x00\x00WEBP",
                None,
                "https://example.com/pic"
            ),
            Some("webp")
        );
        assert_eq!(
            detect_image_extension(
                b"  <svg xmlns='http://www.w3.org/2000/svg'></svg>",
                Some("text/plain"),
                "https://example.com/icon"
            ),
            Some("svg")
        );
        assert_eq!(
            detect_image_extension(
                b"<html>404</html>",
                Some("text/html; charset=utf-8"),
                "https://example.com/missing.png"
            ),
            None
        );
        assert_eq!(
            detect_image_extension(
                b"opaque-bytes",
                Some("image/jpeg; charset=binary"),
                "https://example.com/a"
            ),
            Some("jpg")
        );
        assert_eq!(
            detect_image_extension(
                b"opaque-bytes",
                None,
                "https://example.com/a.JPEG?w=100"
            ),
            Some("jpg")
        );
    }
}
