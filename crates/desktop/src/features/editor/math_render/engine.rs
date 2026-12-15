//! 进程内 QuickJS 引擎运行内置模块化 MathJax 4.1.0（liteDOM + TeX + mhchem + SVG）。
//! 不启动 WebView2，资源按需解压，空闲超时自动退出并释放全部 JS 堆与字体映射。

use std::{
    cell::RefCell,
    io::Read,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use flate2::read::DeflateDecoder;
use pumice_core::MathKind;
use rquickjs::{Context, Ctx, Exception, Function, Runtime};
use serde::Deserialize;

use super::{Key, Reply, WorkerReply, rasterize};

const JS_MEMORY_LIMIT: usize = 64 * 1024 * 1024;
const JS_STACK_LIMIT: usize = 6 * 1024 * 1024;
const GC_INTERVAL: u64 = 16;

fn compressed_asset(name: &str) -> Option<&'static [u8]> {
    include!(concat!(env!("OUT_DIR"), "/math_assets.rs"))
}

fn load_asset_script(name: &str) -> Result<String> {
    let key = name.trim_start_matches('/');
    let bytes = compressed_asset(key).with_context(|| format!("MathJax 资源未命中：{key}"))?;
    let mut decoder = DeflateDecoder::new(bytes);
    let mut text = String::new();
    decoder
        .read_to_string(&mut text)
        .with_context(|| format!("解压 MathJax 资源失败：{key}"))?;
    Ok(text)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JsReply {
    Error { error: String },
    Formula(Reply),
}

struct FontState {
    options: resvg::usvg::Options<'static>,
    cjk_loaded: bool,
    cjk_family: Option<String>,
}

impl FontState {
    fn new() -> Self {
        Self {
            options: resvg::usvg::Options::default(),
            cjk_loaded: false,
            cjk_family: None,
        }
    }

    /// 仅在 SVG 真正包含 `<text>` 节点时，按需通过 memmap 映射单个系统 CJK 字体，避免常驻内存拷贝。
    fn ensure_cjk_font(&mut self) -> Option<&str> {
        if !self.cjk_loaded {
            self.cjk_loaded = true;
            let db = self.options.fontdb_mut();
            let mut loaded_any = false;
            for candidate in system_cjk_font_candidates() {
                if candidate.is_file() && db.load_font_file(&candidate).is_ok() {
                    loaded_any = true;
                    break;
                }
            }
            if !loaded_any {
                db.load_system_fonts();
            }
            let family = db
                .faces()
                .next()
                .and_then(|face| face.families.first())
                .map(|(name, _)| name.clone());
            if let Some(family) = family {
                self.options.font_family = family.clone();
                self.cjk_family = Some(family);
            }
        }
        self.cjk_family.as_deref()
    }
}

fn system_cjk_font_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        ["msyh.ttc", "simhei.ttf", "simsun.ttc", "Deng.ttf", "segoeui.ttf"]
            .into_iter()
            .map(|name| root.join(name))
            .collect()
    }
    #[cfg(not(windows))]
    {
        [
            "/System/Library/Fonts/PingFang.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }
}

fn format_js_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> anyhow::Error {
    if error.is_exception() {
        let value = ctx.catch();
        if let Some(exc) = value.as_exception() {
            let msg = exc.message().unwrap_or_default();
            let stack = exc.stack().unwrap_or_default();
            if stack.is_empty() {
                return anyhow!("JS 异常：{msg}");
            }
            return anyhow!("JS 异常：{msg}\n{stack}");
        }
    }
    anyhow!("JS 执行失败：{error}")
}

fn drain_jobs(ctx: &Ctx<'_>) -> Result<()> {
    ctx.drain_jobs()
        .map_err(|error| anyhow!("JS 微任务执行失败：{error}"))
}

pub(super) fn run(
    input: mpsc::Receiver<Key>,
    output: &mpsc::Sender<WorkerReply>,
    idle_timeout: Duration,
) -> Result<()> {
    let runtime = Runtime::new().context("无法初始化 QuickJS 运行时")?;
    runtime.set_memory_limit(JS_MEMORY_LIMIT);
    runtime.set_max_stack_size(JS_STACK_LIMIT);
    let context = Context::full(&runtime).context("无法创建 QuickJS 上下文")?;

    let ready_state: Rc<RefCell<Option<Result<(), String>>>> = Rc::new(RefCell::new(None));
    let finish_state: Rc<RefCell<Option<(u64, String)>>> = Rc::new(RefCell::new(None));

    context.with(|ctx| -> Result<()> {
        let globals = ctx.globals();

        let load_fn = Function::new(ctx.clone(), |ctx: Ctx<'_>, path: String| {
            let source = match load_asset_script(&path) {
                Ok(script) => script,
                Err(error) => {
                    return Err(Exception::throw_message(&ctx, &format!("{error:#}")));
                }
            };
            ctx.eval::<(), _>(source)?;
            Ok(())
        })
        .map_err(|error| format_js_error(&ctx, error))?;
        globals
            .set("__pumiceLoad", load_fn)
            .map_err(|error| format_js_error(&ctx, error))?;

        let ready_slot = Rc::clone(&ready_state);
        let ready_fn = Function::new(ctx.clone(), move |ok: bool, err: String| {
            let result = if ok {
                Ok(())
            } else if err.is_empty() {
                Err("MathJax 版本必须为 4.1.0".to_owned())
            } else {
                Err(err)
            };
            *ready_slot.borrow_mut() = Some(result);
        })
        .map_err(|error| format_js_error(&ctx, error))?;
        globals
            .set("__pumiceReady", ready_fn)
            .map_err(|error| format_js_error(&ctx, error))?;

        let finish_slot = Rc::clone(&finish_state);
        let finish_fn = Function::new(ctx.clone(), move |id: u64, payload: String| {
            *finish_slot.borrow_mut() = Some((id, payload));
        })
        .map_err(|error| format_js_error(&ctx, error))?;
        globals
            .set("__pumiceFinish", finish_fn)
            .map_err(|error| format_js_error(&ctx, error))?;

        let worker_js = load_asset_script("worker.js")?;
        ctx.eval::<(), _>(worker_js)
            .map_err(|error| format_js_error(&ctx, error))?;
        let startup_js = load_asset_script("mathjax/startup.js")?;
        ctx.eval::<(), _>(startup_js)
            .map_err(|error| format_js_error(&ctx, error))?;
        drain_jobs(&ctx)?;
        Ok(())
    })?;

    match ready_state.borrow_mut().take() {
        Some(Ok(())) => {}
        Some(Err(reason)) => bail!("{reason}"),
        None => bail!("MathJax 未完成初始化"),
    }
    runtime.run_gc();

    let mut fonts = FontState::new();
    let mut request_id: u64 = 0;

    loop {
        let key = match input.recv_timeout(idle_timeout) {
            Ok(key) => key,
            // 空闲超时或通道关闭：直接退出线程，释放整个 QuickJS 堆与字体映射。
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                return Ok(());
            }
        };

        request_id += 1;
        *finish_state.borrow_mut() = None;

        let display = key.kind == MathKind::Display;
        context.with(|ctx| -> Result<()> {
            let render: Function<'_> = ctx
                .globals()
                .get("__pumiceRender")
                .map_err(|error| format_js_error(&ctx, error))?;
            render
                .call::<_, ()>((request_id, key.tex.as_str(), display))
                .map_err(|error| format_js_error(&ctx, error))?;
            drain_jobs(&ctx)?;
            Ok(())
        })?;

        let Some((id, payload)) = finish_state.borrow_mut().take() else {
            bail!("MathJax 未返回排版结果");
        };
        ensure!(id == request_id, "MathJax 响应与请求不匹配");

        let rendered = if payload.len() > 2_000_000 {
            Err("公式 SVG 响应超过大小限制".to_owned())
        } else {
            match serde_json::from_str::<JsReply>(&payload) {
                Ok(JsReply::Formula(mut reply)) => {
                    if reply.has_text
                        && let Some(family) = fonts.ensure_cjk_font()
                    {
                        reply.svg = reply
                            .svg
                            .replace("font-family=\"Microsoft YaHei\"", &format!("font-family=\"{family}\""));
                    }
                    rasterize(reply, &key, &fonts.options)
                }
                Ok(JsReply::Error { error }) => Err(error),
                Err(error) => Err(format!("数学渲染响应格式错误：{error}")),
            }
        };

        if request_id.is_multiple_of(GC_INTERVAL) {
            runtime.run_gc();
        }

        if output.send(Ok((key, rendered))).is_err() {
            return Ok(());
        }
    }
}
