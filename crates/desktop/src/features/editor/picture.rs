//! 编辑器内图片解码缓存、占位框与块/行内图片渲染。

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    future::Future,
    hash::{Hash, Hasher},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context as _;
use gpui::{http_client::Inner as HttpBodyInner, prelude::*, *};
use pumice_core::{Markdown, PictureSizing, Selection};
use pumice_storage::{
    MAX_DATA_URI_RAW_BYTES, MAX_REMOTE_IMAGE_BYTES, ResolvedPicture,
};

use super::{layout, lightbox::Lightbox, live_render, reveal::PictureEdit};

/// 图片预览的实测绘制框，用于拖选命中及顶层块级图片的左右留白检测。
#[derive(Clone, Copy, Debug)]
pub struct PicturePreviewBounds {
    pub(super) frame: Bounds<Pixels>,
    pub(super) dismiss_in_margin: bool,
}

impl PicturePreviewBounds {
    pub(super) fn drag_endpoint(
        self,
        position: Point<Pixels>,
        anchor: usize,
        source: &Range<usize>,
    ) -> Option<usize> {
        // 命中预览时取拖选方向上较远的源码边界，让图片的源码包含在选区内。
        self.frame
            .contains(&position)
            .then_some(if anchor >= source.end {
                source.start
            } else {
                source.end
            })
    }
}

/// `data:` URI 的解码字节、尺寸与资源键缓存，避免每帧重复执行 Base64 解码与头探测。
#[derive(Clone)]
pub struct CachedDataUri {
    pub mime: String,
    pub bytes: Arc<Vec<u8>>,
    pub resource: Resource,
    pub size: Option<(u32, u32)>,
}

pub(super) struct DataUriCacheEntry {
    pub(super) value: Option<CachedDataUri>,
    pub(super) bytes: usize,
    pub(super) last_used: u64,
}

/// 编辑器内图片选中、尺寸探测、真实绘制框、解码缓存与灯箱的统一运行态容器。
pub(super) struct PictureRuntimeState {
    pub(super) selected: Option<PictureEdit>,
    /// 用户通过 `Esc` 或点击左右留白显式收起的图片起点（在下次点击该图或移动光标/编辑时清除）。
    pub(super) dismissed: Option<usize>,
    pub(super) sizes: RefCell<HashMap<PathBuf, Option<(u32, u32)>>>,
    pub(super) data_uris: RefCell<HashMap<u64, DataUriCacheEntry>>,
    pub(super) data_uri_bytes: Cell<usize>,
    pub(super) data_uri_clock: Cell<u64>,
    pub(super) probing: RefCell<HashSet<PathBuf>>,
    pub(super) pending_probes: RefCell<Vec<PathBuf>>,
    pub(super) probe_scheduled: Cell<bool>,
    pub(super) boxes: RefCell<HashMap<usize, (f32, f32)>>,
    pub(super) preview_bounds: RefCell<HashMap<usize, PicturePreviewBounds>>,
    pub(super) pending_relayouts: RefCell<Vec<usize>>,
    /// 图片收起过程中的视口锚定策略（点下方正文钉住下方正文；其余锚定图片原位归位）。
    pub(super) collapse_anchor: Option<super::source_reveal::RevealAnchorIntent>,
    /// 点击展开半滚出视口的图片后，首帧测量完成时执行一次平滑可见性校验。
    pub(super) pending_expand_reveal: Option<usize>,
    /// 方向键离开已展开图片时延迟到收起后执行的光标可见性揭示，避免用旧高度同步算错滚位。
    pub(super) deferred_caret_reveal: Option<usize>,
    pub(super) image_cache: Entity<EditorImageCache>,
    pub(super) lightbox: Option<Entity<Lightbox>>,
    /// 隐藏标签页 30 秒延迟彻底回收纹理的任务句柄。
    pub(super) hidden_release_task: Option<Task<()>>,
}

impl PictureRuntimeState {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            selected: None,
            dismissed: None,
            sizes: RefCell::new(HashMap::new()),
            data_uris: RefCell::new(HashMap::new()),
            data_uri_bytes: Cell::new(0),
            data_uri_clock: Cell::new(0),
            probing: RefCell::new(HashSet::new()),
            pending_probes: RefCell::new(Vec::new()),
            probe_scheduled: Cell::new(false),
            boxes: RefCell::new(HashMap::new()),
            preview_bounds: RefCell::new(HashMap::new()),
            pending_relayouts: RefCell::new(Vec::new()),
            collapse_anchor: None,
            pending_expand_reveal: None,
            deferred_caret_reveal: None,
            image_cache: EditorImageCache::new(cx),
            lightbox: None,
            hidden_release_task: None,
        }
    }

    pub(super) fn clear_data_uri_cache(&self) {
        self.data_uris.borrow_mut().clear();
        self.data_uri_bytes.set(0);
    }

    pub(super) fn select_explicitly(&mut self, start: usize) {
        self.selected = Some(PictureEdit::Explicit(start));
    }

    pub(super) fn clear_selection_retention(&mut self) {
        if matches!(self.selected, Some(PictureEdit::Selection(_))) {
            self.selected = None;
        }
    }

    /// 文档路径变更时清空本地尺寸与框缓存，供重新探测。
    pub(super) fn clear_for_path_change(&self) {
        self.sizes.borrow_mut().clear();
        self.clear_data_uri_cache();
        self.probing.borrow_mut().clear();
        self.boxes.borrow_mut().clear();
        self.preview_bounds.borrow_mut().clear();
    }

    /// 切换/重载文档时清空全部文档级图片选中、探测与解码缓存（调用方需先关闭灯箱）。
    pub(super) fn reset_for_document(&mut self, window: &mut Window, cx: &mut App) {
        self.hidden_release_task = None;
        self.selected = None;
        self.dismissed = None;
        self.sizes.borrow_mut().clear();
        self.clear_data_uri_cache();
        self.probing.borrow_mut().clear();
        self.pending_probes.borrow_mut().clear();
        self.boxes.borrow_mut().clear();
        self.preview_bounds.borrow_mut().clear();
        self.pending_relayouts.borrow_mut().clear();
        self.collapse_anchor = None;
        self.pending_expand_reveal = None;
        self.deferred_caret_reveal = None;
        self.image_cache.update(cx, |cache, cx| cache.clear(window, cx));
    }
}
use crate::ui::{
    icons,
    theme::{ActiveTheme, Theme},
};

/// 宿主编辑器需提供图片路径解析、尺寸查询、图片缓存与选区聚焦能力。
pub trait PictureHost: Sized + 'static {
    fn resolve_picture(&self, target: &str) -> Option<ResolvedPicture>;
    /// 可选的 `data:` URI 缓存查询；返回 `Some(result)` 表示宿主已缓存解码结果与资源键。
    fn resolve_data_uri(&self, _target: &str) -> Option<Option<CachedDataUri>> {
        None
    }
    fn image_cache(&self) -> &Entity<EditorImageCache>;
    fn slice_doc(&self, range: Range<usize>) -> String;
    fn zoom_scale(&self) -> f32;
    fn record_picture_box(&self, start: usize, w: f32, h: f32);
    fn record_picture_preview_bounds(&self, _start: usize, _bounds: PicturePreviewBounds) {}
    fn select_picture(
        &mut self,
        start: usize,
        alt_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn open_picture_context_menu(
        &mut self,
        _start: usize,
        _pos: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

#[derive(Clone)]
pub struct DecodedPicture {
    pub image: Arc<RenderImage>,
    pub logical_size: (u32, u32),
}

pub enum PictureCacheState {
    Loading,
    Ready(DecodedPicture),
    Failed,
}

/// 图片当前展示状态（作为正文/块级/表格/HTML `<img>`/`<video poster>` 的单一真相源）。
#[derive(Clone)]
pub enum PictureStatus {
    Ready(DecodedPicture),
    Loading,
    Failed,
}

impl PictureStatus {
    /// 加载中与失败态均不渲染占位卡片，仅展示图标与源文本（对齐 Typora）。
    pub fn is_source_only(&self) -> bool {
        !matches!(self, Self::Ready(_))
    }

    pub fn icon_path(&self) -> &'static str {
        match self {
            Self::Failed => icons::IMAGE_OFF,
            Self::Ready(_) | Self::Loading => icons::IMAGE,
        }
    }

    pub fn ready_size(&self) -> Option<(u32, u32)> {
        match self {
            Self::Ready(decoded) => Some(decoded.logical_size),
            Self::Loading | Self::Failed => None,
        }
    }
}

/// 图片解码缓存的像素字节上限（约 96 MiB）与条目数上限，超出后按 LRU 释放旧图纹理。
const MAX_IMAGE_CACHE_BYTES: usize = 96 * 1024 * 1024;
/// 隐藏标签页切走第一阶段保留的 LRU 低水位纹理预算（16 MiB，来回秒切零闪烁）。
pub(super) const HIDDEN_TAB_IMAGE_CACHE_BUDGET: usize = 16 * 1024 * 1024;
const MAX_IMAGE_CACHE_ITEMS: usize = 256;

fn decoded_picture_bytes(decoded: &DecodedPicture) -> usize {
    let frames = decoded.image.frame_count().max(1);
    let sz = decoded.image.size(0);
    let w = sz.width.0.max(1) as usize;
    let h = sz.height.0.max(1) as usize;
    w.saturating_mul(h)
        .saturating_mul(4)
        .saturating_mul(frames)
        .max(4096)
}

enum CacheEntry {
    Loading {
        last_used: Cell<u64>,
    },
    Loaded {
        result: Result<DecodedPicture, ImageCacheError>,
        bytes: usize,
        last_used: Cell<u64>,
    },
}

/// 编辑器私有图片缓存：统一缓存本地文件与远程 HTTP(S) 图片的解码结果及真实逻辑尺寸，带 LRU 字节预算。
pub struct EditorImageCache {
    items: HashMap<u64, CacheEntry>,
    total_bytes: usize,
    access_clock: Cell<u64>,
}

impl EditorImageCache {
    pub fn new(cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            items: HashMap::new(),
            total_bytes: 0,
            access_clock: Cell::new(0),
        });
        cx.observe_release(&entity, |cache, cx| {
            cache.total_bytes = 0;
            for (_, entry) in std::mem::take(&mut cache.items) {
                if let CacheEntry::Loaded {
                    result: Ok(decoded),
                    ..
                } = entry
                {
                    cx.drop_image(decoded.image, None);
                }
            }
        })
        .detach();
        entity
    }

    fn next_stamp(&self) -> u64 {
        let next = self.access_clock.get().wrapping_add(1);
        self.access_clock.set(next);
        next
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut App) {
        self.total_bytes = 0;
        for (_, entry) in std::mem::take(&mut self.items) {
            if let CacheEntry::Loaded {
                result: Ok(decoded),
                ..
            } = entry
            {
                cx.drop_image(decoded.image, Some(window));
            }
        }
    }

    /// 按 LRU 将活跃纹理缓存收缩至指定字节预算（供隐藏标签页两段式回收调用）。
    pub fn shrink_to_budget(&mut self, max_bytes: usize, window: &mut Window, cx: &mut App) {
        while self.total_bytes > max_bytes {
            let oldest = self
                .items
                .iter()
                .filter_map(|(&key, entry)| match entry {
                    CacheEntry::Loaded { last_used, .. } => Some((key, last_used.get())),
                    CacheEntry::Loading { .. } => None,
                })
                .min_by_key(|&(_, stamp)| stamp)
                .map(|(key, _)| key);
            let Some(evict_key) = oldest else {
                break;
            };
            if let Some(CacheEntry::Loaded {
                result, bytes, ..
            }) = self.items.remove(&evict_key)
            {
                self.total_bytes = self.total_bytes.saturating_sub(bytes);
                if let Ok(decoded) = result {
                    cx.drop_image(decoded.image, Some(window));
                }
            }
        }
        if max_bytes == 0 {
            self.items
                .retain(|_, entry| matches!(entry, CacheEntry::Loading { .. }));
        }
    }

    pub fn peek(&self, resource: &Resource) -> Option<PictureCacheState> {
        let key = resource_hash(resource);
        let entry = self.items.get(&key)?;
        let stamp = self.next_stamp();
        match entry {
            CacheEntry::Loading { last_used } => {
                last_used.set(stamp);
                Some(PictureCacheState::Loading)
            }
            CacheEntry::Loaded {
                result, last_used, ..
            } => {
                last_used.set(stamp);
                match result {
                    Ok(decoded) => Some(PictureCacheState::Ready(decoded.clone())),
                    Err(_) => Some(PictureCacheState::Failed),
                }
            }
        }
    }

    fn mark_loading(&mut self, key: u64) {
        let stamp = self.next_stamp();
        self.items.insert(
            key,
            CacheEntry::Loading {
                last_used: Cell::new(stamp),
            },
        );
    }

    fn insert_loaded(
        &mut self,
        key: u64,
        result: Result<DecodedPicture, ImageCacheError>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let bytes = result.as_ref().map_or(0, decoded_picture_bytes);
        let stamp = self.next_stamp();
        if let Some(CacheEntry::Loaded {
            result: old_res,
            bytes: old_bytes,
            ..
        }) = self.items.insert(
            key,
            CacheEntry::Loaded {
                result,
                bytes,
                last_used: Cell::new(stamp),
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            if let Ok(decoded) = old_res {
                cx.drop_image(decoded.image, Some(window));
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.evict_to_budget(key, window, cx);
    }

    fn evict_to_budget(&mut self, protected: u64, window: &mut Window, cx: &mut App) {
        while self.total_bytes > MAX_IMAGE_CACHE_BYTES || self.items.len() > MAX_IMAGE_CACHE_ITEMS {
            let oldest = self
                .items
                .iter()
                .filter_map(|(&key, entry)| match entry {
                    CacheEntry::Loaded { last_used, .. } if key != protected => {
                        Some((key, last_used.get()))
                    }
                    _ => None,
                })
                .min_by_key(|&(_, stamp)| stamp)
                .map(|(key, _)| key);
            let Some(evict_key) = oldest else {
                break;
            };
            if let Some(CacheEntry::Loaded {
                result, bytes, ..
            }) = self.items.remove(&evict_key)
            {
                self.total_bytes = self.total_bytes.saturating_sub(bytes);
                if let Ok(decoded) = result {
                    cx.drop_image(decoded.image, Some(window));
                }
            }
        }
    }
}

fn resource_hash(resource: &Resource) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    resource.hash(&mut hasher);
    hasher.finish()
}

fn quantized_scale_quarter(scale_factor: f32) -> u8 {
    let norm = live_render::normalize_display_scale(scale_factor);
    (norm * 4.0).round().clamp(8.0, 12.0) as u8
}

#[derive(Clone, Hash)]
struct BytesDecodeSource {
    mime: Option<String>,
    bytes: Arc<Vec<u8>>,
    max_bytes: usize,
    scale_quarter: u8,
}

#[derive(Clone)]
enum BytesDecodeAsset {}

impl Asset for BytesDecodeAsset {
    type Source = BytesDecodeSource;
    type Output = Result<DecodedPicture, ImageCacheError>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let bg = cx.background_executor().clone();
        let display_scale = f32::from(source.scale_quarter) / 4.0;
        async move {
            bg.spawn(async move {
                super::image_decode::decode_picture_bytes_with_limit(
                    &source.bytes,
                    source.mime.as_deref(),
                    source.max_bytes,
                    display_scale,
                )
                .map_err(|msg| ImageCacheError::Asset(msg.into()))
            })
            .await
        }
    }
}

#[derive(Clone, Hash)]
struct LocalPictureSource {
    path: Arc<Path>,
    scale_quarter: u8,
}

#[derive(Clone)]
enum LocalPictureAsset {}

impl Asset for LocalPictureAsset {
    type Source = LocalPictureSource;
    type Output = Result<DecodedPicture, ImageCacheError>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let bg = cx.background_executor().clone();
        let display_scale = f32::from(source.scale_quarter) / 4.0;
        async move {
            bg.spawn(async move {
                super::image_decode::decode_local_picture(source.path.as_ref(), display_scale)
                    .map_err(|msg| ImageCacheError::Asset(msg.into()))
            })
            .await
        }
    }
}

#[derive(Clone)]
enum RemoteFetchAsset {}

impl Asset for RemoteFetchAsset {
    type Source = SharedUri;
    type Output = Result<Arc<Vec<u8>>, ImageCacheError>;

    fn load(
        uri: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let client = cx.http_client();
        async move {
            let response = client
                .get(uri.as_ref(), ().into(), true)
                .await
                .with_context(|| format!("loading image asset from {uri:?}"))?;
            if !response.status().is_success() {
                return Err(ImageCacheError::BadStatus {
                    uri,
                    status: response.status(),
                    body: String::new(),
                });
            }
            let bytes = match response.into_body().0 {
                HttpBodyInner::Empty => Vec::new(),
                HttpBodyInner::Bytes(cursor) => cursor.into_inner().to_vec(),
                HttpBodyInner::AsyncReader(_) => {
                    return Err(ImageCacheError::Asset("不支持流式 HTTP 响应体".into()));
                }
            };
            if bytes.len() > MAX_REMOTE_IMAGE_BYTES {
                return Err(ImageCacheError::Asset("远程图片超过 32 MiB 限制".into()));
            }
            Ok(Arc::new(bytes))
        }
    }
}

/// 查询图片当前解码状态，不做任何阻塞 I/O；未缓存且可解析时返回 `Loading`。
pub fn peek_picture_status<H: PictureHost>(host: &H, target: &str, cx: &App) -> PictureStatus {
    if target.trim_start().starts_with("data:")
        && let Some(cached) = host.resolve_data_uri(target)
    {
        let Some(entry) = cached else {
            return PictureStatus::Failed;
        };
        let cache = host.image_cache().read(cx);
        return match cache.peek(&entry.resource) {
            Some(PictureCacheState::Ready(decoded)) => PictureStatus::Ready(decoded),
            Some(PictureCacheState::Failed) => PictureStatus::Failed,
            Some(PictureCacheState::Loading) | None => PictureStatus::Loading,
        };
    }
    let Some(resolved) = host.resolve_picture(target) else {
        return PictureStatus::Failed;
    };
    let cache = host.image_cache().read(cx);
    let state = match &resolved {
        ResolvedPicture::Local(path) => cache.peek(&Resource::Path(Arc::from(path.as_path()))),
        ResolvedPicture::Remote(uri) => cache.peek(&Resource::Uri(SharedUri::from(uri.clone()))),
        ResolvedPicture::DataUri { mime, bytes } => cache.peek(&data_uri_resource(mime, bytes)),
    };
    match state {
        Some(PictureCacheState::Ready(decoded)) => PictureStatus::Ready(decoded),
        Some(PictureCacheState::Failed) => PictureStatus::Failed,
        Some(PictureCacheState::Loading) | None => PictureStatus::Loading,
    }
}

enum LoaderSource {
    Resolved(ResolvedPicture),
    CachedData(CachedDataUri),
}

/// 零尺寸异步加载触发元素：用于在仅显示源文本（不挂载 `img(...)`）期间驱动 `EditorImageCache` 拉取与解码。
pub fn picture_loader_element<H: PictureHost>(host: &H, target: &str) -> Option<AnyElement> {
    let source = if target.trim_start().starts_with("data:")
        && let Some(cached) = host.resolve_data_uri(target)
    {
        LoaderSource::CachedData(cached?)
    } else {
        LoaderSource::Resolved(host.resolve_picture(target)?)
    };
    let cache = host.image_cache().clone();
    Some(PictureLoader { cache, source }.into_any_element())
}

struct PictureLoader {
    cache: Entity<EditorImageCache>,
    source: LoaderSource,
}

impl IntoElement for PictureLoader {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for PictureLoader {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = gpui::Style {
            position: Position::Absolute,
            size: size(px(0.), px(0.)).map(Into::into),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let cache = &self.cache;
        let scale_quarter = quantized_scale_quarter(window.scale_factor());
        match &self.source {
            LoaderSource::Resolved(ResolvedPicture::Local(path)) => {
                let path_arc: Arc<Path> = Arc::from(path.as_path());
                let resource = Resource::Path(path_arc.clone());
                let source = LocalPictureSource {
                    path: path_arc,
                    scale_quarter,
                };
                let _ = ensure_cached_image(cache, &resource, window, cx, |window, cx| {
                    window.use_asset::<AssetLogger<LocalPictureAsset>>(&source, cx)
                });
            }
            LoaderSource::Resolved(ResolvedPicture::Remote(uri)) => {
                let uri_shared = SharedUri::from(uri.clone());
                let resource = Resource::Uri(uri_shared.clone());
                let _ = ensure_cached_image(cache, &resource, window, cx, |window, cx| {
                    match window.use_asset::<AssetLogger<RemoteFetchAsset>>(&uri_shared, cx)? {
                        Ok(bytes) => {
                            let decode_key = BytesDecodeSource {
                                mime: None,
                                bytes,
                                max_bytes: MAX_REMOTE_IMAGE_BYTES,
                                scale_quarter,
                            };
                            window.use_asset::<AssetLogger<BytesDecodeAsset>>(&decode_key, cx)
                        }
                        Err(err) => Some(Err(err)),
                    }
                });
            }
            LoaderSource::Resolved(ResolvedPicture::DataUri { mime, bytes }) => {
                let resource = data_uri_resource(mime, bytes);
                let key = BytesDecodeSource {
                    mime: Some(mime.clone()),
                    bytes: Arc::new(bytes.clone()),
                    max_bytes: MAX_DATA_URI_RAW_BYTES,
                    scale_quarter,
                };
                let _ = ensure_cached_image(cache, &resource, window, cx, |window, cx| {
                    window.use_asset::<AssetLogger<BytesDecodeAsset>>(&key, cx)
                });
            }
            LoaderSource::CachedData(cached) => {
                let key = BytesDecodeSource {
                    mime: Some(cached.mime.clone()),
                    bytes: cached.bytes.clone(),
                    max_bytes: MAX_DATA_URI_RAW_BYTES,
                    scale_quarter,
                };
                let _ = ensure_cached_image(cache, &cached.resource, window, cx, |window, cx| {
                    window.use_asset::<AssetLogger<BytesDecodeAsset>>(&key, cx)
                });
            }
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

/// 渲染图片源文本前置图标（无悬停提示，加载中为图片图标、失败为斜线破损图标）。
#[allow(clippy::too_many_arguments)]
pub fn render_picture_source_icon<H: PictureHost>(
    host: &H,
    id: ElementId,
    target: &str,
    status: &PictureStatus,
    start: usize,
    alt_range: Option<Range<usize>>,
    font_size: f32,
    line_height: f32,
    icon_size: f32,
    in_link: bool,
    theme: Theme,
    entity: &Entity<H>,
    measure_only: bool,
) -> AnyElement {
    let icon_color = if in_link {
        theme.accent.primary
    } else {
        theme.text.primary
    };
    let owner_left = entity.clone();
    let owner_right = entity.clone();
    let loader = (!measure_only && matches!(status, PictureStatus::Loading))
        .then(|| picture_loader_element(host, target))
        .flatten();
    let icon_inner = div()
        .flex()
        .items_center()
        .h(px(font_size * 1.15))
        .when(in_link, |el| el.border_b_1().border_color(theme.accent.primary))
        .child(icons::icon(status.icon_path(), icon_size, icon_color));
    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .flex_shrink_0()
        .h(px(line_height))
        .pr(px(2.))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            cx.stop_propagation();
            let pos = event.position;
            owner_right.update(cx, |this, cx| {
                this.open_picture_context_menu(start, pos, window, cx);
            });
        })
        .on_click(move |_, window, cx| {
            let alt = alt_range.clone();
            owner_left.update(cx, |this, cx| {
                this.select_picture(start, alt, window, cx);
            });
        })
        .when_some(loader, |el, l| el.child(l))
        .child(icon_inner)
        .into_any_element()
}

/// 渲染非编辑态（如 HTML 块内 `<img>`）使用的「图标 + 源文本」回退元素。
#[allow(clippy::too_many_arguments)]
pub fn render_picture_source_fallback<H: PictureHost>(
    host: &H,
    target: &str,
    source_text: String,
    status: &PictureStatus,
    font_size: f32,
    line_height: f32,
    theme: Theme,
    measure_only: bool,
) -> AnyElement {
    let icon_size = (font_size * 0.95).round();
    let loader = (!measure_only && matches!(status, PictureStatus::Loading))
        .then(|| picture_loader_element(host, target))
        .flatten();
    div()
        .relative()
        .flex()
        .flex_wrap()
        .items_center()
        .max_w_full()
        .when_some(loader, |el, l| el.child(l))
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .h(px(line_height))
                .pr(px(2.))
                .child(icons::icon(status.icon_path(), icon_size, theme.text.primary)),
        )
        .child(
            div()
                .font_family(theme.mono())
                .text_size(px(font_size))
                .line_height(px(line_height))
                .text_color(theme.text.primary)
                .child(source_text),
        )
        .into_any_element()
}

struct AnimFrameState {
    frame_index: usize,
    last_frame_time: Option<std::time::Instant>,
}

/// 严格按给定 `(width, height)` 排版并绘制 `RenderImage`（兼容多帧动图）。
///
/// 绕开 GPUI 0.2.2 内置 `img()` 在 `request_layout` 强制注入 `style.aspect_ratio` 导致
/// Taffy `compute_leaf_layout` 将宽扁盒高度强行撑大至 `w / image_ratio` 并向下溢出覆盖后文的缺陷。
struct BoundedRenderImage {
    id: ElementId,
    image: Arc<RenderImage>,
    width: Pixels,
    height: Pixels,
    object_fit: ObjectFit,
}

impl IntoElement for BoundedRenderImage {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for BoundedRenderImage {
    type RequestLayoutState = usize;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let frame_count = self.image.frame_count();
        let frame_index = if frame_count > 1 {
            window.with_optional_element_state(global_id, |state, window| {
                let mut state = state.map(|slot| {
                    slot.unwrap_or(AnimFrameState {
                        frame_index: 0,
                        last_frame_time: None,
                    })
                });
                let mut idx = 0usize;
                if let Some(st) = &mut state {
                    st.frame_index %= frame_count;
                    let now = std::time::Instant::now();
                    if let Some(last) = st.last_frame_time {
                        let elapsed = now.saturating_duration_since(last);
                        let frame_duration =
                            std::time::Duration::from(self.image.delay(st.frame_index));
                        if frame_duration.is_zero() || elapsed >= frame_duration {
                            st.frame_index = (st.frame_index + 1) % frame_count;
                            st.last_frame_time =
                                Some(now - elapsed.saturating_sub(frame_duration));
                        }
                    } else {
                        st.last_frame_time = Some(now);
                    }
                    idx = st.frame_index;
                    window.request_animation_frame();
                }
                (idx, state)
            })
        } else {
            0
        };

        let style = gpui::Style {
            size: size(self.width.into(), self.height.into()),
            min_size: size(px(0.).into(), px(0.).into()),
            max_size: size(self.width.into(), self.height.into()),
            flex_shrink: 0.0,
            ..Default::default()
        };
        (window.request_layout(style, [], cx), frame_index)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _frame_index: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        frame_index: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return;
        }
        let target = compute_contained_paint_bounds(
            bounds,
            self.image.size(*frame_index),
            &self.object_fit,
        );
        if target.size.width <= px(0.) || target.size.height <= px(0.) {
            return;
        }
        let _ = window.paint_image(
            target,
            Corners::default(),
            self.image.clone(),
            *frame_index,
            false,
        );
    }
}

/// 计算图片在 `bounds` 内的实际绘制区域，并强制裁剪在 `bounds` 之内杜绝溢出覆盖相邻内容。
pub(super) fn compute_contained_paint_bounds(
    bounds: Bounds<Pixels>,
    image_size: Size<DevicePixels>,
    object_fit: &ObjectFit,
) -> Bounds<Pixels> {
    if image_size.width.0 <= 0 || image_size.height.0 <= 0 {
        return bounds;
    }
    let fitted = object_fit.get_bounds(bounds, image_size);
    let left = fitted.left().max(bounds.left()).min(bounds.right());
    let top = fitted.top().max(bounds.top()).min(bounds.bottom());
    let right = fitted.right().min(bounds.right()).max(left);
    let bottom = fitted.bottom().min(bounds.bottom()).max(top);
    Bounds::from_corners(point(left, top), point(right, bottom))
}

/// 构造受严格 `(w, h)` 排版边界约束的图片元素（供 `<img>` 与裸 `<svg>` 共用）。
pub(super) fn render_bounded_image(
    id: impl Into<ElementId>,
    image: Arc<RenderImage>,
    w: f32,
    h: f32,
    object_fit: ObjectFit,
) -> AnyElement {
    let w = if w.is_finite() { w.max(1.0) } else { 1.0 };
    let h = if h.is_finite() { h.max(1.0) } else { 1.0 };
    BoundedRenderImage {
        id: id.into(),
        image,
        width: px(w),
        height: px(h),
        object_fit,
    }
    .into_any_element()
}

fn render_ready_image(id_seed: usize, image: Arc<RenderImage>, w: f32, h: f32) -> AnyElement {
    render_bounded_image(("pic-img", id_seed), image, w, h, ObjectFit::Contain)
}

/// 按给定显示框尺寸渲染单张已就绪图片；未就绪时绝不渲染占位卡片，仅挂载必要的异步加载器。
#[allow(clippy::too_many_arguments)]
pub fn render_embedded_picture_sized<H: PictureHost>(
    host: &H,
    id_seed: usize,
    target: &str,
    _alt: &str,
    w: f32,
    h: f32,
    _theme: Theme,
    measure_only: bool,
    cx: &App,
) -> AnyElement {
    if measure_only {
        return div().w(px(w)).h(px(h)).into_any_element();
    }
    match peek_picture_status(host, target, cx) {
        PictureStatus::Ready(decoded) => render_ready_image(id_seed, decoded.image, w, h),
        PictureStatus::Loading => div()
            .relative()
            .when_some(picture_loader_element(host, target), |el, l| el.child(l))
            .into_any_element(),
        PictureStatus::Failed => div().into_any_element(),
    }
}

/// 渲染单张嵌入式图片（支持本地路径、HTTP(S) 与 Data URI，复用 `EditorImageCache`）。
/// 调用方应先通过 `peek_picture_status` 判断是否 `Ready`，非 `Ready` 场景需改为展示图标 + 源文本。
#[allow(clippy::too_many_arguments)]
pub fn render_embedded_picture<H: PictureHost>(
    host: &H,
    id_seed: usize,
    target: &str,
    alt: &str,
    sizing: PictureSizing,
    max_width: f32,
    max_height: f32,
    inline: bool,
    theme: Theme,
    measure_only: bool,
    cx: &App,
) -> (f32, f32, AnyElement) {
    let status = peek_picture_status(host, target, cx);
    let (w, h) = layout::picture_box_sized(
        status.ready_size(),
        sizing,
        max_width,
        max_height,
        inline,
        host.zoom_scale(),
    );
    let image = match status {
        PictureStatus::Ready(decoded) => {
            if measure_only {
                div().w(px(w)).h(px(h)).into_any_element()
            } else {
                render_ready_image(id_seed, decoded.image, w, h)
            }
        }
        PictureStatus::Loading | PictureStatus::Failed => render_embedded_picture_sized(
            host,
            id_seed,
            target,
            alt,
            w,
            h,
            theme,
            measure_only,
            cx,
        ),
    };
    (w, h, image)
}

/// 在已排版行容器末尾追加匹配的块级或行内图片装饰。
#[allow(clippy::too_many_arguments)]
/// 折叠时预览归属语法起点，展开时归属语法末尾，跨分片只渲染一次。
pub(super) fn preview_belongs_to_span(
    picture: &Range<usize>,
    span: &Range<usize>,
    revealed: bool,
) -> bool {
    if revealed {
        span.start < picture.end && picture.end <= span.end
    } else {
        span.contains(&picture.start)
    }
}

/// 单独渲染块级图片的居中预览行（与上方可动画裁切的源码区解耦，不再随展开态跨分片搬迁）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_block_picture_preview<H: PictureHost>(
    host: &H,
    picture: &pumice_core::Picture,
    width: Pixels,
    theme: Theme,
    entity: &Entity<H>,
    measure_only: bool,
    cx: &App,
) -> AnyElement {
    let start = picture.range.start;
    let (w, h, image) = render_embedded_picture(
        host,
        start,
        &picture.target,
        &picture.alt,
        picture.sizing,
        f32::from(width),
        layout::PICTURE_BLOCK_MAX_H,
        false,
        theme,
        measure_only,
        cx,
    );
    if !measure_only {
        host.record_picture_box(start, w, h);
    }
    let owner = entity.clone();
    let owner_right = entity.clone();
    let alt = picture.alt_range(&host.slice_doc(picture.range.clone()));

    // 不在外层包裹 `.rounded().overflow_hidden()`：GPUI 0.2.2 的 `overflow_mask` 为未取整矩形且忽略圆角，
    // 会与 `paint_image` 的 `floor/ceil` 像素对齐冲突，在非整数 DPI 或垂直偏移下裁掉图片边缘 1px 描边。
    let frame = div()
        .id(("picture", start))
        .relative()
        .w(px(w))
        .h(px(h))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            cx.stop_propagation();
            let pos = event.position;
            owner_right.update(cx, |this, cx| {
                this.open_picture_context_menu(start, pos, window, cx);
            });
        })
        .on_click(move |_, window, cx| {
            let alt_range = alt.clone();
            owner.update(cx, |this, cx| {
                this.select_picture(start, alt_range, window, cx);
            });
        })
        .child(image);

    div()
        .relative()
        .w_full()
        .flex()
        .justify_center()
        .child(frame.when(!measure_only, |el| {
            el.child(picture_preview_measurement(entity, start, true))
        }))
        .into_any_element()
}

/// 在绘制框内部测量，避免用整行坐标误判预览左右的正文。
fn picture_preview_measurement<H: PictureHost>(
    entity: &Entity<H>,
    start: usize,
    dismiss_in_margin: bool,
) -> impl IntoElement {
    let owner = entity.clone();
    canvas(
        move |frame, _, cx| {
            owner.read(cx).record_picture_preview_bounds(
                start,
                PicturePreviewBounds {
                    frame,
                    dismiss_in_margin,
                },
            );
        },
        |_, (), _, _| (),
    )
    .absolute()
    .inset_0()
}

pub fn append_picture_decorations<H: PictureHost>(
    host: &H,
    mut line: Div,
    span: Range<usize>,
    revealed: &[Range<usize>],
    width: Pixels,
    theme: Theme,
    syntax: &Markdown,
    entity: &Entity<H>,
    inline_flow: bool,
    measure_only: bool,
    cx: &App,
) -> Div {
    for picture in syntax.pictures_in(span.clone()) {
        if peek_picture_status(host, &picture.target, cx).is_source_only() {
            continue;
        }
        if !preview_belongs_to_span(&picture.range, &span, revealed.contains(&picture.range)) {
            continue;
        }
        let start = picture.range.start;
        let (w, h, image) = render_embedded_picture(
            host,
            start,
            &picture.target,
            &picture.alt,
            picture.sizing,
            f32::from(width),
            layout::PICTURE_BLOCK_MAX_H,
            !picture.block,
            theme,
            measure_only,
            cx,
        );
        if !measure_only {
            host.record_picture_box(picture.range.start, w, h);
        }
        let owner = entity.clone();
        let owner_right = entity.clone();
        let alt = picture.alt_range(&host.slice_doc(picture.range.clone()));

        // 同上：避免外层未取整 `overflow_hidden` 裁剪 `paint_image` 边缘 1px 描边。
        let frame = div()
            .id(("picture", start))
            .relative()
            .w(px(w))
            .h(px(h))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let pos = event.position;
                owner_right.update(cx, |this, cx| {
                    this.open_picture_context_menu(start, pos, window, cx);
                });
            })
            .on_click(move |_, window, cx| {
                let alt_range = alt.clone();
                owner.update(cx, |this, cx| {
                    this.select_picture(start, alt_range, window, cx);
                });
            });

        let frame = frame
            .child(image)
            .when(!measure_only, |el| {
                el.child(picture_preview_measurement(entity, start, false))
            })
            .into_any_element();
        line = line.child(if picture.block {
            div().w_full().flex().justify_center().child(frame)
        } else if inline_flow {
            div().flex_shrink_0().py(px(2.)).child(frame)
        } else {
            div()
                .w_full()
                .flex()
                .justify_start()
                .py(px(2.))
                .child(frame)
        });
    }
    line
}

pub(super) fn data_uri_resource(mime: &str, bytes: &[u8]) -> Resource {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    mime.hash(&mut hasher);
    bytes.hash(&mut hasher);
    Resource::Embedded(format!("data-uri:{:016x}", hasher.finish()).into())
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, DevicePixels, ObjectFit, point, px, size};
    use pumice_core::{Document, Markdown, ROW_CHUNK_BYTES, Rows};

    use super::{
        PicturePreviewBounds, compute_contained_paint_bounds, preview_belongs_to_span,
    };

    #[test]
    fn drag_over_preview_uses_far_source_boundary_in_both_directions() {
        let preview = PicturePreviewBounds {
            frame: Bounds::new(point(px(100.), px(20.)), size(px(40.), px(40.))),
            dismiss_in_margin: true,
        };
        let picture = 10..35;
        let inside = point(px(110.), px(30.));
        let margin = point(px(90.), px(30.));
        for anchor in [2, 10, 20] {
            assert_eq!(preview.drag_endpoint(inside, anchor, &picture), Some(picture.end));
        }
        for anchor in [35, 40] {
            assert_eq!(preview.drag_endpoint(inside, anchor, &picture), Some(picture.start));
        }
        assert_eq!(preview.drag_endpoint(margin, 2, &picture), None);
    }

    #[test]
    fn picture_preview_has_one_owner_across_row_chunks() {
        let url = "x".repeat(ROW_CHUNK_BYTES + 8);
        let leading_space = "\u{00a0}".repeat(ROW_CHUNK_BYTES / 2 + 1);
        for (source, block, collapsed_row) in [
            (format!("前 ![图](https://example.com/{url}) 后"), false, 0),
            (format!("{leading_space}![图](https://example.com/{url})"), true, 1),
        ] {
            let md = Markdown::parse(&source);
            let picture = &md.pictures[0];
            assert_eq!(picture.block, block);
            let doc = Document::new(&source);
            let rows = Rows::new(&doc);
            for (revealed, expected) in [(false, collapsed_row), (true, rows.count(&doc) - 1)] {
                let owners: Vec<_> = (0..rows.count(&doc))
                    .filter(|&row| {
                        let (_, span) = rows.range(&doc, row);
                        preview_belongs_to_span(&picture.range, &span, revealed)
                    })
                    .collect();
                assert_eq!(owners, [expected]);
            }
        }
    }

    #[test]
    fn extreme_wide_img_with_small_height_stays_strictly_inside_layout_bounds() {
        // 复现回归用例：320×90 SVG 配 width="999999980" height="50"，
        // 确保解析、布局盒与最终绘制区域均严格受限于行盒高度，绝不向下溢出覆盖后文。
        let src = r#"<img src="data:image/svg+xml;utf8,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%22320%22%20height%3D%2290%22%3E%3Crect%20width%3D%22320%22%20height%3D%2290%22%20rx%3D%2299999990%22%20fill%3D%22%23fce8e6%22%20stroke%3D%22%23ea4335%22%20stroke-width%3D%222%22%2F%3E%3Ctext%20x%3D%22999999960%22%20y%3D%2252%22%20font-size%3D%2299999998%22%20text-anchor%3D%22middle%22%20fill%3D%22%23a50e0e%22%20font-family%3D%22sans-serif%22%3Ewidth%20999999980%20height%2050%3C%2Ftext%3E%3C%2Fsvg%3E" alt="含&quot;引号&quot;与属性" width="999999980" height="50" loading="lazy" />"#;
        let md = Markdown::parse(src);
        assert_eq!(md.pictures.len(), 1);
        let pic = &md.pictures[0];
        let Some(pumice_storage::ResolvedPicture::DataUri { mime, bytes }) =
            pumice_storage::resolve_picture_source(None, None, &[], &pic.target)
        else {
            panic!("应成功解析 data:image/svg+xml URI");
        };
        let decoded = super::super::image_decode::decode_picture_bytes_with_limit(
            &bytes,
            Some(&mime),
            pumice_storage::MAX_DATA_URI_RAW_BYTES,
            2.0,
        )
        .expect("应成功光栅化 SVG");
        assert_eq!(decoded.logical_size, (320, 90));

        let (box_w, box_h) = super::super::layout::picture_box_sized(
            Some(decoded.logical_size),
            pic.sizing,
            860.0,
            super::super::layout::PICTURE_BLOCK_MAX_H,
            false,
            1.0,
        );
        assert!(box_w <= 860.0 && box_h <= 50.0, "got ({box_w}, {box_h})");

        let bounds = Bounds::new(point(px(40.), px(120.)), size(px(box_w), px(box_h)));
        let paint = compute_contained_paint_bounds(
            bounds,
            decoded.image.size(0),
            &ObjectFit::Contain,
        );
        assert!(paint.left() >= bounds.left());
        assert!(paint.right() <= bounds.right());
        assert!(paint.top() >= bounds.top());
        assert!(paint.bottom() <= bounds.bottom());
        assert!((f32::from(paint.size.height) - box_h).abs() < 0.05);

        // 反向极端：极窄高盒同样严格约束在容器盒内。
        let tall_bounds = Bounds::new(point(px(0.), px(0.)), size(px(50.), px(360.)));
        let tall_paint = compute_contained_paint_bounds(
            tall_bounds,
            size(DevicePixels(640), DevicePixels(180)),
            &ObjectFit::Contain,
        );
        assert!(tall_paint.left() >= tall_bounds.left());
        assert!(tall_paint.right() <= tall_bounds.right());
        assert!(tall_paint.top() >= tall_bounds.top());
        assert!(tall_paint.bottom() <= tall_bounds.bottom());
    }
}

fn ensure_cached_image(
    cache: &Entity<EditorImageCache>,
    resource: &Resource,
    window: &mut Window,
    cx: &mut App,
    fetch: impl FnOnce(&mut Window, &mut App) -> Option<Result<DecodedPicture, ImageCacheError>>,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    let key = resource_hash(resource);
    {
        let reader = cache.read(cx);
        if let Some(CacheEntry::Loaded {
            result, last_used, ..
        }) = reader.items.get(&key)
        {
            last_used.set(reader.next_stamp());
            return Some(result.clone().map(|d| d.image));
        }
    }

    let notify_view = window.current_view();
    if !matches!(
        cache.read(cx).items.get(&key),
        Some(CacheEntry::Loading { .. })
    ) {
        cache.update(cx, |this, _| {
            this.mark_loading(key);
        });
    }

    if let Some(res) = fetch(window, cx) {
        cache.update(cx, |this, cx| {
            this.insert_loaded(key, res.clone(), window, cx);
        });
        window.on_next_frame(move |_, cx| {
            cx.notify(notify_view);
        });
        return Some(res.map(|d| d.image));
    }
    None
}

#[allow(dead_code)]
fn _use_theme_ext(_cx: &App) -> Theme {
    *_cx.theme()
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}

#[allow(dead_code)]
fn _use_sizing(_: PictureSizing) {}
