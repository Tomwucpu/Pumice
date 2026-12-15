//! 后台纯 Rust Mermaid 渲染引擎（基于 merman），带 32 MiB 像素字节预算 LRU 缓存与 45s 空闲回收。

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use gpui::RenderImage;
use merman::{
    MermaidConfig, OperationControl, RenderError, Renderer, SvgOutput,
    svg::{NativeMathFallbackPolicy, RenderCapability, SvgPipeline, TextMeasurementPolicy},
    theme::Color,
};

use super::svg_raster::{self, FontState, RasterBounds};

const MAX_CACHE_ITEMS: usize = 48;
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 64 * 1024;
const EDIT_DEBOUNCE: Duration = Duration::from_millis(180);
const DEADLINE: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct DiagramKey {
    pub source: String,
    pub dark: bool,
}

#[derive(Clone)]
pub(super) struct DiagramImage {
    pub image: Arc<RenderImage>,
    pub width: f32,
    pub height: f32,
    pub byte_len: usize,
}

pub(super) type RenderedDiagram = Result<DiagramImage, String>;

enum Entry {
    Pending(Instant),
    Finished(RenderedDiagram),
}

#[derive(Default)]
pub(super) struct DiagramRenderer {
    cache: RefCell<Cache>,
}

#[derive(Default)]
struct Cache {
    values: HashMap<DiagramKey, Entry>,
    order: VecDeque<DiagramKey>,
    total_bytes: usize,
    /// 即使图片被 LRU 淘汰仍保留逻辑尺寸，供视口外块保持稳定滚动高度。
    size_hints: HashMap<DiagramKey, (f32, f32)>,
    worker: Option<Worker>,
    failure: Option<String>,
    preview: Option<(DiagramKey, Instant)>,
    max_bytes_override: Option<usize>,
}

impl DiagramRenderer {
    pub fn get(&self, key: &DiagramKey, visible: bool, editing: bool) -> Option<RenderedDiagram> {
        let mut cache = self.cache.borrow_mut();
        if let Some(entry) = cache.values.get(key) {
            return match entry {
                Entry::Pending(_) => None,
                Entry::Finished(result) => {
                    let out = result.clone();
                    cache.touch(key);
                    Some(out)
                }
            };
        }
        if key.source.trim().is_empty() {
            return None;
        }
        if key.source.len() > MAX_SOURCE_BYTES {
            return Some(Err("Mermaid 源码超过 64 KiB".to_owned()));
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

    pub fn size_hint(&self, key: &DiagramKey) -> Option<(f32, f32)> {
        let cache = self.cache.borrow();
        if let Some(Entry::Finished(Ok(img))) = cache.values.get(key) {
            return Some((img.width, img.height));
        }
        cache.size_hints.get(key).copied()
    }

    pub fn poll(&self) -> Vec<DiagramKey> {
        let mut cache = self.cache.borrow_mut();
        if cache
            .preview
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= EDIT_DEBOUNCE)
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
                    if let Ok(ref img) = result {
                        cache.size_hints.insert(key.clone(), (img.width, img.height));
                        cache.total_bytes = cache.total_bytes.saturating_add(img.byte_len);
                    }
                    if let Some(entry @ Entry::Pending(_)) = cache.values.get_mut(&key) {
                        *entry = Entry::Finished(result);
                        changed.push(key);
                    }
                }
                Err(reason) => cache.failure = Some(reason),
            }
        }

        if disconnected && cache.failure.is_none() {
            let pending: Vec<DiagramKey> = cache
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
                        cache.failure = Some("图表渲染器无法启动".to_owned());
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
                    .unwrap_or_else(|| "Mermaid 渲染超时".to_owned())));
                changed.push(key.clone());
            }
        }

        cache.evict_to_budget(None);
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
    fn max_bytes(&self) -> usize {
        self.max_bytes_override.unwrap_or(MAX_CACHE_BYTES)
    }

    fn touch(&mut self, key: &DiagramKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
    }

    fn evict_to_budget(&mut self, incoming_extra_slots: Option<usize>) {
        let max_items = MAX_CACHE_ITEMS.saturating_sub(incoming_extra_slots.unwrap_or(0));
        let max_bytes = self.max_bytes();
        while self.values.len() > max_items || self.total_bytes > max_bytes {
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
            if let Some(Entry::Finished(Ok(img))) = self.values.remove(&old) {
                self.total_bytes = self.total_bytes.saturating_sub(img.byte_len);
            }
        }
    }

    fn submit(&mut self, key: &DiagramKey) -> Option<RenderedDiagram> {
        self.evict_to_budget(Some(1));
        let sent = self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.requests.send(key.clone()).is_ok());
        if !sent {
            let worker = Worker::start();
            if worker.requests.send(key.clone()).is_err() {
                return Some(Err("图表渲染器无法启动".to_owned()));
            }
            self.worker = Some(worker);
        }
        self.order.push_back(key.clone());
        self.values
            .insert(key.clone(), Entry::Pending(Instant::now()));
        None
    }
}

type WorkerReply = Result<(DiagramKey, RenderedDiagram), String>;

struct Worker {
    requests: mpsc::Sender<DiagramKey>,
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
            .name("pumice-diagram".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                run_worker(input, &output, idle_timeout);
            });
        Self { requests, replies }
    }
}

fn run_worker(
    input: mpsc::Receiver<DiagramKey>,
    output: &mpsc::Sender<WorkerReply>,
    idle_timeout: Duration,
) {
    let mut fonts = FontState::new();
    let mut session: Option<MermanSession> = None;
    loop {
        let key = match input.recv_timeout(idle_timeout) {
            Ok(key) => key,
            // 空闲超时或通道关闭时退出线程，释放 FontState 的 memmap 字体映射与 merman 渲染器会话。
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let result = match session.as_ref() {
            Some(active) => render_diagram_with_session(&key, active, &mut fonts),
            None => match MermanSession::new() {
                Ok(active) => {
                    let out = render_diagram_with_session(&key, &active, &mut fonts);
                    session = Some(active);
                    out
                }
                Err(err) => Err(err),
            },
        };
        if output.send(Ok((key, result))).is_err() {
            return;
        }
    }
}

/// 卡片背景底色（与 `ui/theme/presets.rs` 中 `panel_bg` 一致），使图表与编辑卡片自然融合。
const LIGHT_CARD_BG: Color = Color::rgb(0xf8, 0xf9, 0xfc);
const DARK_CARD_BG: Color = Color::rgb(0x1f, 0x22, 0x29);

struct MermanSession {
    light: Renderer,
    dark: Renderer,
}

impl MermanSession {
    fn new() -> Result<Self, String> {
        Ok(Self {
            light: build_merman_renderer(false)?,
            dark: build_merman_renderer(true)?,
        })
    }

    fn renderer(&self, dark: bool) -> &Renderer {
        if dark { &self.dark } else { &self.light }
    }
}

fn build_merman_renderer(dark: bool) -> Result<Renderer, String> {
    let (mermaid_theme, panel_bg) = if dark {
        ("dark", DARK_CARD_BG)
    } else {
        ("default", LIGHT_CARD_BG)
    };
    // 禁用 <foreignObject> 并启用公式标签文本回退，确保输出可由 resvg 0.45.1 直接光栅化，同时保持 NativeCompact 可用。
    let pipeline =
        SvgPipeline::resvg_safe().with_native_math_fallback(NativeMathFallbackPolicy::FallbackToSourceText);
    // 默认采用 Mermaid 经典主题（浅色 default / 深色 dark）；不全局锁定 layout: dagre，使 Mindmap 默认走四周展开的 cose-bilkent 布局。
    let site_config = MermaidConfig::from_value(serde_json::json!({
        "theme": mermaid_theme,
        "htmlLabels": false,
        "flowchart": { "htmlLabels": false },
        "fontFamily": "\"Microsoft YaHei\", \"Segoe UI\", \"DejaVu Sans\", sans-serif",
    }));

    Renderer::builder()
        .fast_defaults()
        .with_site_config(site_config)
        .with_svg_pipeline(pipeline)
        .with_background(panel_bg)
        .with_text_measurement_policy(TextMeasurementPolicy::deterministic())
        .build()
        .map_err(|err| format!("Mermaid 渲染器初始化失败：{err}"))
}

fn render_svg_resvg_safe(renderer: &Renderer, source: &str) -> Result<SvgOutput, String> {
    let request = renderer.default_svg_request();
    match renderer.render_svg_with(source, request, OperationControl::new()) {
        Ok(output) => Ok(output),
        Err(RenderError::Svg(err))
            if err.missing_capability() == Some(RenderCapability::Math) && source.contains("$$") =>
        {
            // 未编译 merman/math 特性时，将 $$ 转义为 HTML 实体以平滑回退为纯文本标签。
            let escaped = source.replace("$$", "&#36;&#36;");
            renderer
                .render_svg_with(&escaped, renderer.default_svg_request(), OperationControl::new())
                .map_err(|fallback_err| format!("Mermaid 语法或渲染错误：{fallback_err}"))
        }
        Err(err) => Err(format!("Mermaid 语法或渲染错误：{err}")),
    }
}

fn render_diagram_with_session(
    key: &DiagramKey,
    session: &MermanSession,
    fonts: &mut FontState,
) -> RenderedDiagram {
    let source = key.source.trim();
    if source.is_empty() {
        return Err("空 Mermaid 图表".to_owned());
    }
    let renderer = session.renderer(key.dark);
    let output = render_svg_resvg_safe(renderer, source)?;
    let svg = output.svg();
    if svg.len() > 4_000_000 {
        return Err("Mermaid SVG 输出过大".to_owned());
    }
    if !source.is_ascii() || svg.contains("<text") {
        fonts.ensure_cjk_font();
    }
    let tree = resvg::usvg::Tree::from_str(svg, &fonts.options)
        .map_err(|err| format!("SVG 解析失败：{err}"))?;
    let size = tree.size();
    let width = size.width().max(1.0);
    let height = size.height().max(1.0);
    let raster = svg_raster::rasterize_tree_to_render_image(
        &tree,
        width,
        height,
        RasterBounds::DIAGRAM,
    )?;
    Ok(DiagramImage {
        image: raster.image,
        width,
        height,
        byte_len: raster.byte_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use merman::theme::ThemeMode;

    #[test]
    fn renders_welcome_sample_diagrams_with_cjk_and_themes() {
        let cases = [
            "graph TD\n    A[开始测试] --> B{偏好设置?}\n    B -- 是 --> C[完整渲染]\n    B -- 否 --> D[前往设置]\n    D --> C",
            "sequenceDiagram\n    autonumber\n    actor User as 用户\n    participant Editor as 编辑器\n    User->>Editor: 输入源码\n    Editor-->>User: 实时渲染",
            "gantt\n    title 功能测试计划\n    dateFormat YYYY-MM-DD\n    section 基础\n    文本测试 :done, d1, 2026-12-01, 2d\n    表格测试 :active, d2, after d1, 2d",
            "pie title 内容占比\n    \"文本\" : 40\n    \"代码块\" : 25\n    \"图表\" : 35",
            "mindmap\n  root((Pumice))\n    基础语法\n      标题\n      列表\n    可视化\n      Mermaid",
        ];
        let session = MermanSession::new().expect("merman session init");
        let mut fonts = FontState::new();
        for dark in [false, true] {
            for src in cases {
                let key = DiagramKey {
                    source: src.to_owned(),
                    dark,
                };
                let img = render_diagram_with_session(&key, &session, &mut fonts)
                    .unwrap_or_else(|e| panic!("dark={dark} failed for {src}: {e}"));
                assert!(img.width > 20.0 && img.height > 20.0);
                assert!(img.byte_len > 0);
            }
        }
    }

    #[test]
    fn reports_invalid_syntax_and_renders_cjk_and_source_theme_and_math_fallback() {
        let session = MermanSession::new().expect("merman session init");
        let mut fonts = FontState::new();
        let bad = DiagramKey {
            source: "flowchart TD\n    subgraph unclosed\n    A --> B".to_owned(),
            dark: false,
        };
        assert!(render_diagram_with_session(&bad, &session, &mut fonts).is_err());

        let good = DiagramKey {
            source: "flowchart LR\n    开始 --> 结束".to_owned(),
            dark: false,
        };
        let img = render_diagram_with_session(&good, &session, &mut fonts).unwrap();
        assert!(img.width > 0.0 && img.height > 0.0 && img.byte_len > 0);

        // 验证默认采用 Mermaid 经典深浅主题，且源码显式 theme 可覆盖站点默认
        let default_out = render_svg_resvg_safe(session.renderer(false), "flowchart LR\n    A --> B")
            .expect("classic default theme");
        assert_eq!(default_out.theme_outcome().mode, ThemeMode::MermaidParity);
        let dark_out = render_svg_resvg_safe(session.renderer(true), "flowchart LR\n    A --> B")
            .expect("classic dark theme");
        assert_eq!(dark_out.theme_outcome().mode, ThemeMode::MermaidParity);
        assert_ne!(default_out.svg(), dark_out.svg());

        let sourced = "%%{init: {\"theme\": \"forest\"}}%%\nflowchart LR\n    A --> B";
        let out = session
            .renderer(false)
            .render_svg_with(
                sourced,
                session.renderer(false).default_svg_request(),
                OperationControl::new(),
            )
            .expect("source theme override");
        assert_eq!(out.theme_outcome().mode, ThemeMode::MermaidParity);
        assert_ne!(out.svg(), default_out.svg());

        // 验证含 $$...$$ 公式文本节点在禁用 merman/math 时平稳回退纯文本
        let with_math = DiagramKey {
            source: "flowchart LR\n    A[\"$$x^2 + y^2$$\"] --> B[完成]".to_owned(),
            dark: true,
        };
        let math_img = render_diagram_with_session(&with_math, &session, &mut fonts)
            .expect("math fallback to text");
        assert!(math_img.width > 0.0 && math_img.byte_len > 0);

        // 验证 Mindmap 默认走四周展开的 cose-bilkent 放射布局，而非强制向下树状 dagre
        let mindmap_src = "mindmap\n  root((中心主题))\n    分支一\n      子节点A\n    分支二\n      子节点B\n    分支三\n      子节点C\n    分支四\n      子节点D";
        let cose_out = render_svg_resvg_safe(session.renderer(false), mindmap_src)
            .expect("cose-bilkent mindmap");
        let dagre_out = render_svg_resvg_safe(
            session.renderer(false),
            &format!("---\nconfig:\n  layout: dagre\n---\n{mindmap_src}"),
        )
        .expect("dagre mindmap");
        assert_ne!(cose_out.svg(), dagre_out.svg());
    }

    #[test]
    fn evicts_entries_to_byte_budget_and_keeps_size_hints() {
        let renderer = DiagramRenderer::default();
        renderer.cache.borrow_mut().max_bytes_override = Some(60_000);

        let keys: Vec<DiagramKey> = (0..4)
            .map(|i| DiagramKey {
                source: format!("flowchart LR\n    NodeA{i} --> NodeB{i} --> NodeC{i}"),
                dark: false,
            })
            .collect();
        for key in &keys {
            assert!(renderer.get(key, true, false).is_none());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.pending() && Instant::now() < deadline {
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        let cache = renderer.cache.borrow();
        assert!(cache.total_bytes <= 60_000, "bytes={}", cache.total_bytes);
        assert!(cache.values.len() < keys.len());
        drop(cache);
        for key in &keys {
            assert!(renderer.size_hint(key).is_some());
        }
    }

    #[test]
    fn worker_exits_on_idle_and_restarts() {
        let worker = Worker::start_with_idle(Duration::from_millis(80));
        let key = DiagramKey {
            source: "flowchart LR; A-->B".to_owned(),
            dark: false,
        };
        worker.requests.send(key.clone()).unwrap();
        let (_, res) = worker.replies.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(res.is_ok());
        assert!(matches!(
            worker.replies.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));

        let renderer = DiagramRenderer::default();
        renderer.cache.borrow_mut().worker = Some(worker);
        assert!(renderer.get(&key, true, false).is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !renderer.poll().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(renderer.get(&key, true, false), Some(Ok(_))));
    }
}
