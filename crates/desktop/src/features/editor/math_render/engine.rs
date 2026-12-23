//! 进程内 QuickJS 引擎运行内置 MathJax 4.1.0（tex-svg-full + liteDOM + 按需 xypic + 动态 NewCM）。
//! 不启动 WebView2，资源按需解压，空闲超时自动退出并释放全部 JS 堆与字体映射。

use std::{
    cell::RefCell,
    io::Read,
    rc::Rc,
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use flate2::read::DeflateDecoder;
use pumice_core::MathKind;
use rquickjs::{Array, Context, Ctx, Exception, Function, Object, Runtime};
use serde::Deserialize;

use super::{
    Key, Reply, WorkerMessage, WorkerReply, rasterize,
    svg_raster::{FontState, RasterBounds},
};
use crate::features::editor::live_render::{LiveMailbox, NextJob, RenderNotify};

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
    EmptyMacro { empty_macro: bool },
    Formula(Reply),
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

fn build_render_options<'js>(ctx: &Ctx<'js>, key: &Key) -> Result<Object<'js>> {
    let opts = Object::new(ctx.clone()).map_err(|error| format_js_error(ctx, error))?;
    opts.set("tagsMode", key.tags_mode.as_js())
        .map_err(|error| format_js_error(ctx, error))?;
    opts.set("enablePhysics", key.physics)
        .map_err(|error| format_js_error(ctx, error))?;
    opts.set("equationStart", key.eq_seed)
        .map_err(|error| format_js_error(ctx, error))?;
    if let Some(preamble) = &key.macro_preamble
        && !preamble.is_empty()
    {
        opts.set("macroPreamble", preamble.as_ref())
            .map_err(|error| format_js_error(ctx, error))?;
    }
    if let Some(labels) = &key.known_labels
        && !labels.is_empty()
    {
        let arr = Array::new(ctx.clone()).map_err(|error| format_js_error(ctx, error))?;
        for (idx, (label, tag)) in labels.iter().enumerate() {
            let pair = Array::new(ctx.clone()).map_err(|error| format_js_error(ctx, error))?;
            pair.set(0, label.as_str())
                .map_err(|error| format_js_error(ctx, error))?;
            pair.set(1, tag.as_str())
                .map_err(|error| format_js_error(ctx, error))?;
            arr.set(idx, pair)
                .map_err(|error| format_js_error(ctx, error))?;
        }
        opts.set("knownLabels", arr)
            .map_err(|error| format_js_error(ctx, error))?;
    }
    Ok(opts)
}

pub(super) fn run(
    mailbox: Arc<LiveMailbox<Key>>,
    output: &mpsc::Sender<WorkerMessage>,
    notify: RenderNotify,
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
        let mathjax_js = load_asset_script("mathjax/tex-svg-full.js")?;
        ctx.eval::<(), _>(mathjax_js)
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
        let Some(next) = mailbox.recv_timeout(idle_timeout) else {
            // 空闲超时或邮箱关闭：直接退出线程，释放整个 QuickJS 堆与字体映射。
            return Ok(());
        };
        let (key, job_id, scale_factor) = match next {
            NextJob::Live {
                key,
                job_id,
                scale_factor,
            } => (key, Some(job_id), scale_factor),
            NextJob::Card { key, scale_factor } => (key, None, scale_factor),
        };

        request_id += 1;
        *finish_state.borrow_mut() = None;

        let display = key.kind == MathKind::Display;
        context.with(|ctx| -> Result<()> {
            let render: Function<'_> = ctx
                .globals()
                .get("__pumiceRender")
                .map_err(|error| format_js_error(&ctx, error))?;
            let opts = build_render_options(&ctx, &key)?;
            render
                .call::<_, ()>((request_id, key.tex.as_str(), display, opts))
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
                Ok(JsReply::EmptyMacro { empty_macro: true }) => {
                    Ok(super::FormulaImage::empty_macro())
                }
                Ok(JsReply::EmptyMacro { empty_macro: false }) => Err("公式为空".to_owned()),
                Ok(JsReply::Formula(mut reply)) => {
                    if (reply.has_text || reply.tag_has_text)
                        && let Some(family) = fonts.ensure_cjk_font()
                    {
                        let target = format!("font-family=\"{family}\"");
                        if reply.has_text {
                            reply.svg = reply
                                .svg
                                .replace("font-family=\"Microsoft YaHei\"", &target);
                        }
                        if reply.tag_has_text
                            && let Some(tag_svg) = &mut reply.tag_svg
                        {
                            *tag_svg =
                                tag_svg.replace("font-family=\"Microsoft YaHei\"", &target);
                        }
                    }
                    rasterize(
                        reply,
                        &key,
                        &fonts.options,
                        RasterBounds::math_for_dpi(scale_factor),
                    )
                }
                Ok(JsReply::Error { error }) => Err(error),
                Err(error) => Err(format!("数学渲染响应格式错误：{error}")),
            }
        };

        if request_id.is_multiple_of(GC_INTERVAL) {
            runtime.run_gc();
        }

        if output
            .send(Ok(WorkerReply {
                key,
                job_id,
                scale_factor,
                result: rendered,
            }))
            .is_err()
        {
            return Ok(());
        }
        notify.wake();
    }
}

/// 在后台线程中按需批量渲染待导出 HTML 的 MathJax SVG 字符串（保留 `currentColor` 标准语义）。
pub(super) fn render_export_svgs_blocking(jobs: &[Key]) -> Vec<Option<String>> {
    if jobs.is_empty() {
        return Vec::new();
    }
    let Ok(runtime) = Runtime::new() else {
        return vec![None; jobs.len()];
    };
    runtime.set_memory_limit(JS_MEMORY_LIMIT);
    runtime.set_max_stack_size(JS_STACK_LIMIT);
    let Ok(context) = Context::full(&runtime) else {
        return vec![None; jobs.len()];
    };

    let ready_state: Rc<RefCell<Option<Result<(), String>>>> = Rc::new(RefCell::new(None));
    let finish_state: Rc<RefCell<Option<(u64, String)>>> = Rc::new(RefCell::new(None));

    let init_ok = context.with(|ctx| -> Result<()> {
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
            *ready_slot.borrow_mut() = Some(if ok { Ok(()) } else { Err(err) });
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
        let mathjax_js = load_asset_script("mathjax/tex-svg-full.js")?;
        ctx.eval::<(), _>(mathjax_js)
            .map_err(|error| format_js_error(&ctx, error))?;
        drain_jobs(&ctx)?;
        Ok(())
    });

    if init_ok.is_err() || !matches!(ready_state.borrow_mut().take(), Some(Ok(()))) {
        return vec![None; jobs.len()];
    }

    let mut out = Vec::with_capacity(jobs.len());
    for (idx, key) in jobs.iter().enumerate() {
        let req_id = (idx + 1) as u64;
        *finish_state.borrow_mut() = None;
        let display = key.kind == MathKind::Display;
        let call_ok = context.with(|ctx| -> Result<()> {
            let render: Function<'_> = ctx
                .globals()
                .get("__pumiceRender")
                .map_err(|error| format_js_error(&ctx, error))?;
            let opts = build_render_options(&ctx, key)?;
            render
                .call::<_, ()>((req_id, key.tex.as_str(), display, opts))
                .map_err(|error| format_js_error(&ctx, error))?;
            drain_jobs(&ctx)?;
            Ok(())
        });
        if call_ok.is_err() {
            out.push(None);
            continue;
        }
        let svg = finish_state
            .borrow_mut()
            .take()
            .filter(|(id, payload)| *id == req_id && payload.len() <= 2_000_000)
            .and_then(|(_, payload)| match serde_json::from_str::<JsReply>(&payload) {
                Ok(JsReply::Formula(reply)) if !reply.svg.is_empty() => {
                    Some(super::sanitize_export_svg(&reply.svg))
                }
                _ => None,
            });
        out.push(svg);
    }
    out
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MmlJsReply {
    MathMl { mathml: String },
    Error { error: String },
}

/// 在后台线程中通过 MathJax 4.1.0 `SerializedMmlVisitor` 将 TeX 转为标准 MathML。
pub(super) fn render_mathml_blocking(key: &Key) -> Result<String, String> {
    let runtime = Runtime::new().map_err(|e| format!("无法初始化 QuickJS：{e}"))?;
    runtime.set_memory_limit(JS_MEMORY_LIMIT);
    runtime.set_max_stack_size(JS_STACK_LIMIT);
    let context = Context::full(&runtime).map_err(|e| format!("无法创建 QuickJS 上下文：{e}"))?;

    let ready_state: Rc<RefCell<Option<Result<(), String>>>> = Rc::new(RefCell::new(None));
    let finish_state: Rc<RefCell<Option<(u64, String)>>> = Rc::new(RefCell::new(None));

    context
        .with(|ctx| -> Result<()> {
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
                *ready_slot.borrow_mut() = Some(if ok { Ok(()) } else { Err(err) });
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
            let mathjax_js = load_asset_script("mathjax/tex-svg-full.js")?;
            ctx.eval::<(), _>(mathjax_js)
                .map_err(|error| format_js_error(&ctx, error))?;
            drain_jobs(&ctx)?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;

    match ready_state.borrow_mut().take() {
        Some(Ok(())) => {}
        Some(Err(reason)) => return Err(reason),
        None => return Err("MathJax 未完成初始化".to_owned()),
    }

    let req_id = 1u64;
    let display = key.kind == MathKind::Display;
    context
        .with(|ctx| -> Result<()> {
            let convert_fn: Function<'_> = ctx
                .globals()
                .get("__pumiceTexToMml")
                .map_err(|error| format_js_error(&ctx, error))?;
            let opts = build_render_options(&ctx, key)?;
            convert_fn
                .call::<_, ()>((req_id, key.tex.as_str(), display, opts))
                .map_err(|error| format_js_error(&ctx, error))?;
            drain_jobs(&ctx)?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;

    let Some((id, payload)) = finish_state.borrow_mut().take() else {
        return Err("MathJax 未返回 MathML 结果".to_owned());
    };
    if id != req_id {
        return Err("MathML 响应编号不匹配".to_owned());
    }
    match serde_json::from_str::<MmlJsReply>(&payload) {
        Ok(MmlJsReply::MathMl { mathml }) if !mathml.is_empty() => Ok(mathml),
        Ok(MmlJsReply::MathMl { .. }) => Err("MathML 内容为空".to_owned()),
        Ok(MmlJsReply::Error { error }) => Err(error),
        Err(error) => Err(format!("MathML 响应格式错误：{error}")),
    }
}
