//! 后台进程内 QuickJS 线程运行内置 MathJax 4.1.0，空闲超时自动回收；GPUI 在画布中绘制结果。

mod engine;

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    hash::{Hash, Hasher},
    sync::{Arc, OnceLock, mpsc},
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

const MAX_CACHE: usize = 256;
/// 公式光栅位图 + SVG 字符串的总内存预算（约 32 MiB）。
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_SIZE_HINTS: usize = 2048;
const MAX_SOURCE_BYTES: usize = 10 * 1024;
const DEADLINE: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// 必须与 `assets/math/worker.js` 中的 `UNDEFINED_SENTINEL` / `EQ_LINK_SENTINEL` 一致。
const UNDEFINED_SENTINEL_LOWER: &str = "#fe0102";
const UNDEFINED_SENTINEL_UPPER: &str = "#FE0102";
const EQ_LINK_SENTINEL_LOWER: &str = "#0102fe";
const EQ_LINK_SENTINEL_UPPER: &str = "#0102FE";

/// 自动编号策略（与 MathJax `tex.tags` 一一对应）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum MathTagsMode {
    #[default]
    None,
    Ams,
    All,
}

impl MathTagsMode {
    pub(super) fn as_js(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Ams => "ams",
            Self::All => "all",
        }
    }
}

impl From<pumice_core::MathAutoNumbering> for MathTagsMode {
    fn from(value: pumice_core::MathAutoNumbering) -> Self {
        match value {
            pumice_core::MathAutoNumbering::None => Self::None,
            pumice_core::MathAutoNumbering::Ams => Self::Ams,
            pumice_core::MathAutoNumbering::All => Self::All,
        }
    }
}

fn fnv1a_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

fn hash_preamble(preamble: Option<&str>) -> u64 {
    let Some(text) = preamble.filter(|s| !s.is_empty()) else {
        return 0;
    };
    extend_preamble_hash(None, text)
}

/// 在此前的宏文本后追加换行和新定义，保持与完整文本的哈希一致。
pub(super) fn extend_preamble_hash(previous: Option<u64>, tex: &str) -> u64 {
    let hash = previous.map_or(0xcbf2_9ce4_8422_2325, |hash| fnv1a_bytes(hash, b"\n"));
    fnv1a_bytes(hash, tex.as_bytes())
}

pub(super) fn hash_labels(labels: Option<&[(String, String)]>) -> u64 {
    let Some(items) = labels.filter(|s| !s.is_empty()) else {
        return 0;
    };
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for (label, tag) in items {
        hash = fnv1a_bytes(hash, label.as_bytes());
        hash = fnv1a_bytes(hash, &[0]);
        hash = fnv1a_bytes(hash, tag.as_bytes());
        hash = fnv1a_bytes(hash, &[0xff]);
    }
    hash
}

#[derive(Clone, Debug)]
pub(super) struct Key {
    pub tex: String,
    pub kind: MathKind,
    /// 以 0.1px 为单位的字号基准（例如 16.0px -> 160，19.2px -> 192）。
    pub em_x10: u16,
    pub dark: bool,
    pub tags_mode: MathTagsMode,
    pub physics: bool,
    /// 文档前序自动编号起始值（传给 `tags.reset(eq_seed)`）。
    pub eq_seed: u32,
    /// 顶层前置宏文本的轻量摘要，参与缓存键比较。
    pub macro_hash: u64,
    /// 已知 `\label -> tag` 表的轻量摘要，参与缓存键比较。
    pub labels_hash: u64,
    /// 按文档顺序收集的顶层宏定义前缀（不直接逐字节参与哈希以保持查找 O(1)）。
    pub macro_preamble: Option<Arc<str>>,
    /// 当前公式可见的文档级 `(label, tag)` 列表。
    pub known_labels: Option<Arc<[(String, String)]>>,
}

impl Key {
    /// 查找已生成的图像只需要渲染键；缓存键无需延长宏与标签文本的生命周期。
    pub(super) fn without_context(mut self) -> Self {
        self.macro_preamble = None;
        self.known_labels = None;
        self
    }

    #[cfg(test)]
    pub(super) fn simple(tex: String, kind: MathKind, em_x10: u16, dark: bool) -> Self {
        Self {
            tex,
            kind,
            em_x10,
            dark,
            tags_mode: MathTagsMode::None,
            physics: false,
            eq_seed: 0,
            macro_hash: 0,
            labels_hash: 0,
            macro_preamble: None,
            known_labels: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn with_prehashed_context(
        tex: String,
        kind: MathKind,
        em_x10: u16,
        dark: bool,
        tags_mode: MathTagsMode,
        physics: bool,
        eq_seed: u32,
        macro_hash: u64,
        labels_hash: u64,
        macro_preamble: Option<Arc<str>>,
        known_labels: Option<Arc<[(String, String)]>>,
    ) -> Self {
        Self {
            tex,
            kind,
            em_x10,
            dark,
            tags_mode,
            physics,
            eq_seed,
            macro_hash,
            labels_hash,
            macro_preamble,
            known_labels,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn with_context(
        tex: String,
        kind: MathKind,
        em_x10: u16,
        dark: bool,
        tags_mode: MathTagsMode,
        physics: bool,
        eq_seed: u32,
        macro_preamble: Option<Arc<str>>,
        known_labels: Option<Arc<[(String, String)]>>,
    ) -> Self {
        let macro_hash = hash_preamble(macro_preamble.as_deref());
        let labels_hash = hash_labels(known_labels.as_deref());
        Self {
            tex,
            kind,
            em_x10,
            dark,
            tags_mode,
            physics,
            eq_seed,
            macro_hash,
            labels_hash,
            macro_preamble,
            known_labels,
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.tex == other.tex
            && self.kind == other.kind
            && self.em_x10 == other.em_x10
            && self.dark == other.dark
            && self.tags_mode == other.tags_mode
            && self.physics == other.physics
            && self.eq_seed == other.eq_seed
            && self.macro_hash == other.macro_hash
            && self.labels_hash == other.labels_hash
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.tex.hash(state);
        self.kind.hash(state);
        self.em_x10.hash(state);
        self.dark.hash(state);
        self.tags_mode.hash(state);
        self.physics.hash(state);
        self.eq_seed.hash(state);
        self.macro_hash.hash(state);
        self.labels_hash.hash(state);
    }
}

/// 编号 `<svg>` 的光栅化结果与布局尺寸。
#[derive(Clone)]
pub(super) struct TagImage {
    pub image: Arc<RenderImage>,
    pub svg: Arc<str>,
    pub width: Pixels,
    pub ascent: Pixels,
    pub descent: Pixels,
    pub raster_scale: f32,
}

/// 归一化到 `[0, 1]` 公式矩形内的交叉引用点击热区。
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(super) struct EqLink {
    pub label: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone)]
pub(super) struct FormulaImage {
    pub image: Arc<RenderImage>,
    /// 替换 `currentColor` 与未知命令告警色后的最终 SVG 文本，供灯箱高倍率重新光栅化。
    pub svg: Arc<str>,
    /// 保留标准 `currentColor` 语义的纯 `<svg ...>...</svg>` 字符串，供「复制为 HTML」导出。
    pub export_svg: Arc<str>,
    pub width: Pixels,
    pub ascent: Pixels,
    pub descent: Pixels,
    /// 位图实际光栅倍率，用于判断是否需要随更高 DPI 重绘。
    pub raster_scale: f32,
    /// 可选的右对齐公式编号图像（手动 `\tag` 或自动编号）。
    pub tag_image: Option<TagImage>,
    /// 行内 `\eqref` / `\ref` 的归一化点击热区列表。
    pub eq_links: Arc<[EqLink]>,
    /// 纯宏定义块（无报错、无可见字形，含宏定义命令）。
    pub empty_macro: bool,
}

impl FormulaImage {
    pub(super) fn empty_macro() -> Self {
        static BLANK: OnceLock<Arc<RenderImage>> = OnceLock::new();
        let image = BLANK
            .get_or_init(|| {
                let raw = image::RgbaImage::from_raw(1, 1, vec![0, 0, 0, 0])
                    .expect("1x1 透明占位图初始化失败");
                Arc::new(RenderImage::new([image::Frame::new(raw)]))
            })
            .clone();
        Self {
            image,
            svg: Arc::from(""),
            export_svg: Arc::from(""),
            width: px(0.),
            ascent: px(0.),
            descent: px(0.),
            raster_scale: 1.0,
            tag_image: None,
            eq_links: Arc::from([]),
            empty_macro: true,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Reply {
    pub svg: String,
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
    #[serde(default)]
    pub has_text: bool,
    #[serde(default)]
    pub tag_svg: Option<String>,
    #[serde(default)]
    pub tag_width: f32,
    #[serde(default)]
    pub tag_ascent: f32,
    #[serde(default)]
    pub tag_descent: f32,
    #[serde(default)]
    pub tag_has_text: bool,
    #[serde(default)]
    pub eq_links: Vec<EqLink>,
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
    total_bytes: usize,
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
            total_bytes: 0,
            size_hints: HashMap::new(),
            worker: None,
            notify: RenderNotify::default(),
            failure: None,
            next_job_id: 0,
            display_scale: DEFAULT_DISPLAY_SCALE,
        }
    }
}

fn render_image_bytes(image: &RenderImage) -> usize {
    let sz = image.size(0);
    (sz.width.0.max(1) as usize)
        .saturating_mul(sz.height.0.max(1) as usize)
        .saturating_mul(4)
}

fn formula_image_bytes(image: &FormulaImage) -> usize {
    if image.empty_macro {
        return 0;
    }
    let body = render_image_bytes(&image.image);
    let tag = image
        .tag_image
        .as_ref()
        .map_or(0, |t| render_image_bytes(&t.image) + t.svg.len());
    body.saturating_add(tag)
        .saturating_add(image.svg.len())
        .saturating_add(image.export_svg.len())
}

fn entry_bytes(entry: &Entry) -> usize {
    match entry {
        Entry::Finished(Ok(image)) => formula_image_bytes(image),
        _ => 0,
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
                Entry::Finished(Ok(image))
                    if !image.empty_macro && image.raster_scale + 0.01 < target =>
                {
                    Some(key.clone())
                }
                _ => None,
            })
            .collect();
        for key in stale {
            cache.remove_entry(&key);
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

    /// 优先从内存缓存中查找任意字号/明暗匹配该公式语义的导出 SVG（保留 `currentColor`）。
    pub fn cached_export_svg(&self, key: &Key) -> Option<String> {
        let cache = self.cache.borrow();
        if let Some(Entry::Finished(Ok(img))) = cache.values.get(key) {
            return (!img.export_svg.is_empty()).then(|| img.export_svg.to_string());
        }
        // 若当前窗口是暗色/缩放字号已渲染过同一语义公式，其 `export_svg` 仍保留 `currentColor`，可直接复用。
        cache.values.iter().find_map(|(k, entry)| {
            if k.tex == key.tex
                && k.kind == key.kind
                && k.tags_mode == key.tags_mode
                && k.physics == key.physics
                && k.eq_seed == key.eq_seed
                && k.macro_hash == key.macro_hash
                && k.labels_hash == key.labels_hash
                && let Entry::Finished(Ok(img)) = entry
                && !img.export_svg.is_empty()
            {
                Some(img.export_svg.to_string())
            } else {
                None
            }
        })
    }

    /// 后台线程批量渲染未命中缓存的导出公式 SVG（供「复制为 HTML 代码」使用）。
    pub fn render_export_svgs_blocking(jobs: Vec<Key>) -> Vec<Option<String>> {
        // 在带 8 MiB 栈的工作线程中执行 QuickJS 批量导出，防止默认线程池栈空间不足。
        let count = jobs.len();
        std::thread::Builder::new()
            .name("pumice-math-export".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || engine::render_export_svgs_blocking(&jobs))
            .ok()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_else(|| vec![None; count])
    }

    /// 在独立 8 MiB 栈线程中将单个公式渲染为标准 MathML（供「复制到 MS Word」与「复制为 MathML」使用）。
    pub fn render_mathml_blocking(key: Key) -> Result<String, String> {
        std::thread::Builder::new()
            .name("pumice-math-mml".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || engine::render_mathml_blocking(&key))
            .map_err(|e| format!("无法启动 MathML 导出线程：{e}"))?
            .join()
            .map_err(|_| "MathML 导出线程异常退出".to_owned())?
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
                        if cache.size_hints.len() >= MAX_SIZE_HINTS
                            && !cache.size_hints.contains_key(&key)
                        {
                            cache.size_hints.clear();
                        }
                        cache.size_hints.insert(
                            key.clone().without_context(),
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
                            if !image.empty_macro
                                && image.raster_scale + 0.01 < cache.display_scale
                                && scale_factor + 0.01 < cache.display_scale
                    );
                    if stale_raster {
                        cache.remove_entry(&key);
                        if let Some(pos) = cache.order.iter().position(|k| k == &key) {
                            cache.order.remove(pos);
                        }
                        let _ = cache.submit(&key, job_id.is_some());
                        continue;
                    }
                    match cache.values.get(&key) {
                        Some(Entry::Pending { .. }) => {
                            let key = key.without_context();
                            cache.finish(key.clone(), result);
                            changed.push(key);
                        }
                        None => {
                            // 已被队列覆盖/淘汰的在途帧结果仍入缓存，供 `peek_ok` 晋升保底预览。
                            if result.is_ok() {
                                let key = key.without_context();
                                cache.order.push_back(key.clone());
                                cache.finish(key.clone(), result);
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
                let worker = cache.worker.get_or_insert_with(|| Worker::start(notify));
                for (key, job_id) in pending {
                    if matches!(worker.send(key, job_id, scale), SendResult::Closed) {
                        cache.failure = Some("数学渲染器无法启动".to_owned());
                        break;
                    }
                }
            }
        }

        let failure = cache.failure.clone();
        let failed: Vec<_> = cache
            .values
            .iter()
            .filter_map(|(key, entry)| match entry {
                Entry::Pending { started, .. }
                    if failure.is_some() || started.elapsed() > DEADLINE =>
                {
                    Some(key.clone().without_context())
                }
                _ => None,
            })
            .collect();
        for key in failed {
            let reason = failure.clone().unwrap_or_else(|| "公式渲染超时".to_owned());
            cache.finish(key.clone(), Err(reason));
            changed.push(key);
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
    fn finish(&mut self, key: Key, result: Rendered) {
        // HashMap 原地替换值时会保留旧键，先移除等待项才能释放渲染上下文。
        self.remove_entry(&key);
        self.insert_entry(key, Entry::Finished(result));
    }

    fn insert_entry(&mut self, key: Key, entry: Entry) {
        let added = entry_bytes(&entry);
        if let Some(old) = self.values.insert(key, entry) {
            self.total_bytes = self.total_bytes.saturating_sub(entry_bytes(&old));
        }
        self.total_bytes = self.total_bytes.saturating_add(added);
    }

    fn remove_entry(&mut self, key: &Key) {
        if let Some(old) = self.values.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(entry_bytes(&old));
        }
    }

    fn touch(&mut self, key: &Key) {
        if let Some(pos) = self.order.iter().position(|k| k == key)
            && let Some(stored) = self.order.remove(pos)
        {
            self.order.push_back(stored);
        }
    }

    fn evict_to_limit(&mut self, incoming_extra_slots: Option<usize>) {
        let max_items = MAX_CACHE.saturating_sub(incoming_extra_slots.unwrap_or(0));
        while self.values.len() > max_items
            || (self.total_bytes > MAX_CACHE_BYTES && self.values.len() > 1)
        {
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
            self.remove_entry(&old);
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
            self.remove_entry(&old_key);
            if let Some(pos) = self.order.iter().position(|k| k == &old_key) {
                self.order.remove(pos);
            }
        }
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone().without_context());
        self.insert_entry(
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

fn rgba_to_hex(color: gpui::Rgba) -> String {
    let r = (color.r * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = (color.g * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = (color.b * 255.0).round().clamp(0.0, 255.0) as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn danger_hex(dark: bool) -> String {
    use crate::ui::theme::presets::{ThemeId, preset};
    rgba_to_hex(preset(if dark { ThemeId::Dark } else { ThemeId::Light }).accent.danger)
}

fn link_hex(dark: bool) -> &'static str {
    if dark { "#4493f8" } else { "#0969da" }
}

fn rasterize_svg_xml(
    svg_raw: &str,
    raw_width: f32,
    raw_ascent: f32,
    raw_descent: f32,
    key: &Key,
    options: &resvg::usvg::Options<'_>,
    bounds: RasterBounds,
) -> Result<(Arc<RenderImage>, Arc<str>, Pixels, Pixels, Pixels, f32), String> {
    if ![raw_width, raw_ascent, raw_descent]
        .into_iter()
        .all(f32::is_finite)
        || raw_width <= 0.0
        || raw_ascent + raw_descent <= 0.0
        || svg_raw.len() > 1_500_000
    {
        return Err("公式尺寸超出范围".to_owned());
    }
    let xml = roxmltree::Document::parse(svg_raw).map_err(|error| error.to_string())?;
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
    let danger = danger_hex(key.dark);
    let link = link_hex(key.dark);
    let svg_text = svg_raw
        .replace("currentColor", ink)
        .replace(UNDEFINED_SENTINEL_LOWER, &danger)
        .replace(UNDEFINED_SENTINEL_UPPER, &danger)
        .replace(EQ_LINK_SENTINEL_LOWER, link)
        .replace(EQ_LINK_SENTINEL_UPPER, link);
    let svg: Arc<str> = Arc::from(svg_text);
    let tree =
        resvg::usvg::Tree::from_str(svg.as_ref(), options).map_err(|error| error.to_string())?;
    let unit = (key.em_x10 as f32 / 10.0) / 1000.0;
    let width = raw_width * unit;
    let ascent = raw_ascent * unit;
    let descent = raw_descent * unit;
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
    Ok((
        raster.image,
        svg,
        px(width),
        px(ascent),
        px(descent),
        raster.scale,
    ))
}

pub(super) fn sanitize_export_svg(svg_raw: &str) -> String {
    svg_raw
        .replace(UNDEFINED_SENTINEL_LOWER, "#cc0000")
        .replace(UNDEFINED_SENTINEL_UPPER, "#cc0000")
        .replace(EQ_LINK_SENTINEL_LOWER, "#0969da")
        .replace(EQ_LINK_SENTINEL_UPPER, "#0969da")
}

pub(super) fn rasterize(
    reply: Reply,
    key: &Key,
    options: &resvg::usvg::Options<'_>,
    bounds: RasterBounds,
) -> Rendered {
    let export_svg: Arc<str> = Arc::from(sanitize_export_svg(&reply.svg));
    let (image, svg, width, ascent, descent, raster_scale) = rasterize_svg_xml(
        &reply.svg,
        reply.width,
        reply.ascent,
        reply.descent,
        key,
        options,
        bounds,
    )?;

    let tag_image = if let Some(tag_svg) = reply.tag_svg.as_deref()
        && reply.tag_width > 0.0
        && reply.tag_ascent + reply.tag_descent > 0.0
    {
        let (t_img, t_svg, t_w, t_a, t_d, t_scale) = rasterize_svg_xml(
            tag_svg,
            reply.tag_width,
            reply.tag_ascent,
            reply.tag_descent,
            key,
            options,
            bounds,
        )?;
        Some(TagImage {
            image: t_img,
            svg: t_svg,
            width: t_w,
            ascent: t_a,
            descent: t_d,
            raster_scale: t_scale,
        })
    } else {
        None
    };

    let eq_links: Arc<[EqLink]> = reply
        .eq_links
        .into_iter()
        .filter(|link| {
            !link.label.is_empty()
                && [link.x, link.y, link.w, link.h].into_iter().all(f32::is_finite)
                && link.w > 0.0
                && link.h > 0.0
        })
        .collect();

    Ok(FormulaImage {
        image,
        svg,
        export_svg,
        width,
        ascent,
        descent,
        raster_scale,
        tag_image,
        eq_links,
        empty_macro: false,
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
    fn quickjs_renders_core_formulas_dynamic_glyphs_and_diagnostics() {
        let worker = Worker::start(RenderNotify::default());
        let cases = [
            (MathKind::Inline, r"A = \pi r^2"),
            (
                MathKind::Display,
                r"\mathbf{A} = \begin{pmatrix}
a_{11} & a_{12} & \cdots & a_{1n} \\
a_{m1} & a_{m2} & \cdots & a_{mn}
\end{pmatrix}",
            ),
        ];
        for (kind, tex) in cases {
            let key = Key::simple(tex.to_owned(), kind, 160, false);
            let reply = render_sync(&worker, &key);
            assert_eq!(reply.key, key);
            let image = reply.result.unwrap_or_else(|error| panic!("{tex}: {error}"));
            let dims = image.image.size(0);
            assert!(dims.width.0 > 70 && dims.height.0 > 5);
            let bytes = image.image.as_bytes(0).unwrap();
            assert!(bytes.chunks_exact(4).any(|pixel| pixel[3] != 0));
        }
        // 验证按需动态字形加载与非法语法诊断
        let dynamic = Key::simple(
            r"\mathbb{R} + \mathcal{F} + \mathfrak{g}".into(),
            MathKind::Inline,
            160,
            true,
        );
        let reply = render_sync(&worker, &dynamic);
        assert_eq!(reply.key, dynamic);
        assert!(
            reply.result.is_ok(),
            "动态字形公式应渲染成功：{:?}",
            reply.result.err()
        );

        // 语法结构错误仍应返回诊断错误
        let syntax_err = Key::simple(r"\frac{1}{".into(), MathKind::Inline, 160, false);
        let reply = render_sync(&worker, &syntax_err);
        assert!(reply.result.is_err(), "语法错误应返回诊断");

        // 未知命令走 noundefined 局部告警色渲染，不整条报错
        let undef = Key::simple(
            r"x + \undefinedPumiceTest{y}".into(),
            MathKind::Inline,
            160,
            false,
        );
        let reply = render_sync(&worker, &undef);
        let undef_img = reply
            .result
            .unwrap_or_else(|e| panic!("noundefined 应局部标红而非整条失败：{e}"));
        let danger = danger_hex(false);
        assert!(
            undef_img.svg.contains(&danger),
            "未知命令应映射为主题告警色 {danger}：{}",
            &undef_img.svg[..undef_img.svg.len().min(300)]
        );
        assert!(!undef_img.svg.contains(UNDEFINED_SENTINEL_LOWER));
    }

    #[test]
    fn quickjs_renders_typora_1_14_9_section_9_and_extended_features() {
        let worker = Worker::start(RenderNotify::default());

        // 1. 9.1 行内公式与 9.2 矩阵/定积分/分段函数(含 x < 0)/化学平衡(含 <=>)/begingroup+\mathbb{1}
        let cases = [
            (MathKind::Inline, r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}"),
            (MathKind::Inline, r"e^{i\pi} + 1 = 0"),
            (MathKind::Inline, r"A \cap B \subseteq A \cup B"),
            (
                MathKind::Display,
                r"\mathbf{V}_1 \times \mathbf{V}_2 = \begin{vmatrix}
\mathbf{i} & \mathbf{j} & \mathbf{k} \\
\frac{\partial X}{\partial u} & \frac{\partial Y}{\partial u} & 0 \\
\frac{\partial X}{\partial v} & \frac{\partial Y}{\partial v} & 0
\end{vmatrix}",
            ),
            (
                MathKind::Display,
                r"\int_{-\infty}^{+\infty} e^{-x^2} \, dx = \sqrt{\pi}",
            ),
            (
                MathKind::Display,
                r"\begin{aligned}
f(x) &= \begin{cases}
x^2, & x \ge 0 \\
-x^2, & x < 0
\end{cases} \\
\nabla \cdot \mathbf{E} &= \frac{\rho}{\varepsilon_0}
\end{aligned}",
            ),
            (
                MathKind::Display,
                r"\begingroup
\newcommand{\myvec}[1]{\boldsymbol{#1}}
\myvec{v} \in \mathbb{R}^n, \quad \text{指标向量：}\mathbb{1}_{A}(x)
\endgroup",
            ),
            (MathKind::Display, r"\ce{2H2 + O2 ->[\text{点燃}] 2H2O}"),
            (
                MathKind::Display,
                r"\ce{CO2 + C <=> 2CO} \qquad \ce{SO4^2- + Ba^2+ -> BaSO4 v}",
            ),
            (MathKind::Display, r"\cancel{x} + \braket{\psi|\phi} + \xleftarrow{a} + \textcolor{blue}{z}"),
            (MathKind::Inline, r"\R \cup \C \rarr \infin"),
            (MathKind::Display, r"\xymatrix{ A \ar[r]^f & B }"),
        ];
        for (kind, tex) in cases {
            let key = Key::simple(tex.to_owned(), kind, 160, false);
            let img = render_sync(&worker, &key)
                .result
                .unwrap_or_else(|e| panic!("{tex} 渲染失败：{e}"));
            assert!(!img.empty_macro, "{tex} 不应被识别为空宏");
            assert!(
                f32::from(img.width) > 10.0 && f32::from(img.ascent + img.descent) > 5.0,
                "{tex} 尺寸异常：{} × {}",
                f32::from(img.width),
                f32::from(img.ascent + img.descent)
            );
            assert!(!img.svg.contains(&danger_hex(false)), "{tex} 不应包含未定义命令");
            if tex.contains("点燃") {
                let xml = roxmltree::Document::parse(&img.svg).expect("合法 SVG");
                let label = xml
                    .descendants()
                    .filter_map(|node| node.text().filter(|_| node.has_tag_name("text")))
                    .collect::<String>();
                assert!(label.contains("点燃"), "化学反应条件缺失：{label}");
            }
        }

        // 2. \tag{1} + \label{eq:basel} 拆分为主公式 + 右对齐编号
        let tagged = Key::simple(
            r"\sum_{n=1}^{\infty} \frac{1}{n^2} = \frac{\pi^2}{6} \label{eq:basel} \tag{1}".into(),
            MathKind::Display,
            160,
            false,
        );
        let tagged_img = render_sync(&worker, &tagged)
            .result
            .unwrap_or_else(|e| panic!("带 tag 公式失败：{e}"));
        assert!(f32::from(tagged_img.width) > 40.0);
        let tag = tagged_img
            .tag_image
            .as_ref()
            .expect("带 \\tag 公式应拆分出 tag_image");
        assert!(f32::from(tag.width) > 8.0 && f32::from(tag.ascent + tag.descent) > 8.0);
        assert!(
            !tag.svg.contains("<text"),
            "纯数字 \\tag(1) 应使用 NewCM 矢量路径而非系统文本回退：{}",
            &tag.svg[..tag.svg.len().min(300)]
        );
        assert!(
            tag.image.as_bytes(0).unwrap().chunks_exact(4).any(|p| p[3] != 0),
            "编号位图应包含可见像素"
        );

        // flalign / multline 宽度应受 containerWidth 约束，不超出光栅预算
        for (env_name, env_tex) in [
            ("flalign", r"\begin{flalign} a &= b & c &= d \tag{3} \end{flalign}"),
            ("multline", r"\begin{multline} a + b + c + d \\ + e + f + g \tag{4} \end{multline}"),
        ] {
            let env_key = Key::with_context(
                env_tex.to_owned(),
                MathKind::Display,
                160,
                false,
                MathTagsMode::Ams,
                false,
                0,
                None,
                None,
            );
            let env_img = render_sync(&worker, &env_key)
                .result
                .unwrap_or_else(|e| panic!("{env_name} 渲染失败：{e}"));
            assert!(
                f32::from(env_img.width) < 1000.0,
                "{env_name} 宽度过大：{}",
                f32::from(env_img.width)
            );
            assert!(env_img.tag_image.is_some(), "{env_name} 应拆分出 tag_image");
        }

        // 3. \eqref{eq:basel} / \ref{eq:basel} 提取点击热区、剥离 <a> 并着主题链接蓝；
        //    悬空 \eqref{missing} 显示 (???) 且不整条失败、不变蓝。
        let labels: Arc<[(String, String)]> =
            Arc::from(vec![("eq:basel".to_owned(), "1".to_owned())]);
        for (tex, dark) in [
            (r"\eqref{eq:basel}", false),
            (r"\ref{eq:basel}", false),
            (r"\eqref{eq:basel}", true),
        ] {
            let eqref = Key::with_context(
                tex.into(),
                MathKind::Inline,
                160,
                dark,
                MathTagsMode::Ams,
                false,
                0,
                None,
                Some(Arc::clone(&labels)),
            );
            let eqref_img = render_sync(&worker, &eqref)
                .result
                .unwrap_or_else(|e| panic!("{tex} 失败：{e}"));
            assert_eq!(eqref_img.eq_links.len(), 1);
            assert_eq!(eqref_img.eq_links[0].label, "eq:basel");
            assert!(eqref_img.eq_links[0].w > 0.5 && eqref_img.eq_links[0].h > 0.5);
            let expected_blue = link_hex(dark);
            assert!(
                eqref_img.svg.contains(expected_blue),
                "{tex} (dark={dark}) 应着链接蓝 {expected_blue}"
            );
            assert!(!eqref_img.svg.contains(EQ_LINK_SENTINEL_LOWER));
            assert!(eqref_img.export_svg.contains("#0969da"));
            assert!(!eqref_img.export_svg.contains(EQ_LINK_SENTINEL_LOWER));
        }

        for missing_tex in [r"\eqref{missing}", r"\ref{missing}"] {
            let missing_ref = Key::simple(missing_tex.into(), MathKind::Inline, 160, false);
            let missing_img = render_sync(&worker, &missing_ref)
                .result
                .unwrap_or_else(|e| panic!("悬空 {missing_tex} 应显示 ??? 而非失败：{e}"));
            assert!(missing_img.eq_links.is_empty());
            assert!(
                missing_img.svg.contains(link_hex(false)),
                "悬空引用 {missing_tex} 应同样着链接蓝"
            );
            assert!(!missing_img.svg.contains(EQ_LINK_SENTINEL_LOWER));
        }

        // 4. 纯宏定义块返回 empty_macro = true
        let macro_only = Key::simple(r"\newcommand{\foo}{x}".into(), MathKind::Display, 160, false);
        let macro_img = render_sync(&worker, &macro_only)
            .result
            .unwrap_or_else(|e| panic!("纯宏定义块不应报错：{e}"));
        assert!(macro_img.empty_macro, "纯宏定义块应标记 empty_macro");

        // 5. 递归宏炸弹被 maxBuffer 拦截并安全报错
        let bomb = Key::simple(r"\def\a{\a}\a".into(), MathKind::Inline, 160, false);
        assert!(render_sync(&worker, &bomb).result.is_err(), "递归宏应被拦截报错");

        // 6. begingroup 局部宏不泄漏到下一个公式
        let leak_check = Key::simple(r"\myvec{v}".into(), MathKind::Inline, 160, false);
        let leak_img = render_sync(&worker, &leak_check)
            .result
            .unwrap_or_else(|e| panic!("局部宏泄漏检测失败：{e}"));
        assert!(
            leak_img.svg.contains(&danger_hex(false)),
            "\\begingroup 内的 \\myvec 不应泄漏到后续独立公式"
        );

        // 7. 顶层宏 preamble 透传有效，且损坏的 preamble 不连带破坏后续公式
        let preamble: Arc<str> = Arc::from(r"\newcommand{\pumiceVec}[1]{\mathbf{#1}}");
        let with_macro = Key::with_context(
            r"\pumiceVec{F} = m\pumiceVec{a}".into(),
            MathKind::Display,
            160,
            false,
            MathTagsMode::None,
            false,
            0,
            Some(preamble),
            None,
        );
        let with_macro_img = render_sync(&worker, &with_macro)
            .result
            .unwrap_or_else(|e| panic!("前置宏透传失败：{e}"));
        assert!(!with_macro_img.svg.contains(&danger_hex(false)));

        let bad_preamble: Arc<str> = Arc::from(r"\newcommand{\broken{");
        let with_bad_macro = Key::with_context(
            r"x + 1".into(),
            MathKind::Inline,
            160,
            false,
            MathTagsMode::None,
            false,
            0,
            Some(bad_preamble),
            None,
        );
        assert!(render_sync(&worker, &with_bad_macro).result.is_ok());

        // 8. 自动编号模式 (ams / all) 与 physics 开关
        let ams_eq = Key::with_context(
            r"\begin{equation} a^2 + b^2 = c^2 \end{equation}".into(),
            MathKind::Display,
            160,
            false,
            MathTagsMode::Ams,
            false,
            2,
            None,
            None,
        );
        let ams_img = render_sync(&worker, &ams_eq)
            .result
            .unwrap_or_else(|e| panic!("AMS 自动编号失败：{e}"));
        assert!(ams_img.tag_image.is_some(), "AMS equation 应生成编号图像");

        let all_eq = Key::with_context(
            r"x^2 + y^2 = z^2".into(),
            MathKind::Display,
            160,
            false,
            MathTagsMode::All,
            false,
            0,
            None,
            None,
        );
        let all_img = render_sync(&worker, &all_eq)
            .result
            .unwrap_or_else(|e| panic!("ALL 自动编号失败：{e}"));
        assert!(all_img.tag_image.is_some(), "All 模式普通块公式应生成编号图像");

        let phys_off = Key::simple(r"\dv{f}{x}".into(), MathKind::Inline, 160, false);
        let phys_off_img = render_sync(&worker, &phys_off).result.unwrap();
        assert!(
            phys_off_img.svg.contains(&danger_hex(false)),
            "physics 关闭时 \\dv 应为未定义命令"
        );
        let phys_on = Key::with_context(
            r"\dv{f}{x}".into(),
            MathKind::Inline,
            160,
            false,
            MathTagsMode::None,
            true,
            0,
            None,
            None,
        );
        let phys_on_img = render_sync(&worker, &phys_on)
            .result
            .unwrap_or_else(|e| panic!("physics 开启失败：{e}"));
        assert!(
            !phys_on_img.svg.contains(&danger_hex(false)),
            "physics 开启时 \\dv 应正常渲染"
        );
    }

    #[test]
    fn worker_exits_cleanly_on_idle_timeout_and_renderer_restarts() {
        let worker = Worker::start_with_idle(Duration::from_millis(80), RenderNotify::default());
        let key = Key::simple("x^2".into(), MathKind::Inline, 160, false);
        let reply = render_sync(&worker, &key);
        assert!(reply.result.is_ok());

        // 空闲超过 80ms 后工作线程应优雅断开以释放 JS 运行时内存。
        assert!(matches!(
            worker.replies.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));

        // 通过 MathRenderer 验证断开后可透明重启并保持前置宏透传与编号一致。
        let renderer = MathRenderer::default();
        renderer.cache.borrow_mut().worker = Some(worker);
        let macro_key = Key::with_context(
            r"\myR + 1".into(),
            MathKind::Display,
            160,
            false,
            MathTagsMode::All,
            false,
            4,
            Some(Arc::from(r"\newcommand{\myR}{\mathbb{R}}")),
            None,
        );
        assert!(renderer.get(&macro_key, true, false).is_none());
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if !renderer.poll().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let img = match renderer.get(&macro_key, true, false) {
            Some(Ok(img)) => img,
            other => panic!(
                "空闲退出后的渲染器应自动重启并产出带宏与编号的结果：{:?}",
                other.map(|r| r.map(|_| "ok"))
            ),
        };
        assert!(!img.svg.contains(&danger_hex(false)));
        assert!(img.tag_image.is_some());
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

        let key = Key::simple(r"E = mc^2".into(), MathKind::Inline, 160, false);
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
            .map(|i| Key::simple(format!("x^{i} + y^{i}"), MathKind::Inline, 160, false))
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
        let key = Key::simple(
            r"\int_0^1 x^2 \, dx = \frac{1}{3}".into(),
            MathKind::Display,
            160,
            false,
        );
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
        let make = |tex: &str| Key::simple(tex.to_owned(), MathKind::Display, 160, false);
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

    #[test]
    fn end_to_end_parses_and_renders_math_with_labels_and_preamble() {
        let doc = r##"质能方程 $E = mc^2$，货币 \$19.99 到 \$29.99 不应解析为公式。

$$
\sum_{n=1}^{\infty} \frac{1}{n^2} = \frac{\pi^2}{6} \label{eq:basel} \tag{1}
$$

见公式 $\eqref{eq:basel}$。
"##;

        let md = pumice_core::Markdown::parse_with(doc, pumice_core::MarkdownOptions::all());
        assert_eq!(md.math.len(), 3);
        assert_eq!(md.math_index.blocks.len(), 1);
        let basel_entry = md
            .math_index
            .label_entry("eq:basel")
            .expect("应注册 eq:basel 标签");
        assert_eq!(basel_entry.tag, "1");

        let worker = Worker::start(RenderNotify::default());
        let known_labels: Arc<[(String, String)]> =
            Arc::from(md.math_index.known_labels());
        let danger = danger_hex(false);
        let mut saw_tagged = false;
        let mut saw_eqref_link = false;

        for formula in &md.math {
            let tex = doc[formula.content.clone()].to_owned();
            let preamble = md
                .math_index
                .preamble_before(doc, formula.range.start)
                .map(Arc::<str>::from);
            let eq_seed = if formula.kind == MathKind::Display {
                md.math_index.eq_seed_for(formula.range.start)
            } else {
                0
            };
            let labels = (tex.contains("\\eqref") || tex.contains("\\ref"))
                .then(|| Arc::clone(&known_labels));
            let key = Key::with_context(
                tex.clone(),
                formula.kind,
                160,
                false,
                MathTagsMode::None,
                false,
                eq_seed,
                preamble,
                labels,
            );
            let img = render_sync(&worker, &key)
                .result
                .unwrap_or_else(|err| panic!("公式渲染失败 `{tex}`：{err}"));
            assert!(!img.empty_macro);
            assert!(!img.svg.contains(&danger), "公式不应包含未定义命令 `{tex}`");
            assert!(f32::from(img.width) > 8.0 && f32::from(img.ascent + img.descent) > 5.0);
            if tex.contains("\\tag{1}") {
                assert!(img.tag_image.is_some(), "巴塞尔公式应产出右对齐编号图");
                saw_tagged = true;
            }
            if tex.contains("\\eqref{eq:basel}") {
                assert_eq!(img.eq_links.len(), 1);
                assert_eq!(img.eq_links[0].label, "eq:basel");
                saw_eqref_link = true;
            }
        }
        assert!(saw_tagged, "应验证到带 \\tag(1) 的巴塞尔公式");
        assert!(saw_eqref_link, "应验证到 \\eqref{{eq:basel}} 的点击热区");
    }

    #[test]
    fn export_svg_batch_renders_inline_and_display_with_current_color() {
        let jobs = vec![
            Key::simple("E = mc^2".into(), MathKind::Inline, 160, false),
            Key::simple("\\int_0^1 x^2 \\, dx".into(), MathKind::Display, 160, false),
        ];
        let svgs = MathRenderer::render_export_svgs_blocking(jobs);
        assert_eq!(svgs.len(), 2);
        for svg in svgs {
            let svg = svg.expect("导出 SVG 渲染不应失败");
            assert!(svg.starts_with("<svg"), "应返回标准 SVG 标签");
            assert!(svg.contains("currentColor"), "导出 SVG 应保留 currentColor 语义");
        }
    }

    #[test]
    fn export_mathml_renders_standard_mathml_element() {
        let key = Key::simple("\\frac{a + b}{c^2}".into(), MathKind::Display, 160, false);
        let mml = MathRenderer::render_mathml_blocking(key).expect("MathML 导出不应失败");
        assert!(mml.starts_with("<math"), "应返回 <math> 根节点，实际：{mml}");
        assert!(
            mml.contains("http://www.w3.org/1998/Math/MathML"),
            "应包含标准 MathML 命名空间：{mml}"
        );
        assert!(mml.contains("<mfrac"), "应包含分数节点 <mfrac>：{mml}");
    }
}
