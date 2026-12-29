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
use pumice_storage::{ResolvedPicture, image_size_of};

use super::{layout, lightbox::Lightbox, reveal::PictureEdit};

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

/// 编辑器内图片选中、尺寸探测、真实绘制框、解码缓存与灯箱的统一运行态容器。
pub(super) struct PictureRuntimeState {
    pub(super) selected: Option<PictureEdit>,
    /// 用户通过 `Esc` 或点击左右留白显式收起的图片起点（在下次点击该图或移动光标/编辑时清除）。
    pub(super) dismissed: Option<usize>,
    pub(super) sizes: RefCell<HashMap<PathBuf, Option<(u32, u32)>>>,
    pub(super) data_uris: RefCell<HashMap<u64, Option<CachedDataUri>>>,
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
}

impl PictureRuntimeState {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            selected: None,
            dismissed: None,
            sizes: RefCell::new(HashMap::new()),
            data_uris: RefCell::new(HashMap::new()),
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
        }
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
        self.data_uris.borrow_mut().clear();
        self.probing.borrow_mut().clear();
        self.boxes.borrow_mut().clear();
        self.preview_bounds.borrow_mut().clear();
    }

    /// 切换/重载文档时清空全部文档级图片选中、探测与解码缓存（调用方需先关闭灯箱）。
    pub(super) fn reset_for_document(&mut self, window: &mut Window, cx: &mut App) {
        self.selected = None;
        self.dismissed = None;
        self.sizes.borrow_mut().clear();
        self.data_uris.borrow_mut().clear();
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
    assets::{insert_transient_asset, remove_transient_asset},
    icons,
    theme::{ActiveTheme, Theme},
};

/// GPUI `ImageAssetLoader` 对 SVG 默认使用的 2 倍光栅化采样系数。
const SVG_SCALE_FACTOR: f32 = 2.0;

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

/// 图片解码缓存的像素字节上限（约 192 MiB）与条目数上限，超出后按 LRU 释放旧图纹理。
const MAX_IMAGE_CACHE_BYTES: usize = 192 * 1024 * 1024;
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

#[derive(Clone, Hash)]
struct BytesDecodeSource {
    mime: Option<String>,
    bytes: Arc<Vec<u8>>,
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
        decode_picture_bytes(source.bytes, source.mime, cx)
    }
}

#[derive(Clone)]
enum LocalPictureAsset {}

impl Asset for LocalPictureAsset {
    type Source = Arc<Path>;
    type Output = Result<DecodedPicture, ImageCacheError>;

    fn load(
        path: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let is_svg = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
        // 文件头探测迁移到后台线程并与解码并发执行，避免在 UI 线程触发同步磁盘 I/O。
        let probe_task = (!is_svg).then(|| {
            let probe_path = path.clone();
            cx.background_executor()
                .spawn(async move { pumice_storage::image_size(probe_path.as_ref()) })
        });
        let fut = ImageAssetLoader::load(Resource::Path(path), cx);
        async move {
            let image = fut.await?;
            let probed = match probe_task {
                Some(task) => task.await,
                None => None,
            };
            let logical_size = probed.unwrap_or_else(|| {
                let sz = image.size(0);
                let (w, h) = (sz.width.0.max(1) as f32, sz.height.0.max(1) as f32);
                if is_svg {
                    (
                        ((w / SVG_SCALE_FACTOR).round() as u32).max(1),
                        ((h / SVG_SCALE_FACTOR).round() as u32).max(1),
                    )
                } else {
                    (w as u32, h as u32)
                }
            });
            Ok(DecodedPicture {
                image,
                logical_size,
            })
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
            Ok(Arc::new(bytes))
        }
    }
}

fn sniff_image_format(bytes: &[u8], mime: Option<&str>) -> Option<ImageFormat> {
    if let Some(m) = mime {
        let normalized = m.trim().to_ascii_lowercase();
        if let Some(fmt) = ImageFormat::from_mime_type(&normalized) {
            return Some(fmt);
        }
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some(ImageFormat::Png);
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::Webp);
    }
    if bytes.starts_with(b"BM") {
        return Some(ImageFormat::Bmp);
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Some(ImageFormat::Tiff);
    }
    let head = bytes.trim_ascii_start();
    if head.starts_with(b"<svg") || head.starts_with(b"<?xml") {
        return Some(ImageFormat::Svg);
    }
    None
}

fn decode_picture_bytes(
    bytes: Arc<Vec<u8>>,
    mime: Option<String>,
    cx: &mut App,
) -> impl Future<Output = Result<DecodedPicture, ImageCacheError>> + Send + 'static {
    let format = sniff_image_format(&bytes, mime.as_deref());
    if format == Some(ImageFormat::Svg) {
        let key = insert_transient_asset((*bytes).clone());
        let fut = ImageAssetLoader::load(Resource::Embedded(key.clone().into()), cx);
        return Box::pin(async move {
            let res = fut.await;
            remove_transient_asset(&key);
            let image = res?;
            let sz = image.size(0);
            let logical_w = ((sz.width.0 as f32 / SVG_SCALE_FACTOR).round() as u32).max(1);
            let logical_h = ((sz.height.0 as f32 / SVG_SCALE_FACTOR).round() as u32).max(1);
            Ok(DecodedPicture {
                image,
                logical_size: (logical_w, logical_h),
            })
        })
            as std::pin::Pin<
                Box<dyn Future<Output = Result<DecodedPicture, ImageCacheError>> + Send>,
            >;
    }

    let svg_renderer = cx.svg_renderer();
    Box::pin(async move {
        let format = format.ok_or_else(|| ImageCacheError::Asset("无法识别的图片格式".into()))?;
        let probed = image_size_of(&bytes);
        let image = gpui::Image::from_bytes(format, (*bytes).clone()).to_image_data(svg_renderer)?;
        let logical_size = probed.unwrap_or_else(|| {
            let sz = image.size(0);
            (sz.width.0.max(1) as u32, sz.height.0.max(1) as u32)
        });
        Ok(DecodedPicture {
            image,
            logical_size,
        })
    })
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
        match &self.source {
            LoaderSource::Resolved(ResolvedPicture::Local(path)) => {
                let path_arc: Arc<Path> = Arc::from(path.as_path());
                let resource = Resource::Path(path_arc.clone());
                let _ = ensure_cached_image(cache, &resource, window, cx, |window, cx| {
                    window.use_asset::<AssetLogger<LocalPictureAsset>>(&path_arc, cx)
                });
            }
            LoaderSource::Resolved(ResolvedPicture::Remote(uri)) => {
                let uri_shared = SharedUri::from(uri.clone());
                let resource = Resource::Uri(uri_shared.clone());
                let _ = ensure_cached_image(cache, &resource, window, cx, |window, cx| {
                    match window.use_asset::<AssetLogger<RemoteFetchAsset>>(&uri_shared, cx)? {
                        Ok(bytes) => {
                            let decode_key = BytesDecodeSource { mime: None, bytes };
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
                };
                let _ = ensure_cached_image(cache, &resource, window, cx, |window, cx| {
                    window.use_asset::<AssetLogger<BytesDecodeAsset>>(&key, cx)
                });
            }
            LoaderSource::CachedData(cached) => {
                let key = BytesDecodeSource {
                    mime: Some(cached.mime.clone()),
                    bytes: cached.bytes.clone(),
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

fn render_ready_image(id_seed: usize, image: Arc<RenderImage>, w: f32, h: f32) -> AnyElement {
    img(ImageSource::Render(image))
        .id(("pic-img", id_seed))
        .w(px(w))
        .h(px(h))
        .object_fit(ObjectFit::Contain)
        .into_any_element()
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
        layout::PICTURE_MAX_H,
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
            layout::PICTURE_MAX_H,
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
    use gpui::{Bounds, point, px, size};
    use pumice_core::{Document, Markdown, ROW_CHUNK_BYTES, Rows};

    use super::{PicturePreviewBounds, preview_belongs_to_span};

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
