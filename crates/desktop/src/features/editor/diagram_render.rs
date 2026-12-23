//! 后台纯 Rust Mermaid 渲染引擎（基于 merman），带 48 MiB 字节预算 LRU 缓存与 300s 空闲回收。

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use gpui::{Font, FontId, FontStyle, FontWeight, RenderImage, SharedString, TextSystem, px};
use merman::{
    DrawList, MermaidConfig, OperationControl, RenderError, Renderer, SvgOutput,
    svg::{
        LineTextMeasurer, LineTextMetrics, MeasurementProfileId, NativeMathFallbackPolicy,
        RenderCapability, SvgOutputProfile, SvgPipeline, TextMeasurementPolicy,
        TextMeasurementProfileIdentity, TextStyle,
    },
    theme::{
        Appearance, BuiltinPreset, Color, ThemeCompiler, ThemeDocument, ThemePrecedence,
        ThemeSelection,
    },
};
use pumice_storage::MermaidTheme;

use super::{
    diagram_vector,
    live_render::{
        DEFAULT_DISPLAY_SCALE, LiveMailbox, NextJob, RenderNotify, SendResult,
        normalize_display_scale,
    },
    svg_raster::{self, FontState, RasterBounds},
};

const MAX_CACHE_ITEMS: usize = 48;
const MAX_CACHE_BYTES: usize = 48 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 64 * 1024;
const DEADLINE: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct DiagramKey {
    pub source: String,
    pub dark: bool,
    pub theme: MermaidTheme,
}

#[derive(Clone)]
pub(super) struct DiagramImage {
    pub image: Arc<RenderImage>,
    /// 光栅化所用的 SVG 文本，供灯箱在高倍率下按可见区域重新光栅化。
    pub svg: Arc<str>,
    pub width: f32,
    pub height: f32,
    /// 像素字节数与 SVG 文本长度之和，计入 LRU 预算。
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

const MAX_MEASURE_CACHE_ENTRIES: usize = 2048;

#[derive(Default)]
pub(super) struct DiagramRenderer {
    cache: RefCell<Cache>,
}

impl DiagramRenderer {
    /// 注入 GPUI `TextSystem`（与 DirectWrite 绘制管线同源），使 `merman` 布局阶段使用真实字形度量。
    pub fn new(text_system: Arc<TextSystem>) -> Self {
        let mut cache = Cache::default();
        cache.text_system = Some(text_system);
        Self {
            cache: RefCell::new(cache),
        }
    }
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
    text_system: Option<Arc<TextSystem>>,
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
            text_system: None,
        }
    }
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

    /// 优先返回已缓存的光栅化 SVG，否则返回 `None`（交由后台导出管线同步渲染）。
    pub fn cached_svg(&self, key: &DiagramKey) -> Option<String> {
        let cache = self.cache.borrow();
        match cache.values.get(key) {
            Some(Entry::Finished(Ok(DiagramGraphic::Raster(img)))) if !img.svg.is_empty() => {
                Some(img.svg.to_string())
            }
            _ => None,
        }
    }

    /// 在独立 8 MiB 栈线程中将 Mermaid 源码渲染为自包含 SVG（供导出 PNG/SVG 与复制为图片/HTML 使用）。
    pub fn render_export_svg_blocking(
        source: String,
        dark: bool,
        theme: MermaidTheme,
    ) -> Result<String, String> {
        if source.trim().is_empty() {
            return Err("图表源码为空".to_owned());
        }
        std::thread::Builder::new()
            .name("pumice-diagram-export".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                let renderer = build_merman_renderer(dark, false, theme, None)?;
                match render_svg_resvg_safe(&renderer, &source, OperationControl::default()) {
                    SvgRenderOutcome::Output(out) => Ok(out.svg().to_owned()),
                    SvgRenderOutcome::Cancelled => Err("图表导出已取消".to_owned()),
                    SvgRenderOutcome::Error(err) => Err(err),
                }
            })
            .map_err(|e| format!("无法启动图表导出线程：{e}"))?
            .join()
            .map_err(|_| "图表导出线程异常退出".to_owned())?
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
                let text_system = cache.text_system.clone();
                let worker = cache
                    .worker
                    .get_or_insert_with(|| Worker::start(notify, text_system));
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
                let worker = Worker::start(self.notify.clone(), self.text_system.clone());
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

struct Worker {
    mailbox: Arc<LiveMailbox<DiagramKey>>,
    replies: mpsc::Receiver<WorkerMessage>,
}

impl Worker {
    fn start(notify: RenderNotify, text_system: Option<Arc<TextSystem>>) -> Self {
        Self::start_with_idle(IDLE_TIMEOUT, notify, text_system)
    }

    fn start_with_idle(
        idle_timeout: Duration,
        notify: RenderNotify,
        text_system: Option<Arc<TextSystem>>,
    ) -> Self {
        let mailbox = Arc::new(LiveMailbox::new());
        let worker_mailbox = Arc::clone(&mailbox);
        let (output, replies) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("pumice-diagram".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                run_worker(worker_mailbox, &output, notify, idle_timeout, text_system);
            });
        Self { mailbox, replies }
    }

    fn send(&self, key: DiagramKey, job_id: Option<u64>, scale_factor: f32) -> SendResult<DiagramKey> {
        self.mailbox.send(key, job_id, scale_factor)
    }
}

fn run_worker(
    mailbox: Arc<LiveMailbox<DiagramKey>>,
    output: &mpsc::Sender<WorkerMessage>,
    notify: RenderNotify,
    idle_timeout: Duration,
    text_system: Option<Arc<TextSystem>>,
) {
    let mut fonts = FontState::new();
    let mut session = MermanSession::new_with_text_system(text_system);
    loop {
        let Some(next) = mailbox.recv_timeout(idle_timeout) else {
            return;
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
        let outcome = render_diagram_with_session(&key, &mut session, &mut fonts, control, bounds);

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

/// 页面底色（与 `ui/theme/presets.rs` 中 `window_bg` 一致），使图表无卡片外壳时与编辑区自然融合。
const LIGHT_PAGE_BG: Color = Color::rgb(0xff, 0xff, 0xff);
const DARK_PAGE_BG: Color = Color::rgb(0x18, 0x1b, 0x20);

struct ThemeRenderers {
    light: Renderer,
    dark: Renderer,
    draw_list_light: Renderer,
    draw_list_dark: Renderer,
}

impl ThemeRenderers {
    fn new(theme: MermaidTheme, text_system: Option<Arc<TextSystem>>) -> Result<Self, String> {
        Ok(Self {
            light: build_merman_renderer(false, false, theme, text_system.clone())?,
            dark: build_merman_renderer(true, false, theme, text_system.clone())?,
            draw_list_light: build_merman_renderer(false, true, theme, text_system.clone())?,
            draw_list_dark: build_merman_renderer(true, true, theme, text_system)?,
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

struct MermanSession {
    text_system: Option<Arc<TextSystem>>,
    classic: Option<ThemeRenderers>,
    studio: Option<ThemeRenderers>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MeasureCacheKey {
    text: String,
    family: &'static str,
    size_milli: u32,
    weight: u16,
    style: u8,
}

/// 复用 GPUI `TextSystem`（Windows DirectWrite）向 `merman` 提供真实字形宽度与 ascent/descent，
/// 与 `diagram_vector.rs` 绘制管线 100% 同源，且无额外字体内存拷贝、不争用窗口帧级缓存。
struct GpuiLineTextMeasurer {
    text_system: Arc<TextSystem>,
    fonts: Mutex<HashMap<(&'static str, u16, u8), (FontId, Option<FontId>)>>,
    cache: Mutex<HashMap<MeasureCacheKey, Option<(f64, f64, f64)>>>,
}

impl GpuiLineTextMeasurer {
    fn new(text_system: Arc<TextSystem>) -> Self {
        Self {
            text_system,
            fonts: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn resolve_pair(&self, family: &'static str, weight: u16, style: FontStyle, style_code: u8) -> (FontId, Option<FontId>) {
        if let Ok(guard) = self.fonts.lock()
            && let Some(pair) = guard.get(&(family, weight, style_code)).copied()
        {
            return pair;
        }
        let primary = self.text_system.resolve_font(&Font {
            family: SharedString::from(family),
            features: Default::default(),
            fallbacks: None,
            weight: FontWeight(f32::from(weight)),
            style,
        });
        let available = self.text_system.all_font_names();
        let cjk_name = [
            "Microsoft YaHei",
            "DengXian",
            "SimHei",
            "PingFang SC",
            "Noto Sans CJK SC",
            "Noto Sans SC",
        ]
        .into_iter()
        .find(|candidate| available.iter().any(|name| name.eq_ignore_ascii_case(candidate)));
        let cjk = cjk_name.map(|name| {
            self.text_system.resolve_font(&Font {
                family: SharedString::from(name),
                features: Default::default(),
                fallbacks: None,
                weight: FontWeight(f32::from(weight)),
                style,
            })
        });
        let pair = (primary, cjk);
        if let Ok(mut guard) = self.fonts.lock() {
            guard.insert((family, weight, style_code), pair);
        }
        pair
    }
}

fn is_likely_wide_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    )
}

fn parse_css_weight(raw: Option<&str>) -> u16 {
    let Some(value) = raw else {
        return 400;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "normal" => 400,
        "bold" | "bolder" => 700,
        "lighter" => 300,
        other => other
            .parse::<u16>()
            .ok()
            .filter(|w| (1..=1000).contains(w))
            .unwrap_or(400),
    }
}

fn parse_css_font_style(raw: Option<&str>) -> (FontStyle, u8) {
    let Some(value) = raw else {
        return (FontStyle::Normal, 0);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "italic" => (FontStyle::Italic, 1),
        "oblique" => (FontStyle::Oblique, 2),
        _ => (FontStyle::Normal, 0),
    }
}

fn normalize_line_metrics(width: f64, ascent: f64, raw_descent: f64) -> Option<(f64, f64, f64)> {
    // GPUI 在 Windows DirectWrite 下返回负值 descent，而 merman 要求非负下行距离。
    let descent = raw_descent.abs();
    if width.is_finite()
        && ascent.is_finite()
        && descent.is_finite()
        && width >= 0.0
        && ascent >= 0.0
        && descent >= 0.0
    {
        Some((width, ascent, descent))
    } else {
        None
    }
}

impl LineTextMeasurer for GpuiLineTextMeasurer {
    fn measure_line(&self, text: &str, style: &TextStyle) -> Option<LineTextMetrics> {
        if !style.font_size.is_finite() || style.font_size <= 0.0 {
            return None;
        }
        // 多行文本交由 LineTextMeasurerAdapter 拆分后逐行测量。
        if text.contains('\n') || text.contains('\r') {
            return None;
        }
        if text.is_empty() {
            return Some(LineTextMetrics::new(
                0.0,
                style.font_size * 0.8,
                style.font_size * 0.2,
            ));
        }
        let family = diagram_vector::pick_font_family_from_css(style.font_family.as_deref());
        let font_size_f32 = (style.font_size as f32).max(1.0);
        let weight = parse_css_weight(style.font_weight.as_deref());
        let (font_style, style_code) = parse_css_font_style(style.font_style.as_deref());
        let key = MeasureCacheKey {
            text: text.to_owned(),
            family,
            size_milli: (font_size_f32 * 1000.0).round() as u32,
            weight,
            style: style_code,
        };
        if let Ok(guard) = self.cache.lock()
            && let Some(cached) = guard.get(&key).copied()
        {
            return cached.map(|(w, a, d)| LineTextMetrics::new(w, a, d));
        }
        let (primary_id, cjk_id) = self.resolve_pair(family, weight, font_style, style_code);
        let size_px = px(font_size_f32);
        let mut width = 0.0_f64;
        let mut used_cjk = false;
        for ch in text.chars() {
            // DirectWrite 的 GetGlyphIndices 对缺字返回 GlyphId(0)（.notdef）而非错误；
            // 宽字符/CJK 优先走 CJK 字体测宽，避免落入西文字体的 .notdef 框宽导致中文被低估。
            let adv = if is_likely_wide_char(ch) {
                used_cjk = true;
                if let Some(cid) = cjk_id
                    && let Ok(sz) = self.text_system.advance(cid, size_px, ch)
                {
                    f64::from(f32::from(sz.width))
                } else {
                    style.font_size
                }
            } else if let Ok(sz) = self.text_system.advance(primary_id, size_px, ch) {
                f64::from(f32::from(sz.width))
            } else if let Some(cid) = cjk_id
                && let Ok(sz) = self.text_system.advance(cid, size_px, ch)
            {
                used_cjk = true;
                f64::from(f32::from(sz.width))
            } else if ch == ' ' {
                style.font_size * 0.28
            } else {
                style.font_size * 0.55
            };
            if adv.is_finite() && adv >= 0.0 {
                width += adv;
            }
        }
        let mut ascent = f64::from(f32::from(self.text_system.ascent(primary_id, size_px)));
        let mut descent = f64::from(f32::from(self.text_system.descent(primary_id, size_px))).abs();
        if used_cjk && let Some(cid) = cjk_id {
            ascent = ascent.max(f64::from(f32::from(self.text_system.ascent(cid, size_px))));
            descent = descent.max(
                f64::from(f32::from(self.text_system.descent(cid, size_px))).abs(),
            );
        }
        let value = normalize_line_metrics(width, ascent, descent);
        if let Ok(mut guard) = self.cache.lock() {
            if guard.len() >= MAX_MEASURE_CACHE_ENTRIES {
                guard.clear();
            }
            guard.insert(key, value);
        }
        value.map(|(w, a, d)| LineTextMetrics::new(w, a, d))
    }
}

fn build_text_measurement_policy(text_system: Option<Arc<TextSystem>>) -> TextMeasurementPolicy {
    let Some(text_system) = text_system else {
        return TextMeasurementPolicy::deterministic();
    };
    let identity = TextMeasurementProfileIdentity::new(
        MeasurementProfileId::new("pumice.gpui-directwrite")
            .expect("static profile id is valid"),
        "1",
    )
    .expect("static profile version is valid");
    TextMeasurementPolicy::from_line_measurer(identity, GpuiLineTextMeasurer::new(text_system))
}

impl MermanSession {
    #[cfg(test)]
    fn new() -> Self {
        Self::new_with_text_system(None)
    }

    fn new_with_text_system(text_system: Option<Arc<TextSystem>>) -> Self {
        Self {
            text_system,
            classic: None,
            studio: None,
        }
    }

    fn ensure_theme(&mut self, theme: MermaidTheme) -> Result<&ThemeRenderers, String> {
        let slot = match theme {
            MermaidTheme::Classic => &mut self.classic,
            MermaidTheme::Studio => &mut self.studio,
        };
        if slot.is_none() {
            *slot = Some(ThemeRenderers::new(theme, self.text_system.clone())?);
        }
        Ok(slot.as_ref().expect("initialized theme renderers"))
    }

    #[cfg(test)]
    fn renderer(&mut self, theme: MermaidTheme, dark: bool) -> &Renderer {
        self.ensure_theme(theme)
            .expect("merman theme renderer init")
            .renderer(dark)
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

fn build_merman_renderer(
    dark: bool,
    compact_draw_list: bool,
    theme_style: MermaidTheme,
    text_system: Option<Arc<TextSystem>>,
) -> Result<Renderer, String> {
    let (appearance, page_bg) = if dark {
        (Appearance::Dark, DARK_PAGE_BG)
    } else {
        (Appearance::Light, LIGHT_PAGE_BG)
    };
    // 启用公式标签文本回退与 resvg 安全管线（由 SvgPipeline::resvg_safe 自动将 <foreignObject> HTML 标签转为纯 SVG 文本，避免 htmlLabels:false 下非 HTML 分词吞掉裸 `>`）。
    let pipeline =
        SvgPipeline::resvg_safe().with_native_math_fallback(NativeMathFallbackPolicy::FallbackToSourceText);

    match theme_style {
        MermaidTheme::Classic => {
            // 经典模式走 MermaidParity（对应 merman 演示场「Mermaid 经典主题 · 源码 / 默认」），
            // 浅色默认 `default`、深色默认 `dark`，源码中的 `%%{init: {"theme": ...}}%%` 仍优先覆盖。
            let classic_theme = if dark { "dark" } else { "default" };
            let site_config = if compact_draw_list {
                MermaidConfig::from_value(serde_json::json!({
                    "theme": classic_theme,
                    "look": "classic",
                    "htmlLabels": false,
                    "flowchart": { "htmlLabels": false, "curve": "linear" },
                    "fontFamily": "\"Segoe UI Variable Text\", \"Microsoft YaHei\", \"Segoe UI\", sans-serif",
                }))
            } else {
                MermaidConfig::from_value(serde_json::json!({
                    "theme": classic_theme,
                    "look": "classic",
                    "fontFamily": "\"Segoe UI Variable Text\", \"Microsoft YaHei\", \"Segoe UI\", sans-serif",
                }))
            };
            Renderer::builder()
                .with_site_config(site_config)
                .with_svg_pipeline(pipeline)
                .with_background(page_bg)
                .with_text_measurement_policy(build_text_measurement_policy(text_system))
                .build()
                .map_err(|err| format!("Mermaid 经典渲染器初始化失败：{err}"))
        }
        MermaidTheme::Studio => {
            let theme = if compact_draw_list {
                // DrawList / NativeCompact 路径不支持 Studio 的软阴影 filter，保留 Studio 色板并将 elevation 设为 flat。
                build_flat_studio_theme(appearance)?
            } else {
                ThemeSelection::resolved_preset(BuiltinPreset::Studio, Some(appearance))
                    .map_err(|err| format!("Mermaid 主题初始化失败：{err}"))?
            }
            .with_precedence(ThemePrecedence::Source)
            .with_background(page_bg);
            // Studio 主题 connector_width=1.5 会按 strokeWidth 等比放大 ER 端点标记（zeroOrMore 达 54px），
            // 默认 80px rankSpacing 会使关系标签遮挡空心圆上半部分，故默认适当放宽 ER 行距（源码配置仍可覆盖）。
            // Studio 原生主题还会将甘特图默认字号从 Mermaid 标准 11px 抬高到 14px，导致 10d 等较短任务条内文字溢出左移，
            // 故显式保持 11px 任务字号与 12px 分组字号（与 Typora 一致，源码配置仍可覆盖）。
            let site_config = if compact_draw_list {
                MermaidConfig::from_value(serde_json::json!({
                    "look": "classic",
                    "htmlLabels": false,
                    "flowchart": { "htmlLabels": false, "curve": "linear" },
                    "er": { "rankSpacing": 132 },
                    "gantt": { "fontSize": 11, "sectionFontSize": 12 },
                    "fontFamily": "\"Segoe UI Variable Text\", \"Microsoft YaHei\", \"Segoe UI\", sans-serif",
                }))
            } else {
                MermaidConfig::from_value(serde_json::json!({
                    "look": "classic",
                    "er": { "rankSpacing": 132 },
                    "gantt": { "fontSize": 11, "sectionFontSize": 12 },
                    "fontFamily": "\"Segoe UI Variable Text\", \"Microsoft YaHei\", \"Segoe UI\", sans-serif",
                }))
            };
            Renderer::builder()
                .with_site_config(site_config)
                .with_svg_pipeline(pipeline)
                .with_native_theme(theme)
                .with_background(page_bg)
                .with_text_measurement_policy(build_text_measurement_policy(text_system))
                .build()
                .map_err(|err| format!("Mermaid 渲染器初始化失败：{err}"))
        }
    }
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
    let request = renderer
        .default_svg_request()
        .with_output_profile(SvgOutputProfile::MermaidV12Parity);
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
            let retry_req = renderer
                .default_svg_request()
                .with_output_profile(SvgOutputProfile::MermaidV12Parity);
            match renderer.render_svg_with(&escaped, retry_req, control) {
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
    session: &mut MermanSession,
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
    let renderers = match session.ensure_theme(key.theme) {
        Ok(r) => r,
        Err(err) => return RenderOutcome::Finished(Err(err)),
    };
    let renderer = renderers.renderer(key.dark);
    let draw_list_renderer = renderers.draw_list_renderer(key.dark);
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
    // 原生主题 Mindmap 的 defaultMindmapNode 已绘制完整圆角描边，移除 merman 冗余底边横线以免回退 SVG 时露出。
    let svg: Arc<str> = if output.svg().contains("data-merman-mindmap-root")
        && output.svg().contains(r#"<line class="node-line-" "#)
    {
        Arc::from(
            output
                .svg()
                .replace(r#"<line class="node-line-" "#, r#"<line class="node-line-" display="none" "#),
        )
    } else {
        Arc::from(output.svg())
    };
    if svg.len() > 4_000_000 {
        return RenderOutcome::Finished(Err("Mermaid SVG 输出过大".to_owned()));
    }
    if !source.is_ascii() || svg.contains("<text") {
        fonts.ensure_cjk_font();
    }
    let tree = match resvg::usvg::Tree::from_str(svg.as_ref(), &fonts.options) {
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
    let byte_len = raster.byte_len.saturating_add(svg.len());
    RenderOutcome::Finished(Ok(DiagramGraphic::Raster(DiagramImage {
        image: raster.image,
        svg,
        width,
        height,
        byte_len,
        raster_scale: bounds.target_scale,
    })))
}

#[cfg(test)]
mod tests {
    use super::super::live_render::{DEFAULT_DISPLAY_SCALE, RenderNotify, SendResult};
    use super::*;
    use merman::theme::ThemeMode;
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        task::Context as TaskContext,
    };

    fn render_sync(
        key: &DiagramKey,
        session: &mut MermanSession,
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
                true,
            ),
        ];
        let mut session = MermanSession::new();
        let mut fonts = FontState::new();
        for theme in [MermaidTheme::Classic, MermaidTheme::Studio] {
            for dark in [false, true] {
                for (src, expect_vector) in cases {
                    let key = DiagramKey {
                        source: src.to_owned(),
                        dark,
                        theme,
                    };
                    let graphic = render_sync(&key, &mut session, &mut fonts)
                        .unwrap_or_else(|e| panic!("theme={theme:?} dark={dark} failed for {src}: {e}"));
                    let is_vec = matches!(graphic, DiagramGraphic::Vector(_));
                    // Mermaid 经典 dark 主题下的 mindmap 由 merman 主动回退到 resvg_safe 光栅路径。
                    let expected = expect_vector
                        && !(theme == MermaidTheme::Classic && dark && src.starts_with("mindmap"));
                    assert_eq!(
                        is_vec, expected,
                        "unexpected vector/raster path for theme={theme:?} dark={dark} src={src}"
                    );
                    assert!(graphic.width() > 20.0 && graphic.height() > 20.0);
                    assert!(graphic.byte_len() > 0);
                }
            }
        }
    }

    #[test]
    fn reports_invalid_syntax_and_renders_cjk_and_source_theme_and_math_fallback() {
        let mut session = MermanSession::new();
        let mut fonts = FontState::new();
        let bad = DiagramKey {
            source: "flowchart TD\n    subgraph unclosed\n    A --> B".to_owned(),
            dark: false,
            theme: MermaidTheme::Classic,
        };
        assert!(render_sync(&bad, &mut session, &mut fonts).is_err());

        let good = DiagramKey {
            source: "flowchart LR\n    开始 --> 结束".to_owned(),
            dark: false,
            theme: MermaidTheme::Classic,
        };
        let img = render_sync(&good, &mut session, &mut fonts).unwrap();
        assert!(img.width() > 0.0 && img.height() > 0.0 && img.byte_len() > 0);
        assert!(matches!(img, DiagramGraphic::Vector(_)));

        // 验证欢迎页流程图在 resvg_safe 下保留裸 `->` 与完整中文标签
        let welcome_flow = concat!(
            "graph TD\n",
            "    A[开始测试 Typora 1.14.9] --> B{偏好设置是否开启扩展?}\n",
            "    B -- 是 --> C[完整渲染所有语法]\n",
            "    B -- 否 --> D[前往 偏好设置 -> Markdown 开启]\n",
            "    D --> C\n",
            "    C --> E[导出 PDF / HTML / Word]\n",
            "    E --> F[测试完成]",
        );
        let welcome_out = render_svg_sync(
            session.renderer(MermaidTheme::Studio, false),
            welcome_flow,
        )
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
                theme: MermaidTheme::Studio,
            },
            &mut session,
            &mut fonts,
        )
        .expect("welcome flowchart rasterize");
        assert!(welcome_img.width() > 0.0 && welcome_img.height() > 0.0);
        // 含裸 `->` 的标签会触发 merman 的 flowchart-literal-label 保护并自动回退至 resvg_safe 光栅路径以保留完整字符。
        assert!(matches!(welcome_img, DiagramGraphic::Raster(_)));

        // 验证 Classic（Mermaid 经典主题）与 Studio（merman 原生主题）两种模式各自生效且源码显式 theme 可覆盖站点默认
        let classic_light = render_svg_sync(
            session.renderer(MermaidTheme::Classic, false),
            "flowchart LR\n    A --> B",
        )
        .expect("classic light theme");
        assert_eq!(classic_light.theme_outcome().mode, ThemeMode::MermaidParity);
        let classic_dark = render_svg_sync(
            session.renderer(MermaidTheme::Classic, true),
            "flowchart LR\n    A --> B",
        )
        .expect("classic dark theme");
        assert_eq!(classic_dark.theme_outcome().mode, ThemeMode::MermaidParity);
        assert_ne!(classic_light.svg(), classic_dark.svg());

        let classic_sourced = render_svg_sync(
            session.renderer(MermaidTheme::Classic, false),
            "%%{init: {\"theme\": \"forest\"}}%%\nflowchart LR\n    A --> B",
        )
        .expect("classic source override");
        assert_eq!(classic_sourced.theme_outcome().mode, ThemeMode::MermaidParity);
        assert_ne!(classic_sourced.svg(), classic_light.svg());

        let studio_light = render_svg_sync(
            session.renderer(MermaidTheme::Studio, false),
            "flowchart LR\n    A --> B",
        )
        .expect("studio light theme");
        assert_eq!(studio_light.output_profile(), merman::svg::SvgOutputProfile::MermaidV12Parity);
        assert_eq!(studio_light.theme_outcome().mode, ThemeMode::MermanNative);
        assert_eq!(studio_light.theme_outcome().preset_id, Some(BuiltinPreset::Studio));
        assert_ne!(studio_light.svg(), classic_light.svg());
        let studio_dark = render_svg_sync(
            session.renderer(MermaidTheme::Studio, true),
            "flowchart LR\n    A --> B",
        )
        .expect("studio dark theme");
        assert_eq!(studio_dark.theme_outcome().mode, ThemeMode::MermanNative);
        assert_eq!(studio_dark.theme_outcome().preset_id, Some(BuiltinPreset::Studio));
        assert_ne!(studio_light.svg(), studio_dark.svg());

        let sourced = "%%{init: {\"theme\": \"forest\"}}%%\nflowchart LR\n    A --> B";
        let studio_renderer = session.renderer(MermaidTheme::Studio, false);
        let out = studio_renderer
            .render_svg_with(
                sourced,
                studio_renderer.default_svg_request(),
                OperationControl::new(),
            )
            .expect("source theme override");
        assert_eq!(out.theme_outcome().mode, ThemeMode::MermaidParity);
        assert_ne!(out.svg(), studio_light.svg());

        // 验证含 $$...$$ 公式文本节点在禁用 merman/math 时平稳回退纯文本
        let with_math = DiagramKey {
            source: "flowchart LR\n    A[\"$$x^2 + y^2$$\"] --> B[完成]".to_owned(),
            dark: true,
            theme: MermaidTheme::Classic,
        };
        let math_img = render_sync(&with_math, &mut session, &mut fonts)
            .expect("math fallback to text");
        assert!(math_img.width() > 0.0 && math_img.byte_len() > 0);

        // 验证 Mindmap 默认走四周展开的 cose-bilkent 放射布局，而非强制向下树状 dagre
        let mindmap_src = "mindmap\n  root((中心主题))\n    分支一\n      子节点A\n    分支二\n      子节点B\n    分支三\n      子节点C\n    分支四\n      子节点D";
        let cose_out = render_svg_sync(
            session.renderer(MermaidTheme::Studio, false),
            mindmap_src,
        )
        .expect("cose-bilkent mindmap");
        let dagre_out = render_svg_sync(
            session.renderer(MermaidTheme::Studio, false),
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
                // 使用含 actor 的时序图触发 Raster 光栅兜底，真实覆盖像素字节预算 LRU 淘汰（0.13.1 起 mindmap 已走轻量 Vector 路径）。
                source: format!("sequenceDiagram\n    actor User{i} as 用户{i}\n    participant App as 应用\n    User{i}->>App: 请求{i}"),
                dark: false,
                theme: MermaidTheme::Classic,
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
        let worker = Worker::start_with_idle(Duration::from_millis(80), notify, None);
        let key = DiagramKey {
            source: "flowchart LR; A-->B".to_owned(),
            dark: false,
            theme: MermaidTheme::Classic,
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
                theme: MermaidTheme::Classic,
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
            theme: MermaidTheme::Classic,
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
        let raster_key = DiagramKey {
            // 使用含 actor 的时序图触发 Raster 光栅兜底，验证高 DPI 重绘（0.13.1 起 mindmap 已走 Vector 路径）。
            source: "sequenceDiagram\n    actor User as 用户\n    participant App as 应用\n    User->>App: Crisp".to_owned(),
            dark: false,
            theme: MermaidTheme::Classic,
        };
        let vector_key = DiagramKey {
            source: "flowchart LR\n    A --> B".to_owned(),
            dark: false,
            theme: MermaidTheme::Classic,
        };
        assert!(renderer.get(&raster_key, true, true).is_none());
        assert!(renderer.get(&vector_key, true, false).is_none());
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.pending() && Instant::now() < deadline {
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(5));
        }

        // 编辑态回退光栅化直接输出 >= 2.0x 高清图，不再降采样到 1.0x。
        let DiagramGraphic::Raster(live_img) = renderer.get(&raster_key, true, true).unwrap().unwrap()
        else {
            panic!("expected raster fallback for actor sequence diagram");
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
        assert!(renderer.get(&raster_key, true, true).is_none());
        let deadline = Instant::now() + Duration::from_secs(10);
        while renderer.pending() && Instant::now() < deadline {
            let _ = renderer.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        let DiagramGraphic::Raster(hi_dpi_img) =
            renderer.get(&raster_key, true, true).unwrap().unwrap()
        else {
            panic!("expected raster fallback for actor sequence diagram");
        };
        assert!((hi_dpi_img.raster_scale - 2.5).abs() < 0.01);
    }

    #[test]
    fn continuous_typing_completes_in_flight_frame_without_starvation() {
        let renderer = DiagramRenderer::default();
        let k1 = DiagramKey {
            source: "mindmap\n  root((T0))\n    A".to_owned(),
            dark: false,
            theme: MermaidTheme::Classic,
        };
        let k2 = DiagramKey {
            source: "mindmap\n  root((T1))\n    A\n    B".to_owned(),
            dark: false,
            theme: MermaidTheme::Classic,
        };
        let k3 = DiagramKey {
            source: "mindmap\n  root((T2))\n    A\n    B\n    C".to_owned(),
            dark: false,
            theme: MermaidTheme::Classic,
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

    #[test]
    fn renders_section_11_fixtures_and_sequence_alt_label_pixels() {
        let flowchart_11_1 = "flowchart LR\n    A[\"输入 Markdown\\n纯文本换行测试\"] --> B{\"语法解析器\"}\n    B -->|CommonMark| C[\"`**粗体** Markdown 标签`\"]\n    B -->|扩展语法| D[\"MathJax v4 / Mermaid\"]\n    C --> E((最终渲染))\n    D --> E";
        let sequence_11_2 = "sequenceDiagram\n    autonumber\n    actor User as 用户\n    participant Editor as 编辑器内核\n    participant Renderer as 渲染引擎\n    User->>Editor: 输入 Markdown 文本\n    Editor->>Renderer: 生成 AST\n    alt 启用实时预览\n        Renderer-->>User: 渲染富文本视图\n    else 源码模式\n        Editor-->>User: 显示高亮源码\n    end";
        let er_11_5 = "erDiagram\n    DOCUMENT ||--o{ SECTION : contains\n    SECTION ||--|{ BLOCK : has\n    DOCUMENT {\n        string id PK\n        string title\n        string version\n    }\n    BLOCK {\n        string type\n        text content\n    }";
        let gantt_11_6 = "gantt\n    title Markdown 编辑器开发里程碑\n    dateFormat  YYYY-MM-DD\n    section 解析层\n    CommonMark 规范      :done,    p1, 2026-01-01, 20d\n    GFM 扩展语法         :done,    p2, after p1, 15d\n    section 渲染层\n    MathJax v4 集成      :active,  r1, after p2, 14d\n    Mermaid 11.13 集成   :         r2, after r1, 10d";

        let mut session = MermanSession::new();
        let mut fonts = FontState::new();
        for theme in [MermaidTheme::Classic, MermaidTheme::Studio] {
            for (name, src) in [
                ("11_1_flowchart", flowchart_11_1),
                ("11_2_sequence", sequence_11_2),
                ("11_5_er", er_11_5),
                ("11_6_gantt", gantt_11_6),
            ] {
                let key = DiagramKey {
                    source: src.to_owned(),
                    dark: false,
                    theme,
                };
                let graphic = render_sync(&key, &mut session, &mut fonts)
                    .unwrap_or_else(|e| panic!("{theme:?} {name} failed: {e}"));
                assert!(graphic.width() > 20.0 && graphic.height() > 20.0);
            }
        }

        // 核验 11.2 时序图 SVG 中含 alt 标签，且经 svg_raster::FontState 补齐等宽字体后 resvg 实际绘制出深色 alt 像素。
        let seq_svg = render_svg_sync(
            session.renderer(MermaidTheme::Studio, false),
            sequence_11_2,
        )
        .expect("11.2 sequence svg");
        let seq_doc = roxmltree::Document::parse(seq_svg.svg()).expect("11.2 valid svg");
        let vb: Vec<f32> = seq_doc
            .root_element()
            .attribute("viewBox")
            .expect("viewBox")
            .split_whitespace()
            .map(|s| s.parse::<f32>().expect("vb float"))
            .collect();
        assert_eq!(vb.len(), 4);
        let alt_node = seq_doc
            .descendants()
            .find(|n| n.has_tag_name("text") && n.text().is_some_and(|t| t.trim() == "alt"))
            .expect("11.2 SVG must contain alt label text");
        let alt_x: f32 = alt_node.attribute("x").expect("alt x").parse().expect("f32");
        let alt_y: f32 = alt_node.attribute("y").expect("alt y").parse().expect("f32");
        // 确认底部参与者矩形未超出 viewBox 下边界。
        let max_bottom = seq_doc
            .descendants()
            .filter(|n| {
                n.has_tag_name("rect")
                    && n.attribute("class")
                        .is_some_and(|c| c.contains("actor-bottom"))
            })
            .filter_map(|n| {
                let y = n.attribute("y")?.parse::<f32>().ok()?;
                let h = n.attribute("height")?.parse::<f32>().ok()?;
                Some(y + h)
            })
            .fold(0.0_f32, f32::max);
        assert!(
            max_bottom <= vb[1] + vb[3],
            "bottom actor clipped: max_bottom={max_bottom}, viewBox bottom={}",
            vb[1] + vb[3]
        );

        fonts.ensure_cjk_font();
        let tree = resvg::usvg::Tree::from_str(seq_svg.svg(), &fonts.options).expect("11.2 usvg");
        let scale = 2.0_f32;
        let w = (vb[2] * scale).ceil() as u32;
        let h = (vb[3] * scale).ceil() as u32;
        let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).expect("pixmap");
        let tx = resvg::tiny_skia::Transform::from_scale(
            w as f32 / tree.size().width(),
            h as f32 / tree.size().height(),
        );
        resvg::render(&tree, tx, &mut pixmap.as_mut());
        let cx = ((alt_x - vb[0]) * scale).round() as i32;
        let cy = ((alt_y - vb[1]) * scale).round() as i32;
        let mut dark_pixels = 0_usize;
        for py in (cy - 18).max(0)..=(cy + 18).min(h as i32 - 1) {
            for px_i in (cx - 28).max(0)..=(cx + 28).min(w as i32 - 1) {
                let p = pixmap.pixel(px_i as u32, py as u32).expect("pixel");
                if p.alpha() > 200 && p.red() < 100 && p.green() < 100 && p.blue() < 120 {
                    dark_pixels += 1;
                }
            }
        }
        assert!(
            dark_pixels >= 20,
            "expected visible dark `alt` text pixels in labelBox, got {dark_pixels}"
        );
    }

    #[test]
    fn css_font_helpers_match_vector_rules() {
        assert_eq!(
            diagram_vector::pick_font_family_from_css(Some(
                "\"JetBrains Mono\", \"Cascadia Mono\", \"Consolas\", monospace"
            )),
            "Cascadia Code"
        );
        assert_eq!(
            diagram_vector::pick_font_family_from_css(Some(
                "\"Inter\", \"Segoe UI\", \"Noto Sans SC\", sans-serif"
            )),
            "Segoe UI Variable Text"
        );
        assert_eq!(parse_css_weight(Some("bold")), 700);
        assert_eq!(parse_css_weight(Some("500")), 500);
        assert_eq!(parse_css_weight(None), 400);
        assert_eq!(parse_css_font_style(Some("italic")).0, FontStyle::Italic);
        assert!(is_likely_wide_char('中'));
        assert!(!is_likely_wide_char('A'));
    }

    #[test]
    fn normalize_line_metrics_accepts_negative_directwrite_descent() {
        assert_eq!(
            normalize_line_metrics(52.5, 14.2, -3.6),
            Some((52.5, 14.2, 3.6))
        );
        assert_eq!(
            normalize_line_metrics(52.5, 14.2, 3.6),
            Some((52.5, 14.2, 3.6))
        );
        assert_eq!(normalize_line_metrics(-1.0, 14.2, -3.6), None);
        assert_eq!(normalize_line_metrics(10.0, f64::NAN, -3.6), None);
    }

    #[test]
    fn state_diagram_v2_centers_plain_state_nodes_and_preserves_titled_states() {
        let mut session = MermanSession::new();
        let mut fonts = FontState::new();
        let state_11_4 = concat!(
            "stateDiagram-v2\n",
            "    [*] --> Idle\n",
            "    Idle --> Editing : 键入字符\n",
            "    Editing --> Parsing : 防抖触发\n",
            "    Parsing --> Rendered : 解析成功\n",
            "    Parsing --> ErrorState : 语法异常\n",
            "    ErrorState --> Editing : 修正内容\n",
            "    Rendered --> [*]",
        );
        let DiagramGraphic::Vector(draw_list) = render_sync(
            &DiagramKey {
                source: state_11_4.to_owned(),
                dark: false,
                theme: MermaidTheme::Studio,
            },
            &mut session,
            &mut fonts,
        )
        .expect("11.4 state render")
        else {
            panic!("expected Vector DrawList for 11.4 stateDiagram-v2");
        };
        let centered_labels: Vec<String> = draw_list
            .groups()
            .iter()
            .filter_map(|group| {
                let cx = diagram_vector::state_node_text_center_x(draw_list.family(), group)?;
                assert!(cx.abs() < 1e-6, "expected node center x=0, got {cx}");
                group.items.iter().find_map(|item| match item {
                    merman::draw_list::DrawItem::Text(t) => Some(t.text.clone()),
                    _ => None,
                })
            })
            .collect();
        for expected in ["Idle", "Editing", "Parsing", "Rendered", "ErrorState"] {
            assert!(
                centered_labels.iter().any(|label| label == expected),
                "expected plain state node `{expected}` to be centered, got {centered_labels:?}"
            );
        }

        // 带多行描述分隔线的状态节点（rectWithTitle）与 note 不得被误判为纯矩形状态节点。
        let titled_and_note = concat!(
            "stateDiagram-v2\n",
            "    S1 : 第一行描述\n",
            "    S1 : 第二行描述\n",
            "    note right of S1 : 注释文本\n",
        );
        let DiagramGraphic::Vector(titled_list) = render_sync(
            &DiagramKey {
                source: titled_and_note.to_owned(),
                dark: false,
                theme: MermaidTheme::Studio,
            },
            &mut session,
            &mut fonts,
        )
        .expect("titled state render")
        else {
            panic!("expected Vector DrawList for titled stateDiagram-v2");
        };
        assert!(
            titled_list
                .groups()
                .iter()
                .all(|group| diagram_vector::state_node_text_center_x(titled_list.family(), group)
                    .is_none()),
            "rectWithTitle and note groups should keep merman's original text anchors"
        );
    }

    #[test]
    fn er_diagram_emits_circle_cutouts_and_respects_monospace_column_width() {
        struct MockDirectWriteMeasurer;
        impl LineTextMeasurer for MockDirectWriteMeasurer {
            fn measure_line(&self, text: &str, style: &TextStyle) -> Option<LineTextMetrics> {
                if text.contains('\n') || text.contains('\r') {
                    return None;
                }
                let is_mono = diagram_vector::pick_font_family_from_css(style.font_family.as_deref())
                    == crate::ui::theme::MONO_FONT;
                // 模拟 Cascadia Code（约 0.62em/字）显著宽于比例字体（约 0.45em/字）。
                let char_em = if is_mono { 0.62 } else { 0.45 };
                let width = text.chars().count() as f64 * style.font_size * char_em;
                let (w, a, d) = normalize_line_metrics(
                    width,
                    style.font_size * 0.95,
                    -(style.font_size * 0.25),
                )?;
                Some(LineTextMetrics::new(w, a, d))
            }
        }

        let er_11_5 = concat!(
            "erDiagram\n",
            "    DOCUMENT ||--o{ SECTION : contains\n",
            "    SECTION ||--|{ BLOCK : has\n",
            "    DOCUMENT {\n",
            "        string id PK\n",
            "        string title\n",
            "        string version\n",
            "    }\n",
            "    BLOCK {\n",
            "        string type\n",
            "        text content\n",
            "    }",
        );

        let theme = build_flat_studio_theme(Appearance::Light)
            .expect("flat studio theme")
            .with_precedence(ThemePrecedence::Source)
            .with_background(LIGHT_PAGE_BG);
        let policy = TextMeasurementPolicy::from_line_measurer(
            TextMeasurementProfileIdentity::new(
                MeasurementProfileId::new("pumice.test-directwrite").unwrap(),
                "1",
            )
            .unwrap(),
            MockDirectWriteMeasurer,
        );
        let renderer = Renderer::builder()
            .with_site_config(MermaidConfig::from_value(serde_json::json!({
                "look": "classic",
                "htmlLabels": false,
                "flowchart": { "htmlLabels": false, "curve": "linear" },
                "fontFamily": "\"Segoe UI Variable Text\", \"Microsoft YaHei\", \"Segoe UI\", sans-serif",
            })))
            .with_svg_pipeline(
                SvgPipeline::resvg_safe()
                    .with_native_math_fallback(NativeMathFallbackPolicy::FallbackToSourceText),
            )
            .with_native_theme(theme)
            .with_background(LIGHT_PAGE_BG)
            .with_text_measurement_policy(policy)
            .build()
            .expect("custom ER renderer");

        // 透明画布下 ER zeroOrMore（||--o{）边携带 circle_cutouts，确认 DrawList 会产生圆形挖空。
        let transparent_theme = build_flat_studio_theme(Appearance::Light)
            .expect("flat studio theme")
            .with_precedence(ThemePrecedence::Source)
            .with_background(Color::rgba(0, 0, 0, 0));
        let transparent_renderer = Renderer::builder()
            .with_site_config(MermaidConfig::from_value(serde_json::json!({
                "look": "classic",
                "htmlLabels": false,
                "flowchart": { "htmlLabels": false, "curve": "linear" },
                "er": { "rankSpacing": 132 },
                "fontFamily": "\"Segoe UI Variable Text\", \"Microsoft YaHei\", \"Segoe UI\", sans-serif",
            })))
            .with_svg_pipeline(
                SvgPipeline::resvg_safe()
                    .with_native_math_fallback(NativeMathFallbackPolicy::FallbackToSourceText),
            )
            .with_native_theme(transparent_theme)
            .with_background(Color::rgba(0, 0, 0, 0))
            .build()
            .expect("transparent ER renderer");
        let DrawListOutcome::Output(transparent_list) =
            render_draw_list_fast(&transparent_renderer, er_11_5, OperationControl::new())
        else {
            panic!("expected Vector DrawList for transparent ER diagram");
        };
        let mut circle_cutout_top_y = None::<f64>;
        for group in transparent_list.groups() {
            for item in &group.items {
                if let merman::draw_list::DrawItem::WindowedPath { window, .. } = item {
                    for circle in &window.circle_cutouts {
                        circle_cutout_top_y = Some(circle.center[1] - circle.radius);
                    }
                }
            }
        }
        let circle_top = circle_cutout_top_y
            .expect("expected ER zeroOrMore circle_cutouts on transparent canvas");
        // 验证放宽 rankSpacing 后，contains 标签背景盒不再压盖 zeroOrMore 空心圆顶部。
        let contains_bottom = transparent_list
            .groups()
            .iter()
            .filter(|g| g.role == merman::draw_list::DrawRole::EdgeLabel)
            .find_map(|g| {
                let has_contains = g.items.iter().any(|item| {
                    matches!(item, merman::draw_list::DrawItem::Text(t) if t.text == "contains")
                });
                if !has_contains {
                    return None;
                }
                g.items.iter().find_map(|item| match item {
                    merman::draw_list::DrawItem::Rect { bounds, .. } => {
                        Some(bounds.y + bounds.height)
                    }
                    _ => None,
                })
            })
            .expect("expected contains edge label rect");
        assert!(
            contains_bottom <= circle_top,
            "ER `contains` label overlaps zeroOrMore circle: contains_bottom={contains_bottom}, circle_top={circle_top}"
        );

        let DrawListOutcome::Output(draw_list) =
            render_draw_list_fast(&renderer, er_11_5, OperationControl::new())
        else {
            panic!("expected Vector DrawList for 11.5 erDiagram");
        };

        // 验证 `string` 列右边界（与 `id` 之间的竖线）严格留有安全余量，不再发生文本撞穿分隔线。
        let mut checked_string_col = false;
        for group in draw_list.groups() {
            let string_item = group.items.iter().find_map(|item| match item {
                merman::draw_list::DrawItem::Text(t) if t.text == "string" => Some(t),
                _ => None,
            });
            let id_item = group.items.iter().find_map(|item| match item {
                merman::draw_list::DrawItem::Text(t) if t.text == "id" => Some(t),
                _ => None,
            });
            if let (Some(string_t), Some(id_t)) = (string_item, id_item) {
                let expected_string_w = 6.0 * string_t.style.size * 0.62;
                let col_gap = id_t.position[0] - string_t.position[0];
                assert!(
                    col_gap >= expected_string_w + 15.0,
                    "ER monospace `string` column too narrow: col_gap={col_gap}, text_w={expected_string_w}"
                );
                checked_string_col = true;
            }
        }
        assert!(checked_string_col, "expected DOCUMENT `string`/`id` columns");
    }

    #[test]
    fn gantt_11_6_keeps_all_task_labels_inside_bars_and_compacts_axis_ticks() {
        struct MockWinMeasurer;
        impl LineTextMeasurer for MockWinMeasurer {
            fn measure_line(&self, text: &str, style: &TextStyle) -> Option<LineTextMetrics> {
                if text.contains('\n') || text.contains('\r') {
                    return None;
                }
                let mut width = 0.0;
                for ch in text.chars() {
                    width += if is_likely_wide_char(ch) {
                        style.font_size
                    } else if ch == ' ' {
                        style.font_size * 0.28
                    } else {
                        style.font_size * 0.56
                    };
                }
                let (w, a, d) = normalize_line_metrics(
                    width,
                    style.font_size * 0.92,
                    -(style.font_size * 0.24),
                )?;
                Some(LineTextMetrics::new(w, a, d))
            }
        }

        let gantt_11_6 = concat!(
            "gantt\n",
            "    title Markdown 编辑器开发里程碑\n",
            "    dateFormat  YYYY-MM-DD\n",
            "    section 解析层\n",
            "    CommonMark 规范      :done,    p1, 2026-01-01, 20d\n",
            "    GFM 扩展语法         :done,    p2, after p1, 15d\n",
            "    section 渲染层\n",
            "    MathJax v4 集成      :active,  r1, after p2, 14d\n",
            "    Mermaid 11.13 集成   :         r2, after r1, 10d",
        );

        let theme = build_flat_studio_theme(Appearance::Light)
            .expect("flat studio theme")
            .with_precedence(ThemePrecedence::Source)
            .with_background(LIGHT_PAGE_BG);
        let policy = TextMeasurementPolicy::from_line_measurer(
            TextMeasurementProfileIdentity::new(
                MeasurementProfileId::new("pumice.test-gantt-directwrite").unwrap(),
                "1",
            )
            .unwrap(),
            MockWinMeasurer,
        );
        let renderer = Renderer::builder()
            .with_site_config(MermaidConfig::from_value(serde_json::json!({
                "look": "classic",
                "htmlLabels": false,
                "gantt": { "fontSize": 11, "sectionFontSize": 12 },
                "fontFamily": "\"Segoe UI Variable Text\", \"Microsoft YaHei\", \"Segoe UI\", sans-serif",
            })))
            .with_svg_pipeline(
                SvgPipeline::resvg_safe()
                    .with_native_math_fallback(NativeMathFallbackPolicy::FallbackToSourceText),
            )
            .with_native_theme(theme)
            .with_background(LIGHT_PAGE_BG)
            .with_text_measurement_policy(policy)
            .build()
            .expect("gantt renderer");

        let DrawListOutcome::Output(draw_list) =
            render_draw_list_fast(&renderer, gantt_11_6, OperationControl::new())
        else {
            panic!("expected Vector DrawList for 11.6 gantt");
        };

        let mut bars = HashMap::new();
        for group in draw_list.groups() {
            if group.role == merman::draw_list::DrawRole::Node
                && let Some(id) = group.id.as_deref()
                && let Some(merman::draw_list::DrawItem::Rect { bounds, .. }) = group.items.first()
            {
                bars.insert(id.to_owned(), *bounds);
            }
        }
        assert_eq!(bars.len(), 4, "expected 4 gantt task bars");

        let mut checked_tasks = 0usize;
        let mut compacted_ticks = 0usize;
        for group in draw_list.groups() {
            let id = group.id.as_deref().unwrap_or("");
            if let Some(bar_id) = id.strip_suffix("-text")
                && let Some(bar) = bars.get(bar_id)
            {
                let text = group
                    .items
                    .iter()
                    .find_map(|item| match item {
                        merman::draw_list::DrawItem::Text(t) => Some(t),
                        _ => None,
                    })
                    .expect("task label text");
                assert_eq!(
                    text.anchor,
                    merman::draw_list::DrawTextAnchor::Middle,
                    "task `{}` should stay centered inside its bar instead of overflowing outside",
                    text.text
                );
                assert!(
                    text.position[0] > bar.x && text.position[0] < bar.x + bar.width,
                    "task `{}` x={} outside bar [{}, {}]",
                    text.text,
                    text.position[0],
                    bar.x,
                    bar.x + bar.width
                );
                assert!(
                    (text.style.size - 11.0).abs() < 1e-3,
                    "expected gantt task font size 11, got {}",
                    text.style.size
                );
                checked_tasks += 1;
            }
            if id.starts_with("bottom-tick-") {
                for item in &group.items {
                    if let merman::draw_list::DrawItem::Text(t) = item {
                        let (new_size, dy_shift) =
                            diagram_vector::gantt_tick_text_adjustment(draw_list.family(), group, t)
                                .expect("expected bottom tick compaction");
                        assert!((new_size - 11.0).abs() < 1e-3);
                        assert!(dy_shift < 0.0);
                        compacted_ticks += 1;
                    }
                }
            }
        }
        assert_eq!(checked_tasks, 4, "expected all 4 gantt task labels checked");
        assert!(compacted_ticks >= 4, "expected compacted bottom axis ticks");
    }

    #[test]
    fn mindmap_11_8_suppresses_redundant_native_node_underline() {
        let mindmap_11_8 = concat!(
            "mindmap\n",
            "  root((Typora 1.14.9))\n",
            "    基础语法\n",
            "      CommonMark\n",
            "      GFM 表格与任务\n",
            "    图表引擎\n",
            "      Mermaid 11.13.0\n",
            "      Venn & Ishikawa\n",
            "    数学引擎\n",
            "      MathJax v4\n",
            "      LaTeX 定界符",
        );
        let mut session = MermanSession::new();
        let mut fonts = FontState::new();
        let DiagramGraphic::Vector(draw_list) = render_sync(
            &DiagramKey {
                source: mindmap_11_8.to_owned(),
                dark: false,
                theme: MermaidTheme::Studio,
            },
            &mut session,
            &mut fonts,
        )
        .expect("11.8 mindmap render")
        else {
            panic!("expected Vector DrawList for 11.8 mindmap");
        };

        let suppressed: usize = draw_list
            .groups()
            .iter()
            .filter(|group| {
                diagram_vector::is_redundant_mindmap_node_underline(draw_list.family(), group, 1)
            })
            .count();
        assert_eq!(
            suppressed, 9,
            "expected all 9 non-root defaultMindmapNode underlines to be suppressed"
        );

        // 经典 Mermaid 主题下 .node-bkg 无外框描边，底部强调线应保留不被误删。
        let DiagramGraphic::Vector(classic_list) = render_sync(
            &DiagramKey {
                source: mindmap_11_8.to_owned(),
                dark: false,
                theme: MermaidTheme::Classic,
            },
            &mut session,
            &mut fonts,
        )
        .expect("classic mindmap render")
        else {
            panic!("expected Vector DrawList for classic mindmap");
        };
        let classic_suppressed: usize = classic_list
            .groups()
            .iter()
            .filter(|group| {
                diagram_vector::is_redundant_mindmap_node_underline(classic_list.family(), group, 1)
            })
            .count();
        assert_eq!(
            classic_suppressed, 0,
            "classic unstroked mindmap nodes must keep their accent underline"
        );
    }

    #[test]
    fn class_11_3_extends_native_header_to_divider_and_centers_compartments() {
        let class_11_3 = concat!(
            "classDiagram\n",
            "    class Document {\n",
            "        +String title\n",
            "        +Map frontMatter\n",
            "        +parse() AST\n",
            "    }\n",
            "    class BlockNode {\n",
            "        <<abstract>>\n",
            "        +render() HTMLElement\n",
            "    }\n",
            "    class MathBlock {\n",
            "        +String tex\n",
            "        +render() HTMLElement\n",
            "    }\n",
            "    Document \"1\" *-- \"*\" BlockNode\n",
            "    BlockNode <|-- MathBlock",
        );
        let mut session = MermanSession::new();
        let mut fonts = FontState::new();
        let DiagramGraphic::Vector(draw_list) = render_sync(
            &DiagramKey {
                source: class_11_3.to_owned(),
                dark: false,
                theme: MermaidTheme::Studio,
            },
            &mut session,
            &mut fonts,
        )
        .expect("11.3 class render")
        else {
            panic!("expected Vector DrawList for 11.3 classDiagram");
        };

        let mut patched_nodes = 0usize;
        for group in draw_list.groups() {
            if group.role != merman::draw_list::DrawRole::Node {
                continue;
            }
            let patch = diagram_vector::analyze_class_node_group(draw_list.family(), group)
                .expect("expected native class node patch");
            assert!(
                patch.defer_outer_stroke,
                "outer border stroke should be deferred after native header fill"
            );

            let merman::draw_list::DrawItem::Rect { bounds: outer, .. } = group.items[0] else {
                panic!("expected outer rect");
            };
            let merman::draw_list::DrawItem::Path(header) = &group.items[1] else {
                panic!("expected native header path");
            };
            let orig_hb = match header.commands.as_slice() {
                [_, _, _, _, merman::draw_list::DrawPathCommand::LineTo { end: [_, y] }, ..] => *y,
                _ => panic!("unexpected header path shape"),
            };
            let mut dividers: Vec<f64> = group
                .items
                .iter()
                .skip(2)
                .filter_map(|item| match item {
                    merman::draw_list::DrawItem::Path(p) if p.paint.fill.is_none() => {
                        match p.commands.as_slice() {
                            [
                                merman::draw_list::DrawPathCommand::MoveTo { end: [_, y0] },
                                merman::draw_list::DrawPathCommand::LineTo { end: [_, y1] },
                            ] if (y0 - y1).abs() <= 1e-3 => Some(*y0),
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .collect();
            dividers.sort_by(|a, b| a.total_cmp(b));
            assert_eq!(dividers.len(), 2, "expected 2 class dividers");
            assert!(
                dividers[0] > orig_hb + 1.0,
                "merman dagre/svg header should have had gap before patch: orig_hb={orig_hb}, d1={}",
                dividers[0]
            );
            assert!(
                (patch.header_bottom - dividers[0]).abs() < 1e-6,
                "patched header_bottom={} must align flush with divider1_y={}",
                patch.header_bottom,
                dividers[0]
            );

            // 验证表头文本被水平居中到卡片中心，且方法栏（含空属性栏后的 BlockNode）在分隔带内垂直居中。
            let outer_cx = outer.x + outer.width * 0.5;
            let mut saw_centered_header = false;
            let mut saw_centered_method = false;
            for (idx, item) in group.items.iter().enumerate() {
                if let merman::draw_list::DrawItem::Text(t) = item {
                    let (dy_shift, centered_x) = patch.text_adjustments[idx]
                        .expect("class text should have compartment adjustment");
                    let new_baseline = t.position[1] + t.dy + dy_shift;
                    if t.position[1] <= dividers[0] {
                        assert!(
                            centered_x.is_some_and(|x| (x - outer_cx).abs() < 1e-6),
                            "header text `{}` should be horizontally centered",
                            t.text
                        );
                        assert!(
                            new_baseline > outer.y && new_baseline < dividers[0],
                            "header text `{}` outside header band",
                            t.text
                        );
                        saw_centered_header = true;
                    } else if t.position[1] > dividers[1] {
                        assert!(centered_x.is_none(), "method text stays left-aligned");
                        let visual_mid = new_baseline - 0.25 * t.style.size;
                        let band_mid = (dividers[1] + outer.y + outer.height) * 0.5;
                        assert!(
                            (visual_mid - band_mid).abs() < 1e-6,
                            "method text `{}` should be vertically centered in methods band",
                            t.text
                        );
                        saw_centered_method = true;
                    }
                }
            }
            assert!(saw_centered_header && saw_centered_method);
            patched_nodes += 1;
        }
        assert_eq!(patched_nodes, 3, "expected Document, BlockNode, MathBlock");
    }
}
