//! 基于 Windows 原生 WinHTTP 的 GPUI `HttpClient` 实现，用于加载远程 Markdown 图片。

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

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
const WINHTTP_OPTION_REDIRECT_POLICY_NEVER: u32 = 0;
const WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS: u32 = 2;
const WINHTTP_OPTION_DECOMPRESSION: u32 = 118;
const WINHTTP_DECOMPRESSION_FLAG_ALL: u32 = 0x0000_0003;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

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
            user_agent: HeaderValue::from_static("Pumice/0.1"),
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
            .unwrap_or("Pumice/0.1")
            .to_owned();

        Box::pin(ThreadFuture::spawn(move || {
            execute_winhttp(&uri, &method, &agent, follow_redirects)
        }))
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }
}

fn execute_winhttp(
    uri: &str,
    method: &str,
    user_agent: &str,
    follow_redirects: bool,
) -> Result<Response<AsyncBody>> {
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

    let headers_w = to_wide("Accept: image/png,image/jpeg,image/webp,image/gif,image/bmp,image/*;q=0.9,*/*;q=0.8\r\n");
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
    http::Response::builder()
        .status(status)
        .body(AsyncBody::from(body))
        .context("构造 HTTP 响应失败")
}
