//! 后台进程内 QuickJS 线程运行内置 MathJax 4.1.0，空闲超时自动回收；GPUI 在画布中绘制结果。

mod engine;

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use gpui::{Pixels, RenderImage, px};
use pumice_core::MathKind;
use serde::Deserialize;

use super::{
    live_render::{
        DEFAULT_DISPLAY_SCALE, LiveMailbox, RenderNotify, SendResult, normalize_display_scale,
    },
    svg_raster::{self, RasterBounds},
};

const MAX_CACHE: usize = 64;
const MAX_SOURCE_BYTES: usize = 10 * 1024;
const DEADLINE: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub tex: String,
    pub kind: MathKind,
    /// 以 0.1px 为单位的字号基准（例如 16.0px -> 160，19.2px -> 192）。
    pub em_x10: u16,
    pub dark: bool,
}

#[derive(Clone)]
pub(super) struct FormulaImage {
    pub image: Arc<RenderImage>,
    /// 替换 `currentColor` 后的最终 SVG 文本，供灯箱高倍率重新光栅化。
    pub svg: Arc<str>,
    pub width: Pixels,
    pub ascent: Pixels,
    pub descent: Pixels,
    /// 位图实际光栅倍率，用于判断是否需要随更高 DPI 重绘。
    pub raster_scale: f32,
}

#[derive(Deserialize)]
pub(super) struct Reply {
    pub svg: String,
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
    #[serde(default)]
    pub has_text: bool,
}

pub(super) type Rendered = Result<FormulaImage, String>;

enum Entry {
    Pending {
        started: Instant,
        job_id: Option<u64>,
    },
    Finished(Rendered),
}

#[derive(Default)]
pub(super) struct MathRenderer {
    cache: RefCell<Cache>,
}

struct Cache {
    values: HashMap<Key, Entry>,
    order: VecDeque<Key>,
    /// 即使位图被 LRU 淘汰仍保留逻辑尺寸，供首次渲染前的空白占位保持稳定高度。
    size_hints: HashMap<Key, (f32, f32)>,
    worker: Option<Worker>,
    notify: RenderNotify,
    failure: Option<String>,
    next_job_id: u64,
    display_scale: f32,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            order: VecDeque::new(),
            size_hints: HashMap::new(),
            worker: None,
            notify: RenderNotify::default(),
            failure: None,
            next_job_id: 0,
            display_scale: DEFAULT_DISPLAY_SCALE,
        }
    }
}

impl MathRenderer {
    /// 同步当前窗口显示缩放率；若高于既有光栅缓存分辨率，则清理旧低分位图并按新 DPI 重绘。
    pub fn set_scale_factor(&self, scale_factor: f32) {
        let target = normalize_display_scale(scale_factor);
        let mut cache = self.cache.borrow_mut();
        if target <= cache.display_scale + 0.01 {
            return;
        }
        cache.display_scale = target;
        let stale: Vec<Key> = cache
            .values
            .iter()
            .filter_map(|(key, entry)| match entry {
                Entry::Finished(Ok(image)) if image.raster_scale + 0.01 < target => {
                    Some(key.clone())
                }
                _ => None,
            })
            .collect();
        for key in stale {
            cache.values.remove(&key);
            if let Some(pos) = cache.order.iter().position(|k| k == &key) {
                cache.order.remove(pos);
            }
        }
    }

    pub fn get(&self, key: &Key, visible: bool, editing: bool) -> Option<Rendered> {
        let mut cache = self.cache.borrow_mut();
        if let Some(entry) = cache.values.get(key) {
            match entry {
                Entry::Pending { .. } => return None,
                Entry::Finished(result) => {
                    let out = result.clone();
                    cache.touch(key);
                    return Some(out);
                }
            }
        }
        if key.tex.trim().is_empty() {
            return None;
        }
        if key.tex.len() > MAX_SOURCE_BYTES {
            return Some(Err("公式源码超过 10 KiB".to_owned()));
        }
        if let Some(reason) = &cache.failure {
            return Some(Err(reason.clone()));
        }
        if !visible {
            return None;
        }
        cache.submit(key, editing)
    }

    pub fn size_hint(&self, key: &Key) -> Option<(f32, f32)> {
        let cache = self.cache.borrow();
        if let Some(Entry::Finished(Ok(image))) = cache.values.get(key) {
            return Some((
                f32::from(image.width),
                f32::from(image.ascent + image.descent),
            ));
        }
        cache.size_hints.get(key).copied()
    }

    pub fn peek_ok(&self, key: &Key) -> Option<FormulaImage> {
        let cache = self.cache.borrow();
        match cache.values.get(key) {
            Some(Entry::Finished(Ok(image))) => Some(image.clone()),
            _ => None,
        }
    }

    pub fn notifier(&self) -> RenderNotify {
        self.cache.borrow().notify.clone()
    }

    pub fn poll(&self) -> Vec<Key> {
        let mut cache = self.cache.borrow_mut();

        let mut replies = Vec::new();
        let mut disconnected = false;
        if let Some(worker) = &cache.worker {
            loop {
                match worker.replies.try_recv() {
                    Ok(reply) => replies.push(reply),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            cache.worker = None;
        }

        let mut changed = Vec::new();
        for reply in replies {
            match reply {
                Ok(reply) => {
                    let WorkerReply {
                        key,
                        job_id,
                        scale_factor,
                        result,
                    } = reply;
                    if let Ok(image) = &result {
                        cache.size_hints.insert(
                            key.clone(),
                            (
                                f32::from(image.width),
                                f32::from(image.ascent + image.descent),
                            ),
                        );
                    }
                    // 仅在本次请求的倍率已落后于当前 DPI、且实际光栅倍率不足时重绘，
                    // 避免因尺寸/像素预算受限而永远无法达到目标倍率时陷入重复提交。
                    let stale_raster = matches!(
                        &result,
                        Ok(image)
                            if image.raster_scale + 0.01 < cache.display_scale
                                && scale_factor + 0.01 < cache.display_scale
                    );
                    if stale_raster {
                        cache.values.remove(&key);
                        if let Some(pos) = cache.order.iter().position(|k| k == &key) {
                            cache.order.remove(pos);
                        }
                        let _ = cache.submit(&key, job_id.is_some());
                        continue;
                    }
                    match cache.values.get_mut(&key) {
                        Some(entry @ Entry::Pending { .. }) => {
                            *entry = Entry::Finished(result);
                            changed.push(key);
                        }
                        None => {
                            // 已被队列覆盖/淘汰的在途帧结果仍入缓存，供 `peek_ok` 晋升保底预览。
                            if result.is_ok() {
                                cache.order.push_back(key.clone());
                                cache
                                    .values
                                    .insert(key.clone(), Entry::Finished(result));
                                changed.push(key);
                            }
                        }
                        Some(Entry::Finished(_)) => {}
                    }
                }
                Err(reason) => cache.failure = Some(reason),
            }
        }

        // 若工作线程因空闲超时优雅退出，且恰好有新提交的 Pending 请求，则透明重启工作线程补发。
        if disconnected && cache.failure.is_none() {
            let pending: Vec<(Key, Option<u64>)> = cache
                .values
                .iter()
                .filter_map(|(key, entry)| match entry {
                    Entry::Pending { started, job_id } if started.elapsed() <= DEADLINE => {
                        Some((key.clone(), *job_id))
                    }
                    _ => None,
                })
                .collect();
            if !pending.is_empty() {
                let notify = cache.notify.clone();
                let scale = cache.display_scale;
                let worker = cache
                    .worker
                    .get_or_insert_with(|| Worker::start(notify));
                for (key, job_id) in pending {
                    if matches!(worker.send(key, job_id, scale), SendResult::Closed) {
                        cache.failure = Some("数学渲染器无法启动".to_owned());
                        break;
                    }
                }
            }
        }

        let failure = cache.failure.clone();
        for (key, entry) in &mut cache.values {
            if let Entry::Pending { started, .. } = entry
                && (failure.is_some() || started.elapsed() > DEADLINE)
            {
                *entry = Entry::Finished(Err(failure
                    .clone()
                    .unwrap_or_else(|| "公式渲染超时".to_owned())));
                changed.push(key.clone());
            }
        }

        cache.evict_to_limit(None);
        changed
    }

    pub fn pending(&self) -> bool {
        let cache = self.cache.borrow();
        cache
            .values
            .values()
            .any(|entry| matches!(entry, Entry::Pending { .. }))
    }
}

impl Cache {
    fn touch(&mut self, key: &Key) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
    }

    fn evict_to_limit(&mut self, incoming_extra_slots: Option<usize>) {
        let max_items = MAX_CACHE.saturating_sub(incoming_extra_slots.unwrap_or(0));
        while self.values.len() > max_items {
            let Some(pos) = self
                .order
                .iter()
                .position(|k| matches!(self.values.get(k), Some(Entry::Finished(_))))
            else {
                break;
            };
            let Some(old) = self.order.remove(pos) else {
                break;
            };
            self.values.remove(&old);
        }
    }

    fn submit(&mut self, key: &Key, editing: bool) -> Option<Rendered> {
        self.evict_to_limit(Some(1));
        let job_id = if editing {
            self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
            Some(self.next_job_id)
        } else {
            None
        };
        let scale = self.display_scale;
        let send_res = self
            .worker
            .as_ref()
            .map(|worker| worker.send(key.clone(), job_id, scale))
            .unwrap_or(SendResult::Closed);
        let superseded = match send_res {
            SendResult::Queued { superseded } => superseded,
            SendResult::Closed => {
                let worker = Worker::start(self.notify.clone());
                let res = worker.send(key.clone(), job_id, scale);
                self.worker = Some(worker);
                match res {
                    SendResult::Queued { superseded } => superseded,
                    SendResult::Closed => return Some(Err("数学渲染器无法启动".to_owned())),
                }
            }
        };
        // 仅清理排队槽位中尚未开始执行的被覆盖实时任务；已在后台跑的在途帧保留并照常交付界面。
        if let Some((old_key, old_id)) = superseded
            && matches!(
                self.values.get(&old_key),
                Some(Entry::Pending { job_id: Some(id), .. }) if *id == old_id
            )
        {
            self.values.remove(&old_key);
            if let Some(pos) = self.order.iter().position(|k| k == &old_key) {
                self.order.remove(pos);
            }
        }
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
        self.values.insert(
            key.clone(),
            Entry::Pending {
                started: Instant::now(),
                job_id,
            },
        );
        None
    }
}

pub(super) struct WorkerReply {
    pub key: Key,
    pub job_id: Option<u64>,
    pub scale_factor: f32,
    pub result: Rendered,
}

type WorkerMessage = Result<WorkerReply, String>;

struct Worker {
    mailbox: Arc<LiveMailbox<Key>>,
    replies: mpsc::Receiver<WorkerMessage>,
}

impl Worker {
    fn start(notify: RenderNotify) -> Self {
        Self::start_with_idle(IDLE_TIMEOUT, notify)
    }

    fn start_with_idle(idle_timeout: Duration, notify: RenderNotify) -> Self {
        let mailbox = Arc::new(LiveMailbox::new());
        let worker_mailbox = Arc::clone(&mailbox);
        let (output, replies) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("pumice-math".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                if let Err(error) = engine::run(worker_mailbox, &output, notify, idle_timeout) {
                    let _ = output.send(Err(format!("无法启动数学渲染器：{error:#}")));
                }
            });
        Self { mailbox, replies }
    }

    fn send(&self, key: Key, job_id: Option<u64>, scale_factor: f32) -> SendResult<Key> {
        self.mailbox.send(key, job_id, scale_factor)
    }
}

pub(super) fn rasterize(
    reply: Reply,
    key: &Key,
    options: &resvg::usvg::Options<'_>,
    bounds: RasterBounds,
) -> Rendered {
    if ![reply.width, reply.ascent, reply.descent]
        .into_iter()
        .all(f32::is_finite)
        || reply.width <= 0.0
        || reply.ascent + reply.descent <= 0.0
        || reply.svg.len() > 1_500_000
    {
        return Err("公式尺寸超出范围".to_owned());
    }
    let xml = roxmltree::Document::parse(&reply.svg).map_err(|error| error.to_string())?;
    #[cfg(test)]
    if key.tex.contains("点燃") {
        let label = xml
            .descendants()
            .filter_map(|node| node.text().filter(|_| node.has_tag_name("text")))
            .collect::<String>();
        assert!(label.contains("点燃"), "化学反应条件缺失：{label}");
    }
    for node in xml.descendants().filter(roxmltree::Node::is_element) {
        if !matches!(
            node.tag_name().name(),
            "svg"
                | "g"
                | "path"
                | "defs"
                | "use"
                | "rect"
                | "line"
                | "polygon"
                | "polyline"
                | "circle"
                | "ellipse"
                | "text"
                | "tspan"
        ) || node.attributes().any(|attr| {
            (attr.name() == "href" && !attr.value().starts_with('#'))
                || attr.name().starts_with("on")
                || attr.value().to_ascii_lowercase().contains("url(")
        }) {
            return Err("公式包含不兼容的 SVG 元素".to_owned());
        }
    }
    let ink = if key.dark { "#e8e8e8" } else { "#242424" };
    let svg: Arc<str> = Arc::from(reply.svg.replace("currentColor", ink));
    let tree = resvg::usvg::Tree::from_str(svg.as_ref(), options)
        .map_err(|error| error.to_string())?;
    let unit = (key.em_x10 as f32 / 10.0) / 1000.0;
    let width = reply.width * unit;
    let ascent = reply.ascent * unit;
    let descent = reply.descent * unit;
    let height = ascent + descent;
    let raster = svg_raster::rasterize_tree_to_render_image(&tree, width, height, bounds).map_err(
        |error| {
            if error == "图像尺寸超出限制" {
                "公式图像过大".to_owned()
            } else {
                error
            }
        },
    )?;
    Ok(FormulaImage {
        image: raster.image,
        svg,
        width: px(width),
        ascent: px(ascent),
        descent: px(descent),
        raster_scale: raster.scale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        task::Context as TaskContext,
    };

    fn render_sync(worker: &Worker, key: &Key) -> WorkerReply {
        assert!(matches!(
            worker.send(key.clone(), None, DEFAULT_DISPLAY_SCALE),
            SendResult::Queued { .. }
        ));
        worker
            .replies
            .recv_timeout(Duration::from_secs(20))
            .unwrap()
            .unwrap()
    }

    fn wait_until_rendered(renderer: &MathRenderer, key: &Key, editing: bool) -> Rendered {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if let Some(result) = renderer.get(key, true, editing) {
                return result;
            }
            if !renderer.pending() {
                break;
            }
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        match renderer.get(key, true, editing) {
            Some(result) => result,
            None => panic!("公式渲染等待超时：{key:?}"),
        }
    }

    #[test]
    fn quickjs_renders_all_seven_sample_formulas() {
        let worker = Worker::start(RenderNotify::default());
        let cases = [
            (MathKind::Inline, r"E = mc^2"),
            (MathKind::Inline, r"A = \pi r^2"),
            (MathKind::Inline, r"\pi \approx 3.14159"),
            (
                MathKind::Display,
                r"\int_{-\infty}^{\infty} e^{-x^2} \, dx = \sqrt{\pi}",
            ),
            (
                MathKind::Display,
                r"\begin{aligned}
\nabla \cdot \mathbf{E} &= \frac{\rho}{\varepsilon_0} \\
\nabla \cdot \mathbf{B} &= 0 \\
\nabla \times \mathbf{E} &= -\frac{\partial \mathbf{B}}{\partial t} \\
\nabla \times \mathbf{B} &= \mu_0 \mathbf{J} + \mu_0 \varepsilon_0 \frac{\partial \mathbf{E}}{\partial t}
\end{aligned}",
            ),
            (
                MathKind::Display,
                r"\mathbf{A} = \begin{pmatrix}
a_{11} & a_{12} & \cdots & a_{1n} \\
a_{21} & a_{22} & \cdots & a_{2n} \\
\vdots & \vdots & \ddots & \vdots \\
a_{m1} & a_{m2} & \cdots & a_{mn}
\end{pmatrix}",
            ),
            (MathKind::Display, r"\ce{2H2 + O2 ->[点燃] 2H2O}"),
        ];
        let output = std::env::var_os("PUMICE_MATH_TEST_IMAGES");
        for (index, (kind, tex)) in cases.into_iter().enumerate() {
            let start = Instant::now();
            let key = Key {
                tex: tex.to_owned(),
                kind,
                em_x10: 160,
                dark: false,
            };
            let reply = render_sync(&worker, &key);
            assert_eq!(reply.key, key);
            let image = reply.result.unwrap_or_else(|error| panic!("{tex}: {error}"));
            let dims = image.image.size(0);
            assert!(dims.width.0 > 70 && dims.height.0 > 5);
            let bytes = image.image.as_bytes(0).unwrap();
            assert!(bytes.chunks_exact(4).any(|pixel| pixel[3] != 0));
            if let Some(dir) = &output {
                let mut rgba = bytes.to_owned();
                for pixel in rgba.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                let path = std::path::Path::new(dir).join(format!("formula-{}.png", index + 1));
                image::save_buffer(
                    path,
                    &rgba,
                    dims.width.0 as u32,
                    dims.height.0 as u32,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            eprintln!(
                "{:?}, {} × {}, {:?}",
                kind,
                dims.width.0,
                dims.height.0,
                start.elapsed()
            );
        }
        // 验证按需动态字形加载与非法命令诊断
        let dynamic = Key {
            tex: r"\mathbb{R} + \mathcal{F} + \mathfrak{g}".into(),
            kind: MathKind::Inline,
            em_x10: 160,
            dark: true,
        };
        let reply = render_sync(&worker, &dynamic);
        assert_eq!(reply.key, dynamic);
        assert!(
            reply.result.is_ok(),
            "动态字形公式应渲染成功：{:?}",
            reply.result.err()
        );

        let invalid = Key {
            tex: r"\undefinedPumiceTest{x}".into(),
            kind: MathKind::Inline,
            em_x10: 160,
            dark: false,
        };
        let reply = render_sync(&worker, &invalid);
        assert!(reply.result.is_err(), "非法命令应返回诊断");
    }

    #[test]
    fn worker_exits_cleanly_on_idle_timeout_and_renderer_restarts() {
        let worker = Worker::start_with_idle(Duration::from_millis(80), RenderNotify::default());
        let key = Key {
            tex: "x^2".into(),
            kind: MathKind::Inline,
            em_x10: 160,
            dark: false,
        };
        let reply = render_sync(&worker, &key);
        assert!(reply.result.is_ok());

        // 空闲超过 80ms 后工作线程应优雅断开以释放 JS 运行时内存。
        assert!(matches!(
            worker.replies.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));

        // 通过 MathRenderer 验证断开后可透明重启并完成后续公式渲染。
        let renderer = MathRenderer::default();
        renderer.cache.borrow_mut().worker = Some(worker);
        assert!(renderer.get(&key, true, false).is_none());
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if !renderer.poll().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            matches!(renderer.get(&key, true, false), Some(Ok(_))),
            "空闲退出后的渲染器应自动重启并产出结果"
        );
    }

    #[test]
    fn render_notify_wakes_immediately_after_worker_finishes() {
        use std::sync::Arc as StdArc;
        use std::task::{Wake, Waker};

        struct FlagWaker(AtomicBool);
        impl Wake for FlagWaker {
            fn wake(self: StdArc<Self>) {
                self.0.store(true, Ordering::Release);
            }
        }

        let renderer = MathRenderer::default();
        let notify = renderer.notifier();
        let flag = StdArc::new(FlagWaker(AtomicBool::new(false)));
        let waker = Waker::from(StdArc::clone(&flag));
        let mut fut = Box::pin(notify.notified());
        let mut cx = TaskContext::from_waker(&waker);
        assert!(fut.as_mut().poll(&mut cx).is_pending());

        let key = Key {
            tex: r"E = mc^2".into(),
            kind: MathKind::Inline,
            em_x10: 160,
            dark: false,
        };
        assert!(renderer.get(&key, true, true).is_none());

        let deadline = Instant::now() + Duration::from_secs(10);
        while !flag.0.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(flag.0.load(Ordering::Acquire), "expected RenderNotify to wake");
        assert!(fut.as_mut().poll(&mut cx).is_ready());
        assert!(!renderer.poll().is_empty());
        assert!(matches!(renderer.get(&key, true, true), Some(Ok(_))));
    }

    #[test]
    fn live_edit_submits_immediately_and_coalesces_backtracked_edits() {
        let renderer = MathRenderer::default();
        let keys: Vec<Key> = (0..6)
            .map(|i| Key {
                tex: format!("x^{i} + y^{i}"),
                kind: MathKind::Inline,
                em_x10: 160,
                dark: false,
            })
            .collect();

        // 0ms 立即派发：editing = true 直接入队，无需等待防抖。
        for key in &keys {
            assert!(renderer.get(key, true, true).is_none());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.pending() && Instant::now() < deadline {
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            renderer.get(keys.last().unwrap(), true, true),
            Some(Ok(_))
        ));

        // 回退到早期可能已被覆盖的键，也必须重新提交且最终渲染成功。
        let backtrack = keys[0].clone();
        if renderer.get(&backtrack, true, true).is_none() {
            let deadline = Instant::now() + Duration::from_secs(10);
            while renderer.pending() && Instant::now() < deadline {
                let _ = renderer.poll();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(matches!(renderer.get(&backtrack, true, true), Some(Ok(_))));
        }
    }

    #[test]
    fn live_raster_preview_keeps_full_dpi_and_rescales_on_higher_dpi() {
        let renderer = MathRenderer::default();
        renderer.set_scale_factor(1.5);
        let key = Key {
            tex: r"\int_0^1 x^2 \, dx = \frac{1}{3}".into(),
            kind: MathKind::Display,
            em_x10: 160,
            dark: false,
        };
        assert!(renderer.get(&key, true, true).is_none());
        let first = match wait_until_rendered(&renderer, &key, true) {
            Ok(image) => image,
            Err(error) => panic!("formula render failed: {error}"),
        };
        // 编辑态至少输出 2.0x 高清位图，不降采样到 1.0x。
        assert!((first.raster_scale - 2.0).abs() < 0.05);

        // 拖动到更高 DPI（例如 250%）屏幕时，丢弃旧位图并按新倍率重绘。
        renderer.set_scale_factor(2.5);
        assert!(renderer.get(&key, true, true).is_none());
        let second = match wait_until_rendered(&renderer, &key, true) {
            Ok(image) => image,
            Err(error) => panic!("formula hi-dpi render failed: {error}"),
        };
        assert!((second.raster_scale - 2.5).abs() < 0.05);
    }

    #[test]
    fn continuous_typing_completes_in_flight_frame_without_starvation() {
        let renderer = MathRenderer::default();
        let make = |tex: &str| Key {
            tex: tex.to_owned(),
            kind: MathKind::Display,
            em_x10: 160,
            dark: false,
        };
        let k1 = make(r"\frac{a}{b}");
        let k2 = make(r"\frac{a+b}{c}");
        let k3 = make(r"\frac{a+b+c}{d}");
        // 先预热一次让 QuickJS/worker 完成初始化并进入空闲等待，确保后续 k1 会被立即取走执行。
        let warm = make("1+1");
        assert!(renderer.get(&warm, true, false).is_none());
        let warmup_deadline = Instant::now() + Duration::from_secs(15);
        while renderer.pending() && Instant::now() < warmup_deadline {
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(renderer.get(&k1, true, true).is_none());
        // 等待 k1 已被工作线程取走后再连续快速覆盖 k2 -> k3。
        std::thread::sleep(Duration::from_millis(5));
        assert!(renderer.get(&k2, true, true).is_none());
        assert!(renderer.get(&k3, true, true).is_none());

        let mut observed_changed = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.pending() && Instant::now() < deadline {
            observed_changed.extend(renderer.poll());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            observed_changed.contains(&k1),
            "expected in-flight k1 to complete"
        );
        assert!(
            observed_changed.contains(&k3),
            "expected latest k3 to complete"
        );
        assert!(renderer.peek_ok(&k1).is_some());
        assert!(renderer.peek_ok(&k3).is_some());
        assert!(renderer.size_hint(&k1).is_some());
    }
}
