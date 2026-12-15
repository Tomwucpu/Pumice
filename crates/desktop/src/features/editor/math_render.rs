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

const MAX_CACHE: usize = 64;
const DEADLINE: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub tex: String,
    pub kind: MathKind,
    pub em: u16,
    pub dark: bool,
}

#[derive(Clone)]
pub(super) struct FormulaImage {
    pub image: Arc<RenderImage>,
    pub width: Pixels,
    pub ascent: Pixels,
    pub descent: Pixels,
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

type Rendered = Result<FormulaImage, String>;

enum Entry {
    Pending(Instant),
    Finished(Rendered),
}

#[derive(Default)]
pub(super) struct MathRenderer {
    cache: RefCell<Cache>,
}

#[derive(Default)]
struct Cache {
    values: HashMap<Key, Entry>,
    order: VecDeque<Key>,
    worker: Option<Worker>,
    failure: Option<String>,
    preview: Option<(Key, Instant)>,
}

impl MathRenderer {
    pub fn get(&self, key: &Key, visible: bool, editing: bool) -> Option<Rendered> {
        let mut cache = self.cache.borrow_mut();
        if let Some(entry) = cache.values.get(key) {
            return match entry {
                Entry::Pending(_) => None,
                Entry::Finished(result) => Some(result.clone()),
            };
        }
        if key.tex.trim().is_empty() {
            return None;
        }
        if key.tex.len() > 10240 {
            return Some(Err("公式源码超过 10 KiB".to_owned()));
        }
        if let Some(reason) = &cache.failure {
            return Some(Err(reason.clone()));
        }
        if !visible {
            return None;
        }
        if editing {
            if cache
                .preview
                .as_ref()
                .is_none_or(|(previous, _)| previous != key)
            {
                cache.preview = Some((key.clone(), Instant::now()));
            }
            return None;
        }
        if cache
            .preview
            .as_ref()
            .is_some_and(|(previous, _)| previous == key)
        {
            cache.preview = None;
        }
        cache.submit(key)
    }

    pub fn poll(&self) -> Vec<Key> {
        let mut cache = self.cache.borrow_mut();
        if cache
            .preview
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= Duration::from_millis(100))
            && let Some((key, _)) = cache.preview.take()
            && cache.failure.is_none()
            && !cache.values.contains_key(&key)
        {
            let _ = cache.submit(&key);
        }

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
                Ok((key, result)) => {
                    if let Some(entry @ Entry::Pending(_)) = cache.values.get_mut(&key) {
                        *entry = Entry::Finished(result);
                        changed.push(key);
                    }
                }
                Err(reason) => cache.failure = Some(reason),
            }
        }

        // 若工作线程因空闲超时优雅退出，且恰好有新提交的 Pending 请求，则透明重启工作线程补发。
        if disconnected && cache.failure.is_none() {
            let pending: Vec<Key> = cache
                .values
                .iter()
                .filter_map(|(key, entry)| match entry {
                    Entry::Pending(started) if started.elapsed() <= DEADLINE => Some(key.clone()),
                    _ => None,
                })
                .collect();
            if !pending.is_empty() {
                let worker = cache.worker.get_or_insert_with(Worker::start);
                for key in pending {
                    if worker.requests.send(key).is_err() {
                        cache.failure = Some("数学渲染器无法启动".to_owned());
                        break;
                    }
                }
            }
        }

        let failure = cache.failure.clone();
        for (key, entry) in &mut cache.values {
            if let Entry::Pending(started) = entry
                && (failure.is_some() || started.elapsed() > DEADLINE)
            {
                *entry = Entry::Finished(Err(failure
                    .clone()
                    .unwrap_or_else(|| "公式渲染超时".to_owned())));
                changed.push(key.clone());
            }
        }
        changed
    }

    pub fn pending(&self) -> bool {
        let cache = self.cache.borrow();
        cache.preview.is_some()
            || cache
                .values
                .values()
                .any(|entry| matches!(entry, Entry::Pending(_)))
    }
}

impl Cache {
    fn submit(&mut self, key: &Key) -> Option<Rendered> {
        if self.values.len() >= MAX_CACHE {
            let i = self
                .order
                .iter()
                .position(|key| matches!(self.values.get(key), Some(Entry::Finished(_))));
            let Some(i) = i else {
                return None;
            };
            if let Some(old) = self.order.remove(i) {
                self.values.remove(&old);
            }
        }
        let sent = self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.requests.send(key.clone()).is_ok());
        if !sent {
            // 首次启动或上次空闲超时已回收：重新拉起工作线程。
            let worker = Worker::start();
            if worker.requests.send(key.clone()).is_err() {
                return Some(Err("数学渲染器无法启动".to_owned()));
            }
            self.worker = Some(worker);
        }
        self.order.push_back(key.clone());
        self.values
            .insert(key.clone(), Entry::Pending(Instant::now()));
        None
    }
}

pub(super) type WorkerReply = Result<(Key, Rendered), String>;

struct Worker {
    requests: mpsc::Sender<Key>,
    replies: mpsc::Receiver<WorkerReply>,
}

impl Worker {
    fn start() -> Self {
        Self::start_with_idle(IDLE_TIMEOUT)
    }

    fn start_with_idle(idle_timeout: Duration) -> Self {
        let (requests, input) = mpsc::channel();
        let (output, replies) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("pumice-math".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                if let Err(error) = engine::run(input, &output, idle_timeout) {
                    let _ = output.send(Err(format!("无法启动数学渲染器：{error:#}")));
                }
            });
        Self { requests, replies }
    }
}

pub(super) fn rasterize(
    reply: Reply,
    key: &Key,
    options: &resvg::usvg::Options<'_>,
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
    let svg = reply.svg.replace("currentColor", ink);
    let tree = resvg::usvg::Tree::from_str(&svg, options).map_err(|error| error.to_string())?;
    let unit = key.em as f32 / 1000.0;
    let width = reply.width * unit;
    let ascent = reply.ascent * unit;
    let descent = reply.descent * unit;
    let height = ascent + descent;
    let scale = 2.0f32.min(4096.0 / width.max(height));
    let w = (width * scale).ceil().max(1.0) as u32;
    let h = (height * scale).ceil().max(1.0) as u32;
    if w as u64 * h as u64 > 8_000_000 {
        return Err("公式图像过大".to_owned());
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).ok_or("无法分配公式图像")?;
    let transform = resvg::tiny_skia::Transform::from_scale(
        w as f32 / tree.size().width(),
        h as f32 / tree.size().height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let mut bytes = pixmap.take();
    // GPUI 需要直通 alpha 的 BGRA 像素。
    for pixel in bytes.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha > 0 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
        pixel.swap(0, 2);
    }
    let image = image::RgbaImage::from_raw(w, h, bytes).ok_or("公式像素格式错误")?;
    Ok(FormulaImage {
        image: Arc::new(RenderImage::new([image::Frame::new(image)])),
        width: px(width),
        ascent: px(ascent),
        descent: px(descent),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quickjs_renders_all_seven_sample_formulas() {
        let worker = Worker::start();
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
                em: 16,
                dark: false,
            };
            worker.requests.send(key.clone()).unwrap();
            let (received, result) = worker
                .replies
                .recv_timeout(Duration::from_secs(20))
                .unwrap()
                .unwrap();
            assert_eq!(received, key);
            let image = result.unwrap_or_else(|error| panic!("{tex}: {error}"));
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
            em: 16,
            dark: true,
        };
        worker.requests.send(dynamic.clone()).unwrap();
        let (received, result) = worker
            .replies
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert_eq!(received, dynamic);
        assert!(result.is_ok(), "动态字形公式应渲染成功：{:?}", result.err());

        let invalid = Key {
            tex: r"\undefinedPumiceTest{x}".into(),
            kind: MathKind::Inline,
            em: 16,
            dark: false,
        };
        worker.requests.send(invalid).unwrap();
        let (_, result) = worker
            .replies
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert!(result.is_err(), "非法命令应返回诊断");
    }

    #[test]
    fn worker_exits_cleanly_on_idle_timeout_and_renderer_restarts() {
        let worker = Worker::start_with_idle(Duration::from_millis(80));
        let key = Key {
            tex: "x^2".into(),
            kind: MathKind::Inline,
            em: 16,
            dark: false,
        };
        worker.requests.send(key.clone()).unwrap();
        let (_, result) = worker
            .replies
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .unwrap();
        assert!(result.is_ok());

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
}
