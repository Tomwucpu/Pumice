//! 后台纯 Rust Mermaid 渲染引擎（基于 merman），带 32 MiB 像素字节预算 LRU 缓存与 45s 空闲回收。

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    future::Future,
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    task::{Context as TaskContext, Poll, Waker},
    time::{Duration, Instant},
};

use gpui::RenderImage;
use merman::{
    DrawList, MermaidConfig, OperationControl, RenderError, Renderer, SvgOutput,
    svg::{NativeMathFallbackPolicy, RenderCapability, SvgPipeline, TextMeasurementPolicy},
    theme::{
        Appearance, BuiltinPreset, Color, ThemeCompiler, ThemeDocument, ThemePrecedence,
        ThemeSelection,
    },
};

use super::{
    diagram_vector,
    svg_raster::{self, FontState, RasterBounds},
};

const MAX_CACHE_ITEMS: usize = 48;
const MAX_CACHE_BYTES: usize = 48 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 64 * 1024;
const DEFAULT_DISPLAY_SCALE: f32 = 2.0;
const DEADLINE: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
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
    pub raster_scale: f32,
}

#[derive(Clone)]
pub(super) enum DiagramGraphic {
    Vector(Arc<DrawList>),
    Raster(DiagramImage),
}

impl DiagramGraphic {
    pub fn width(&self) -> f32 {
        match self {
            Self::Vector(list) => list.viewport().width.max(1.0) as f32,
            Self::Raster(img) => img.width,
        }
    }

    pub fn height(&self) -> f32 {
        match self {
            Self::Vector(list) => list.viewport().height.max(1.0) as f32,
            Self::Raster(img) => img.height,
        }
    }

    pub fn byte_len(&self) -> usize {
        match self {
            Self::Vector(list) => list
                .groups()
                .iter()
                .map(|g| g.items.len() * 128 + 64)
                .sum::<usize>()
                .max(1024),
            Self::Raster(img) => img.byte_len,
        }
    }
}

pub(super) type RenderedDiagram = Result<DiagramGraphic, String>;

enum Entry {
    Pending {
        started: Instant,
        job_id: Option<u64>,
    },
    Finished(RenderedDiagram),
}

/// 轻量级纯 `std` 异步唤醒器，供后台渲染线程在产出结果时立即唤醒 GPUI 任务。
#[derive(Clone, Default)]
pub(super) struct RenderNotify {
    inner: Arc<NotifyInner>,
}

#[derive(Default)]
struct NotifyInner {
    pending: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl RenderNotify {
    pub fn wake(&self) {
        self.inner.pending.store(true, Ordering::Release);
        if let Some(waker) = self
            .inner
            .waker
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
        {
            waker.wake();
        }
    }

    pub fn notified(&self) -> Notified {
        Notified {
            notify: self.clone(),
        }
    }
}

pub(super) struct Notified {
    notify: RenderNotify,
}

impl Future for Notified {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.notify.inner.pending.swap(false, Ordering::AcqRel) {
            return Poll::Ready(());
        }
        if let Ok(mut guard) = self.notify.inner.waker.lock() {
            if self.notify.inner.pending.swap(false, Ordering::AcqRel) {
                return Poll::Ready(());
            }
            match guard.as_mut() {
                Some(existing) if existing.will_wake(cx.waker()) => {}
                _ => *guard = Some(cx.waker().clone()),
            }
        }
        Poll::Pending
    }
}

#[derive(Default)]
pub(super) struct DiagramRenderer {
    cache: RefCell<Cache>,
}

struct Cache {
    values: HashMap<DiagramKey, Entry>,
    order: VecDeque<DiagramKey>,
    total_bytes: usize,
    /// 即使图片被 LRU 淘汰仍保留逻辑尺寸，供视口外块保持稳定滚动高度。
    size_hints: HashMap<DiagramKey, (f32, f32)>,
    worker: Option<Worker>,
    notify: RenderNotify,
    failure: Option<String>,
    /// 最近一次被最新编辑抢占的实时预览键与任务 ID（已废弃，由队列返回精确覆盖项）。
    next_job_id: u64,
    display_scale: f32,
    max_bytes_override: Option<usize>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            size_hints: HashMap::new(),
            worker: None,
            notify: RenderNotify::default(),
            failure: None,
            next_job_id: 0,
            display_scale: DEFAULT_DISPLAY_SCALE,
            max_bytes_override: None,
        }
    }
}

fn normalize_display_scale(scale_factor: f32) -> f32 {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return DEFAULT_DISPLAY_SCALE;
    }
    ((scale_factor.clamp(2.0, 3.0) * 4.0).ceil() / 4.0).clamp(2.0, 3.0)
}

impl DiagramRenderer {
    /// 同步当前窗口显示缩放率；若高于既有光栅缓存分辨率，则清理旧低分位图以按新 DPI 重绘（矢量缓存不受影响）。
    pub fn set_scale_factor(&self, scale_factor: f32) {
        let target = normalize_display_scale(scale_factor);
        let mut cache = self.cache.borrow_mut();
        if target <= cache.display_scale + 0.01 {
            return;
        }
        cache.display_scale = target;
        let stale: Vec<DiagramKey> = cache
            .values
            .iter()
            .filter_map(|(k, entry)| match entry {
                Entry::Finished(Ok(DiagramGraphic::Raster(img)))
                    if img.raster_scale + 0.01 < target =>
                {
                    Some(k.clone())
                }
                _ => None,
            })
            .collect();
        for key in stale {
            if let Some(Entry::Finished(Ok(graphic))) = cache.values.remove(&key) {
                cache.total_bytes = cache.total_bytes.saturating_sub(graphic.byte_len());
            }
            if let Some(pos) = cache.order.iter().position(|k| k == &key) {
                cache.order.remove(pos);
            }
        }
    }

    pub fn get(&self, key: &DiagramKey, visible: bool, editing: bool) -> Option<RenderedDiagram> {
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
        cache.submit(key, editing)
    }

    pub fn size_hint(&self, key: &DiagramKey) -> Option<(f32, f32)> {
        let cache = self.cache.borrow();
        if let Some(Entry::Finished(Ok(graphic))) = cache.values.get(key) {
            return Some((graphic.width(), graphic.height()));
        }
        cache.size_hints.get(key).copied()
    }

    pub fn peek_ok(&self, key: &DiagramKey) -> Option<DiagramGraphic> {
        let cache = self.cache.borrow();
        match cache.values.get(key) {
            Some(Entry::Finished(Ok(graphic))) => Some(graphic.clone()),
            _ => None,
        }
    }

    pub fn notifier(&self) -> RenderNotify {
        self.cache.borrow().notify.clone()
    }

    pub fn poll(&self) -> Vec<DiagramKey> {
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
                Ok(WorkerReply::Rendered { key, result }) => {
                    if let Ok(ref graphic) = result {
                        cache
                            .size_hints
                            .insert(key.clone(), (graphic.width(), graphic.height()));
                    }
                    let stale_raster = matches!(
                        &result,
                        Ok(DiagramGraphic::Raster(img)) if img.raster_scale + 0.01 < cache.display_scale
                    );
                    if stale_raster {
                        if let Some(Entry::Pending { job_id, .. }) = cache.values.remove(&key) {
                            if let Some(pos) = cache.order.iter().position(|k| k == &key) {
                                cache.order.remove(pos);
                            }
                            let _ = cache.submit(&key, job_id.is_some());
                        }
                        continue;
                    }
                    let mut byte_delta: Option<(usize, usize)> = None;
                    if let Some(entry) = cache.values.get_mut(&key) {
                        if matches!(entry, Entry::Pending { .. }) {
                            let add = result.as_ref().map_or(0, DiagramGraphic::byte_len);
                            *entry = Entry::Finished(result);
                            byte_delta = Some((0, add));
                            changed.push(key);
                        }
                    } else if let Ok(ref graphic) = result {
                        let add = graphic.byte_len();
                        cache.order.push_back(key.clone());
                        cache.values.insert(key.clone(), Entry::Finished(result));
                        byte_delta = Some((0, add));
                        changed.push(key);
                    }
                    if let Some((sub, add)) = byte_delta {
                        cache.total_bytes = cache.total_bytes.saturating_sub(sub).saturating_add(add);
                    }
                }
                Ok(WorkerReply::Cancelled { key, job_id }) => {
                    if matches!(
                        cache.values.get(&key),
                        Some(Entry::Pending { job_id: current_id, .. }) if *current_id == Some(job_id)
                    ) {
                        cache.values.remove(&key);
                        if let Some(pos) = cache.order.iter().position(|k| k == &key) {
                            cache.order.remove(pos);
                        }
                    }
                }
                Err(reason) => cache.failure = Some(reason),
            }
        }

        if disconnected && cache.failure.is_none() {
            let pending: Vec<(DiagramKey, Option<u64>)> = cache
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
                        cache.failure = Some("图表渲染器无法启动".to_owned());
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
                    .unwrap_or_else(|| "Mermaid 渲染超时".to_owned())));
                changed.push(key.clone());
            }
        }

        cache.evict_to_budget(None);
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
            if let Some(Entry::Finished(Ok(graphic))) = self.values.remove(&old) {
                self.total_bytes = self.total_bytes.saturating_sub(graphic.byte_len());
            }
        }
    }

    fn submit(&mut self, key: &DiagramKey, editing: bool) -> Option<RenderedDiagram> {
        self.evict_to_budget(Some(1));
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
                    SendResult::Closed => return Some(Err("图表渲染器无法启动".to_owned())),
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

enum WorkerReply {
    Rendered {
        key: DiagramKey,
        result: RenderedDiagram,
    },
    Cancelled {
        key: DiagramKey,
        job_id: u64,
    },
}

type WorkerMessage = Result<WorkerReply, String>;

#[derive(Default)]
struct SharedQueue {
    live: Option<(DiagramKey, u64, f32)>,
    cards: VecDeque<(DiagramKey, f32)>,
    closed: bool,
}

enum SendResult {
    Queued {
        superseded: Option<(DiagramKey, u64)>,
    },
    Closed,
}

struct SharedMailbox {
    queue: Mutex<SharedQueue>,
    cvar: Condvar,
}

impl SharedMailbox {
    fn new() -> Self {
        Self {
            queue: Mutex::new(SharedQueue::default()),
            cvar: Condvar::new(),
        }
    }
}

struct Worker {
    mailbox: Arc<SharedMailbox>,
    replies: mpsc::Receiver<WorkerMessage>,
}

impl Worker {
    fn start(notify: RenderNotify) -> Self {
        Self::start_with_idle(IDLE_TIMEOUT, notify)
    }

    fn start_with_idle(idle_timeout: Duration, notify: RenderNotify) -> Self {
        let mailbox = Arc::new(SharedMailbox::new());
        let worker_mailbox = Arc::clone(&mailbox);
        let (output, replies) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("pumice-diagram".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                run_worker(worker_mailbox, &output, notify, idle_timeout);
            });
        Self { mailbox, replies }
    }

    fn send(&self, key: DiagramKey, job_id: Option<u64>, scale_factor: f32) -> SendResult {
        let Ok(mut guard) = self.mailbox.queue.lock() else {
            return SendResult::Closed;
        };
        if guard.closed {
            return SendResult::Closed;
        }
        let mut superseded = None;
        if let Some(id) = job_id {
            // 不打断正在执行的上一帧，让其完成并立刻刷新预览；仅合并等待槽位中尚未开始的旧输入。
            if let Some((old_key, old_id, _)) = guard.live.take()
                && old_key != key
            {
                superseded = Some((old_key, old_id));
            }
            guard.live = Some((key, id, scale_factor));
        } else if let Some(existing) = guard.cards.iter_mut().find(|(k, _)| *k == key) {
            existing.1 = existing.1.max(scale_factor);
        } else {
            guard.cards.push_back((key, scale_factor));
        }
        self.mailbox.cvar.notify_one();
        SendResult::Queued { superseded }
    }
}

enum NextJob {
    Live {
        key: DiagramKey,
        job_id: u64,
        scale_factor: f32,
    },
    Card {
        key: DiagramKey,
        scale_factor: f32,
    },
}

fn run_worker(
    mailbox: Arc<SharedMailbox>,
    output: &mpsc::Sender<WorkerMessage>,
    notify: RenderNotify,
    idle_timeout: Duration,
) {
    let mut fonts = FontState::new();
    let mut session: Option<MermanSession> = None;
    loop {
        let next = {
            let Ok(mut guard) = mailbox.queue.lock() else {
                return;
            };
            let wait_start = Instant::now();
            loop {
                if let Some((key, job_id, scale_factor)) = guard.live.take() {
                    break NextJob::Live {
                        key,
                        job_id,
                        scale_factor,
                    };
                }
                if let Some((key, scale_factor)) = guard.cards.pop_front() {
                    break NextJob::Card { key, scale_factor };
                }
                let remaining = idle_timeout.saturating_sub(wait_start.elapsed());
                if remaining.is_zero() {
                    guard.closed = true;
                    return;
                }
                let Ok((next_guard, timeout)) = mailbox.cvar.wait_timeout(guard, remaining) else {
                    return;
                };
                guard = next_guard;
                if timeout.timed_out() && guard.live.is_none() && guard.cards.is_empty() {
                    guard.closed = true;
                    return;
                }
            }
        };

        let (key, live_job_id, scale_factor) = match next {
            NextJob::Live {
                key,
                job_id,
                scale_factor,
            } => (key, Some(job_id), scale_factor),
            NextJob::Card { key, scale_factor } => (key, None, scale_factor),
        };

        let bounds = RasterBounds::diagram_for_dpi(scale_factor);
        let control = OperationControl::new();
        let outcome = match session.as_ref() {
            Some(active) => render_diagram_with_session(&key, active, &mut fonts, control, bounds),
            None => match MermanSession::new() {
                Ok(active) => {
                    let out = render_diagram_with_session(&key, &active, &mut fonts, control, bounds);
                    session = Some(active);
                    out
                }
                Err(err) => RenderOutcome::Finished(Err(err)),
            },
        };

        let reply = match outcome {
            RenderOutcome::Finished(result) => Ok(WorkerReply::Rendered { key, result }),
            RenderOutcome::Cancelled => {
                if let Some(job_id) = live_job_id {
                    Ok(WorkerReply::Cancelled { key, job_id })
                } else {
                    continue;
                }
            }
        };
        if output.send(reply).is_err() {
            return;
        }
        notify.wake();
    }
}

/// 卡片背景底色（与 `ui/theme/presets.rs` 中 `panel_bg` 一致），使图表与编辑卡片自然融合。
const LIGHT_CARD_BG: Color = Color::rgb(0xf8, 0xf9, 0xfc);
const DARK_CARD_BG: Color = Color::rgb(0x1f, 0x22, 0x29);

struct MermanSession {
    light: Renderer,
    dark: Renderer,
    draw_list_light: Renderer,
    draw_list_dark: Renderer,
}

impl MermanSession {
    fn new() -> Result<Self, String> {
        Ok(Self {
            light: build_merman_renderer(false, false)?,
            dark: build_merman_renderer(true, false)?,
            draw_list_light: build_merman_renderer(false, true)?,
            draw_list_dark: build_merman_renderer(true, true)?,
        })
    }

    fn renderer(&self, dark: bool) -> &Renderer {
        if dark { &self.dark } else { &self.light }
    }

    fn draw_list_renderer(&self, dark: bool) -> &Renderer {
        if dark {
            &self.draw_list_dark
        } else {
            &self.draw_list_light
        }
    }
}

fn build_flat_studio_theme(appearance: Appearance) -> Result<ThemeSelection, String> {
    let mut doc: serde_json::Value = serde_json::from_str(BuiltinPreset::Studio.json())
        .map_err(|err| format!("Mermaid Studio 主题解析失败：{err}"))?;
    if let Some(form) = doc.get_mut("form").and_then(serde_json::Value::as_object_mut) {
        form.insert(
            "elevation".to_owned(),
            serde_json::Value::String("flat".to_owned()),
        );
    }
    let parsed: ThemeDocument = serde_json::from_value(doc)
        .map_err(|err| format!("Mermaid Studio 主题结构化失败：{err}"))?;
    let resolved = ThemeCompiler::new()
        .compile(&parsed, Some(appearance))
        .map_err(|err| format!("Mermaid Studio 扁平主题编译失败：{err}"))?;
    Ok(ThemeSelection::compiled(resolved))
}

fn build_merman_renderer(dark: bool, compact_draw_list: bool) -> Result<Renderer, String> {
    let (appearance, panel_bg) = if dark {
        (Appearance::Dark, DARK_CARD_BG)
    } else {
        (Appearance::Light, LIGHT_CARD_BG)
    };
    let theme = if compact_draw_list {
        // DrawList / NativeCompact 路径不支持 Studio 的软阴影 filter，保留 Studio 色板并将 elevation 设为 flat。
        build_flat_studio_theme(appearance)?
    } else {
        ThemeSelection::resolved_preset(BuiltinPreset::Studio, Some(appearance))
            .map_err(|err| format!("Mermaid 主题初始化失败：{err}"))?
    }
    .with_precedence(ThemePrecedence::Source)
    .with_background(panel_bg);
    // 启用公式标签文本回退与 resvg 安全管线（由 SvgPipeline::resvg_safe 自动将 <foreignObject> HTML 标签转为纯 SVG 文本，避免 htmlLabels:false 下非 HTML 分词吞掉裸 `>`）。
    let pipeline =
        SvgPipeline::resvg_safe().with_native_math_fallback(NativeMathFallbackPolicy::FallbackToSourceText);
    // 默认采用 Studio 深浅主题与经典样式；不全局锁定 layout: dagre，使 Mindmap 默认走四周展开的 cose-bilkent 布局。
    // DrawList / NativeCompact 路径在 dagre 下要求非 HTML 标签与直线边，故单独注入兼容默认项。
    let site_config = if compact_draw_list {
        MermaidConfig::from_value(serde_json::json!({
            "look": "classic",
            "htmlLabels": false,
            "flowchart": { "htmlLabels": false, "curve": "linear" },
            "fontFamily": "\"Microsoft YaHei\", \"Segoe UI\", \"DejaVu Sans\", sans-serif",
        }))
    } else {
        MermaidConfig::from_value(serde_json::json!({
            "look": "classic",
            "fontFamily": "\"Microsoft YaHei\", \"Segoe UI\", \"DejaVu Sans\", sans-serif",
        }))
    };

    Renderer::builder()
        .with_site_config(site_config)
        .with_svg_pipeline(pipeline)
        .with_native_theme(theme)
        .with_background(panel_bg)
        .with_text_measurement_policy(TextMeasurementPolicy::deterministic())
        .build()
        .map_err(|err| format!("Mermaid 渲染器初始化失败：{err}"))
}

enum RenderOutcome {
    Finished(RenderedDiagram),
    Cancelled,
}

enum SvgRenderOutcome {
    Output(Box<SvgOutput>),
    Cancelled,
    Error(String),
}

fn render_svg_resvg_safe(
    renderer: &Renderer,
    source: &str,
    control: OperationControl,
) -> SvgRenderOutcome {
    let request = renderer.default_svg_request();
    match renderer.render_svg_with(source, request, control.clone()) {
        Ok(output) => SvgRenderOutcome::Output(Box::new(output)),
        Err(RenderError::Cancelled(_)) => SvgRenderOutcome::Cancelled,
        Err(RenderError::Svg(err))
            if err.missing_capability() == Some(RenderCapability::Math) && source.contains("$$") =>
        {
            if control.is_cancelled() {
                return SvgRenderOutcome::Cancelled;
            }
            // 未编译 merman/math 特性时，将 $$ 转义为 HTML 实体以平滑回退为纯文本标签。
            let escaped = source.replace("$$", "&#36;&#36;");
            match renderer.render_svg_with(&escaped, renderer.default_svg_request(), control) {
                Ok(output) => SvgRenderOutcome::Output(Box::new(output)),
                Err(RenderError::Cancelled(_)) => SvgRenderOutcome::Cancelled,
                Err(fallback_err) => {
                    SvgRenderOutcome::Error(format!("Mermaid 语法或渲染错误：{fallback_err}"))
                }
            }
        }
        Err(err) => SvgRenderOutcome::Error(format!("Mermaid 语法或渲染错误：{err}")),
    }
}

enum DrawListOutcome {
    Output(Box<DrawList>),
    Unsupported,
    Cancelled,
    Error(String),
}

fn render_draw_list_fast(
    renderer: &Renderer,
    source: &str,
    control: OperationControl,
) -> DrawListOutcome {
    let request = renderer.default_draw_list_request().with_expand_markers(true);
    match renderer.render_draw_list_with(source, request, control.clone()) {
        Ok(draw_list) => {
            if diagram_vector::supports_draw_list(&draw_list) {
                DrawListOutcome::Output(Box::new(draw_list))
            } else {
                DrawListOutcome::Unsupported
            }
        }
        Err(RenderError::Cancelled(_)) => DrawListOutcome::Cancelled,
        Err(RenderError::Svg(err))
            if err.missing_capability() == Some(RenderCapability::Math) && source.contains("$$") =>
        {
            if control.is_cancelled() {
                return DrawListOutcome::Cancelled;
            }
            let escaped = source.replace("$$", "&#36;&#36;");
            let retry_req = renderer.default_draw_list_request().with_expand_markers(true);
            match renderer.render_draw_list_with(&escaped, retry_req, control) {
                Ok(draw_list) if diagram_vector::supports_draw_list(&draw_list) => {
                    DrawListOutcome::Output(Box::new(draw_list))
                }
                Ok(_) => DrawListOutcome::Unsupported,
                Err(RenderError::Cancelled(_)) => DrawListOutcome::Cancelled,
                Err(RenderError::Svg(_) | RenderError::UnsupportedTarget(_)) => {
                    DrawListOutcome::Unsupported
                }
                Err(fallback_err) => {
                    DrawListOutcome::Error(format!("Mermaid 语法或渲染错误：{fallback_err}"))
                }
            }
        }
        Err(
            RenderError::Svg(_)
            | RenderError::UnsupportedTarget(_)
            | RenderError::PortabilityUnavailableForTarget { .. },
        ) => DrawListOutcome::Unsupported,
        Err(err) => DrawListOutcome::Error(format!("Mermaid 语法或渲染错误：{err}")),
    }
}

fn render_diagram_with_session(
    key: &DiagramKey,
    session: &MermanSession,
    fonts: &mut FontState,
    control: OperationControl,
    bounds: RasterBounds,
) -> RenderOutcome {
    let source = key.source.trim();
    if source.is_empty() {
        return RenderOutcome::Finished(Err("空 Mermaid 图表".to_owned()));
    }
    if control.is_cancelled() {
        return RenderOutcome::Cancelled;
    }
    let renderer = session.renderer(key.dark);
    let draw_list_renderer = session.draw_list_renderer(key.dark);
    match render_draw_list_fast(draw_list_renderer, source, control.clone()) {
        DrawListOutcome::Output(draw_list) => {
            return RenderOutcome::Finished(Ok(DiagramGraphic::Vector(Arc::from(*draw_list))));
        }
        DrawListOutcome::Cancelled => return RenderOutcome::Cancelled,
        DrawListOutcome::Error(err) => return RenderOutcome::Finished(Err(err)),
        DrawListOutcome::Unsupported => {}
    }

    let output = match render_svg_resvg_safe(renderer, source, control.clone()) {
        SvgRenderOutcome::Output(output) => output,
        SvgRenderOutcome::Cancelled => return RenderOutcome::Cancelled,
        SvgRenderOutcome::Error(err) => return RenderOutcome::Finished(Err(err)),
    };
    if control.is_cancelled() {
        return RenderOutcome::Cancelled;
    }
    let svg = output.svg();
    if svg.len() > 4_000_000 {
        return RenderOutcome::Finished(Err("Mermaid SVG 输出过大".to_owned()));
    }
    if !source.is_ascii() || svg.contains("<text") {
        fonts.ensure_cjk_font();
    }
    let tree = match resvg::usvg::Tree::from_str(svg, &fonts.options) {
        Ok(tree) => tree,
        Err(err) => return RenderOutcome::Finished(Err(format!("SVG 解析失败：{err}"))),
    };
    if control.is_cancelled() {
        return RenderOutcome::Cancelled;
    }
    let size = tree.size();
    let width = size.width().max(1.0);
    let height = size.height().max(1.0);
    let raster = match svg_raster::rasterize_tree_to_render_image(
        &tree,
        width,
        height,
        bounds,
    ) {
        Ok(raster) => raster,
        Err(err) => return RenderOutcome::Finished(Err(err)),
    };
    RenderOutcome::Finished(Ok(DiagramGraphic::Raster(DiagramImage {
        image: raster.image,
        width,
        height,
        byte_len: raster.byte_len,
        raster_scale: bounds.target_scale,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use merman::theme::ThemeMode;

    fn render_sync(
        key: &DiagramKey,
        session: &MermanSession,
        fonts: &mut FontState,
    ) -> RenderedDiagram {
        match render_diagram_with_session(
            key,
            session,
            fonts,
            OperationControl::new(),
            RasterBounds::diagram_for_dpi(DEFAULT_DISPLAY_SCALE),
        ) {
            RenderOutcome::Finished(res) => res,
            RenderOutcome::Cancelled => Err("cancelled".to_owned()),
        }
    }

    fn render_svg_sync(renderer: &Renderer, source: &str) -> Result<SvgOutput, String> {
        match render_svg_resvg_safe(renderer, source, OperationControl::new()) {
            SvgRenderOutcome::Output(out) => Ok(*out),
            SvgRenderOutcome::Cancelled => Err("cancelled".to_owned()),
            SvgRenderOutcome::Error(err) => Err(err),
        }
    }

    #[test]
    fn renders_welcome_sample_diagrams_with_cjk_and_themes() {
        let cases = [
            (
                "graph TD\n    A[开始测试] --> B{偏好设置?}\n    B -- 是 --> C[完整渲染]\n    B -- 否 --> D[前往设置]\n    D --> C",
                true,
            ),
            (
                "sequenceDiagram\n    autonumber\n    participant User as 用户\n    participant Editor as 编辑器\n    User->>Editor: 输入源码\n    Editor-->>User: 实时渲染",
                true,
            ),
            (
                "sequenceDiagram\n    autonumber\n    actor User as 用户\n    participant Editor as 编辑器\n    User->>Editor: 输入源码\n    Editor-->>User: 实时渲染",
                false,
            ),
            (
                "gantt\n    title 功能测试计划\n    dateFormat YYYY-MM-DD\n    section 基础\n    文本测试 :done, d1, 2026-12-01, 2d\n    表格测试 :active, d2, after d1, 2d",
                true,
            ),
            (
                "pie title 内容占比\n    \"文本\" : 40\n    \"代码块\" : 25\n    \"图表\" : 35",
                true,
            ),
            (
                "mindmap\n  root((Pumice))\n    基础语法\n      标题\n      列表\n    可视化\n      Mermaid",
                false,
            ),
        ];
        let session = MermanSession::new().expect("merman session init");
        let mut fonts = FontState::new();
        for dark in [false, true] {
            for (src, expect_vector) in cases {
                let key = DiagramKey {
                    source: src.to_owned(),
                    dark,
                };
                let graphic = render_sync(&key, &session, &mut fonts)
                    .unwrap_or_else(|e| panic!("dark={dark} failed for {src}: {e}"));
                let is_vec = matches!(graphic, DiagramGraphic::Vector(_));
                assert_eq!(
                    is_vec, expect_vector,
                    "unexpected vector/raster path for dark={dark} src={src}"
                );
                assert!(graphic.width() > 20.0 && graphic.height() > 20.0);
                assert!(graphic.byte_len() > 0);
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
        assert!(render_sync(&bad, &session, &mut fonts).is_err());

        let good = DiagramKey {
            source: "flowchart LR\n    开始 --> 结束".to_owned(),
            dark: false,
        };
        let img = render_sync(&good, &session, &mut fonts).unwrap();
        assert!(img.width() > 0.0 && img.height() > 0.0 && img.byte_len() > 0);
        assert!(matches!(img, DiagramGraphic::Vector(_)));

        // 验证默认严格走 MermaidV12Parity 与 Studio 深浅主题，且源码显式 theme 可覆盖站点默认
        let welcome_flow = concat!(
            "graph TD\n",
            "    A[开始测试 Typora 1.14.9] --> B{偏好设置是否开启扩展?}\n",
            "    B -- 是 --> C[完整渲染所有语法]\n",
            "    B -- 否 --> D[前往 偏好设置 -> Markdown 开启]\n",
            "    D --> C\n",
            "    C --> E[导出 PDF / HTML / Word]\n",
            "    E --> F[测试完成]",
        );
        let welcome_out = render_svg_sync(session.renderer(false), welcome_flow)
            .expect("welcome flowchart");
        let welcome_doc = roxmltree::Document::parse(welcome_out.svg()).expect("valid svg xml");
        let text_lines: Vec<String> = welcome_doc
            .descendants()
            .filter(|node| node.has_tag_name("text") || node.has_tag_name("tspan"))
            .map(|node| {
                node.children()
                    .filter(|child| child.is_text())
                    .filter_map(|child| child.text())
                    .collect::<String>()
            })
            .filter(|text| !text.is_empty())
            .collect();
        let joined_text = text_lines.concat();
        assert!(
            joined_text.contains("前往 偏好设置 -> Markdown 开启"),
            "expected preserved `->`, got text lines: {text_lines:?}"
        );
        assert!(
            joined_text.contains("导出 PDF / HTML / Word"),
            "expected complete label text, got text lines: {text_lines:?}"
        );
        let welcome_img = render_sync(
            &DiagramKey {
                source: welcome_flow.to_owned(),
                dark: false,
            },
            &session,
            &mut fonts,
        )
        .expect("welcome flowchart rasterize");
        assert!(welcome_img.width() > 0.0 && welcome_img.height() > 0.0);
        // 含裸 `->` 的标签会触发 merman 的 flowchart-literal-label 保护并自动回退至 resvg_safe 光栅路径以保留完整字符。
        assert!(matches!(welcome_img, DiagramGraphic::Raster(_)));

        let default_out = render_svg_sync(session.renderer(false), "flowchart LR\n    A --> B")
            .expect("studio light theme");
        assert_eq!(default_out.output_profile(), merman::svg::SvgOutputProfile::MermaidV12Parity);
        assert_eq!(default_out.theme_outcome().mode, ThemeMode::MermanNative);
        assert_eq!(default_out.theme_outcome().preset_id, Some(BuiltinPreset::Studio));
        let dark_out = render_svg_sync(session.renderer(true), "flowchart LR\n    A --> B")
            .expect("studio dark theme");
        assert_eq!(dark_out.theme_outcome().mode, ThemeMode::MermanNative);
        assert_eq!(dark_out.theme_outcome().preset_id, Some(BuiltinPreset::Studio));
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
        let math_img = render_sync(&with_math, &session, &mut fonts)
            .expect("math fallback to text");
        assert!(math_img.width() > 0.0 && math_img.byte_len() > 0);

        // 验证 Mindmap 默认走四周展开的 cose-bilkent 放射布局，而非强制向下树状 dagre
        let mindmap_src = "mindmap\n  root((中心主题))\n    分支一\n      子节点A\n    分支二\n      子节点B\n    分支三\n      子节点C\n    分支四\n      子节点D";
        let cose_out = render_svg_sync(session.renderer(false), mindmap_src)
            .expect("cose-bilkent mindmap");
        let dagre_out = render_svg_sync(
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
                source: format!("mindmap\n  root((Root{i}))\n    ChildA{i}\n    ChildB{i}\n    ChildC{i}"),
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
        let notify = RenderNotify::default();
        let worker = Worker::start_with_idle(Duration::from_millis(80), notify);
        let key = DiagramKey {
            source: "flowchart LR; A-->B".to_owned(),
            dark: false,
        };
        assert!(matches!(
            worker.send(key.clone(), None, DEFAULT_DISPLAY_SCALE),
            SendResult::Queued { .. }
        ));
        let msg = worker.replies.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(matches!(msg, WorkerReply::Rendered { result: Ok(_), .. }));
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

    #[test]
    fn live_edit_submits_immediately_and_coalesces_backtracked_edits() {
        let renderer = DiagramRenderer::default();
        let keys: Vec<DiagramKey> = (0..6)
            .map(|i| DiagramKey {
                source: format!("flowchart LR\n    Start{i} --> End{i}"),
                dark: false,
            })
            .collect();

        // 0ms 立即派发：editing = true 直接入队，无需等待防抖。
        for key in &keys {
            assert!(renderer.get(key, true, true).is_none());
        }
        // 回退到早期可能已被取消的键，也必须重新提交且最终渲染成功。
        let backtrack = keys[0].clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.pending() && Instant::now() < deadline {
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(renderer.get(keys.last().unwrap(), true, true), Some(Ok(_))));

        if renderer.get(&backtrack, true, true).is_none() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while renderer.pending() && Instant::now() < deadline {
                let _ = renderer.poll();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(matches!(renderer.get(&backtrack, true, true), Some(Ok(_))));
        }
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

        let renderer = DiagramRenderer::default();
        let notify = renderer.notifier();
        let flag = StdArc::new(FlagWaker(AtomicBool::new(false)));
        let waker = Waker::from(StdArc::clone(&flag));
        let mut fut = Box::pin(notify.notified());
        let mut cx = TaskContext::from_waker(&waker);
        assert!(fut.as_mut().poll(&mut cx).is_pending());

        let key = DiagramKey {
            source: "flowchart LR\n    A --> B".to_owned(),
            dark: false,
        };
        assert!(renderer.get(&key, true, true).is_none());

        let deadline = Instant::now() + Duration::from_secs(5);
        while !flag.0.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(flag.0.load(Ordering::Acquire), "expected RenderNotify to wake");
        assert!(fut.as_mut().poll(&mut cx).is_ready());
        assert!(!renderer.poll().is_empty());
        assert!(matches!(renderer.get(&key, true, true), Some(Ok(_))));
    }

    #[test]
    fn live_raster_preview_keeps_full_dpi_and_rescales_on_higher_dpi() {
        let renderer = DiagramRenderer::default();
        renderer.set_scale_factor(1.5);
        let mindmap_key = DiagramKey {
            source: "mindmap\n  root((Crisp))\n    A\n    B".to_owned(),
            dark: false,
        };
        let vector_key = DiagramKey {
            source: "flowchart LR\n    A --> B".to_owned(),
            dark: false,
        };
        assert!(renderer.get(&mindmap_key, true, true).is_none());
        assert!(renderer.get(&vector_key, true, false).is_none());
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.pending() && Instant::now() < deadline {
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(5));
        }

        // 编辑态回退光栅化直接输出 >= 2.0x 高清图，不再降采样到 1.0x。
        let DiagramGraphic::Raster(live_img) = renderer.get(&mindmap_key, true, true).unwrap().unwrap()
        else {
            panic!("expected raster fallback for mindmap");
        };
        assert!((live_img.raster_scale - 2.0).abs() < 0.01);
        assert!(matches!(
            renderer.get(&vector_key, true, true),
            Some(Ok(DiagramGraphic::Vector(_)))
        ));

        // 拖动到更高 DPI（例如 250%）屏幕时，仅重绘低倍率光栅图，矢量缓存保持命中。
        renderer.set_scale_factor(2.5);
        assert!(matches!(
            renderer.get(&vector_key, true, false),
            Some(Ok(DiagramGraphic::Vector(_)))
        ));
        assert!(renderer.get(&mindmap_key, true, true).is_none());
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.pending() && Instant::now() < deadline {
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        let DiagramGraphic::Raster(hi_dpi_img) =
            renderer.get(&mindmap_key, true, true).unwrap().unwrap()
        else {
            panic!("expected raster fallback for mindmap");
        };
        assert!((hi_dpi_img.raster_scale - 2.5).abs() < 0.01);
    }

    #[test]
    fn continuous_typing_completes_in_flight_frame_without_starvation() {
        let renderer = DiagramRenderer::default();
        let k1 = DiagramKey {
            source: "mindmap\n  root((T0))\n    A".to_owned(),
            dark: false,
        };
        let k2 = DiagramKey {
            source: "mindmap\n  root((T1))\n    A\n    B".to_owned(),
            dark: false,
        };
        let k3 = DiagramKey {
            source: "mindmap\n  root((T2))\n    A\n    B\n    C".to_owned(),
            dark: false,
        };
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
        assert!(observed_changed.contains(&k1), "expected in-flight k1 to complete");
        assert!(observed_changed.contains(&k3), "expected latest k3 to complete");
        assert!(renderer.peek_ok(&k1).is_some());
        assert!(renderer.peek_ok(&k3).is_some());
    }
}
