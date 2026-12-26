//! 块级公式与 Mermaid 渲染结果的编辑区灯箱预览：矢量直绘、光栅按需局部重光栅化与惯性平移缩放。

use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use merman::DrawList;
use pumice_core::Alignment;

use super::{
    EditorView,
    diagram_render::{DiagramGraphic, DiagramKey, DiagramRenderer},
    diagram_vector,
    math_render::{self, FormulaImage, MathRenderer},
    svg_raster::{self, FontState, RasterizedRegion},
};
use crate::ui::{
    Field, IconButton, IconButtonSize,
    actions::{Dismiss, LightboxClose, LightboxFit, LightboxZoomIn, LightboxZoomOut},
    anim, attach_anchored_tooltip, bind_submit_cancel, icons,
    theme::{ActiveTheme, fade, metrics},
};

const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 16.0;
const FIT_PADDING: f32 = 48.0;
const MAX_OFFSET_OUT: f32 = 0.8;
const ZOOM_EASE: Duration = Duration::from_millis(160);
const WHEEL_FACTOR: f32 = 1.15;
/// 与编辑器平滑滚动一致：32px 计为一行滚轮增量。
const WHEEL_PIXELS_PER_LINE: f32 = 32.0;
const BUTTON_ZOOM_FACTOR: f32 = 1.15;
const SHARP_DELAY: Duration = Duration::from_millis(120);
const TILE_PADDING_FRACTION: f32 = 0.04;
const INERTIA_TAU: f32 = 0.06;
const INERTIA_STOP_SPEED: f32 = 20.0;
const MAX_INERTIA_SPEED: f32 = 6000.0;
const MIN_FLING_SPEED: f32 = 80.0;
const VELOCITY_WINDOW: Duration = Duration::from_millis(80);
const DOUBLE_CLICK_EPSILON: f32 = 0.02;
const DRAG_THRESHOLD: f32 = 3.0;
const VECTOR_ZOOM_STEPS_PER_OCTAVE: f32 = 24.0;

/// 灯箱内容快照：仅持有 `Arc` 引用计数，不复制位图或矢量数据。
#[derive(Clone)]
pub(super) enum LightboxContent {
    /// 原生矢量 Mermaid 图。
    Vector(Arc<DrawList>),
    /// 公式或无法走 DrawList 的 Mermaid 光栅图，保留 SVG 供高倍率重光栅化。
    Raster {
        image: Arc<RenderImage>,
        svg: Arc<str>,
        logical_w: f32,
        logical_h: f32,
        base_scale: f32,
    },
}

impl LightboxContent {
    fn logical_size(&self) -> Size<f32> {
        match self {
            Self::Vector(list) => Size {
                width: list.viewport().width.max(1.0) as f32,
                height: list.viewport().height.max(1.0) as f32,
            },
            Self::Raster {
                logical_w,
                logical_h,
                ..
            } => Size {
                width: (*logical_w).max(1.0),
                height: (*logical_h).max(1.0),
            },
        }
    }

    fn from_formula(image: FormulaImage) -> Self {
        let body_w = f32::from(image.width).max(1.0);
        let body_a = f32::from(image.ascent).max(0.0);
        let body_d = f32::from(image.descent).max(0.0);
        let body_h = (body_a + body_d).max(1.0);
        let Some(tag) = image.tag_image else {
            return Self::Raster {
                image: image.image,
                svg: image.svg,
                logical_w: body_w,
                logical_h: body_h,
                base_scale: image.raster_scale,
            };
        };

        let gap = 24.0_f32;
        let tag_w = f32::from(tag.width).max(1.0);
        let tag_a = f32::from(tag.ascent).max(0.0);
        let tag_d = f32::from(tag.descent).max(0.0);
        let tag_h = (tag_a + tag_d).max(1.0);
        let max_a = body_a.max(tag_a);
        let max_d = body_d.max(tag_d);
        let total_w = body_w + gap + tag_w;
        let total_h = (max_a + max_d).max(1.0);
        let body_y = max_a - body_a;
        let tag_y = max_a - tag_a;

        // 拼接主公式与编号为单一组合 SVG（前缀隔离编号 defs ID，避免重名冲突）。
        let body_nested = rewrite_svg_root_box(&image.svg, 0.0, body_y, body_w, body_h);
        let tag_prefixed = tag
            .svg
            .replace("id=\"MJX-", "id=\"TAG-MJX-")
            .replace("href=\"#MJX-", "href=\"#TAG-MJX-");
        let tag_nested = rewrite_svg_root_box(&tag_prefixed, body_w + gap, tag_y, tag_w, tag_h);
        let combined_svg: Arc<str> = Arc::from(format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{total_w}\" height=\"{total_h}\" viewBox=\"0 0 {total_w} {total_h}\">{body_nested}{tag_nested}</svg>"
        ));

        let scale = image.raster_scale.min(tag.raster_scale).max(1.0);
        let combined_image = compose_tagged_render_image(
            &image.image,
            &tag.image,
            body_y,
            tag_y,
            gap,
            scale,
        )
        .unwrap_or(image.image);
        Self::Raster {
            image: combined_image,
            svg: combined_svg,
            logical_w: total_w,
            logical_h: total_h,
            base_scale: scale,
        }
    }

    fn from_graphic(graphic: DiagramGraphic) -> Self {
        match graphic {
            DiagramGraphic::Vector(draw_list) => Self::Vector(draw_list),
            DiagramGraphic::Raster(image) => Self::Raster {
                image: image.image,
                svg: image.svg,
                logical_w: image.width.max(1.0),
                logical_h: image.height.max(1.0),
                base_scale: image.raster_scale,
            },
        }
    }
}

/// 改写内嵌 `<svg>` 根标签的 `x`/`y`/`width`/`height`，保留原 `viewBox` 供组合 SVG 高清重光栅化。
fn rewrite_svg_root_box(svg: &str, x: f32, y: f32, w: f32, h: f32) -> String {
    let Some(start) = svg.find("<svg") else {
        return svg.to_owned();
    };
    let Some(rel_end) = svg[start..].find('>') else {
        return svg.to_owned();
    };
    let end = start + rel_end;
    let open_tag = &svg[start..end];
    let mut kept = String::with_capacity(open_tag.len() + 64);
    kept.push_str("<svg");
    let mut rest = &open_tag[4..];
    while !rest.is_empty() {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            break;
        }
        let Some(eq) = trimmed.find('=') else {
            break;
        };
        let name = trimmed[..eq].trim();
        let after_eq = trimmed[eq + 1..].trim_start();
        let Some(quote) = after_eq.as_bytes().first().copied().filter(|b| matches!(b, b'"' | b'\'')) else {
            break;
        };
        let val_start = 1;
        let Some(val_end_rel) = after_eq[val_start..].find(quote as char) else {
            break;
        };
        let attr_end = val_start + val_end_rel + 1;
        if !matches!(name, "x" | "y" | "width" | "height") {
            kept.push(' ');
            kept.push_str(name);
            kept.push('=');
            kept.push_str(&after_eq[..attr_end]);
        }
        rest = &after_eq[attr_end..];
    }
    kept.push_str(&format!(" x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\""));
    let mut out = String::with_capacity(svg.len() + 64);
    out.push_str(&svg[..start]);
    out.push_str(&kept);
    out.push_str(&svg[end..]);
    out
}

/// 将已光栅化的主公式与编号位图横向合成为一张灯箱初帧图像（均已为 BGRA 字节排布）。
fn compose_tagged_render_image(
    body: &RenderImage,
    tag: &RenderImage,
    body_y: f32,
    tag_y: f32,
    gap: f32,
    scale: f32,
) -> Option<Arc<RenderImage>> {
    let body_bytes = body.as_bytes(0)?;
    let tag_bytes = tag.as_bytes(0)?;
    let bw = u32::try_from(body.size(0).width.0).ok()?;
    let bh = u32::try_from(body.size(0).height.0).ok()?;
    let tw = u32::try_from(tag.size(0).width.0).ok()?;
    let th = u32::try_from(tag.size(0).height.0).ok()?;
    if bw == 0 || bh == 0 || tw == 0 || th == 0 {
        return None;
    }
    let gap_px = (gap * scale).round().max(1.0) as u32;
    let body_dy = (body_y * scale).round().max(0.0) as u32;
    let tag_dy = (tag_y * scale).round().max(0.0) as u32;
    let out_w = bw.checked_add(gap_px)?.checked_add(tw)?;
    let out_h = body_dy.checked_add(bh)?.max(tag_dy.checked_add(th)?).max(1);
    if u64::from(out_w) * u64::from(out_h) > 16_000_000 {
        return None;
    }
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    let blit = |dst: &mut [u8], src: &[u8], sw: u32, sh: u32, dx: u32, dy: u32| {
        let row_bytes = (sw as usize) * 4;
        for row in 0..sh {
            let src_off = (row as usize) * row_bytes;
            let dst_off = (((dy + row) as usize) * (out_w as usize) + (dx as usize)) * 4;
            if src_off + row_bytes <= src.len() && dst_off + row_bytes <= dst.len() {
                dst[dst_off..dst_off + row_bytes]
                    .copy_from_slice(&src[src_off..src_off + row_bytes]);
            }
        }
    };
    blit(&mut out, body_bytes, bw, bh, 0, body_dy);
    blit(&mut out, tag_bytes, tw, th, bw + gap_px, tag_dy);
    let rgba = image::RgbaImage::from_raw(out_w, out_h, out)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
}

/// 灯箱内容来源键，用于切换明暗主题时从对应渲染器重新取图。
#[derive(Clone)]
enum LightboxSource {
    Math(math_render::Key),
    Diagram(DiagramKey),
}

/// 计算适应窗口倍率：在内容四周保留 `padding` 后等比缩放，且不超过 100%。
pub(super) fn fit_zoom(content: Size<f32>, viewport: Size<f32>, padding: f32) -> f32 {
    let content_w = content.width.max(1e-3);
    let content_h = content.height.max(1e-3);
    let avail_w = (viewport.width - padding * 2.0).max(1.0);
    let avail_h = (viewport.height - padding * 2.0).max(1.0);
    let fit = (avail_w / content_w).min(avail_h / content_h).min(1.0);
    fit.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// 保持 `anchor` 指向的同一逻辑点不变时的偏移量：`offset' = anchor - (anchor - offset) * (new / old)`。
pub(super) fn zoom_at(
    anchor: Point<f32>,
    old_zoom: f32,
    new_zoom: f32,
    offset: Point<f32>,
) -> Point<f32> {
    if old_zoom.abs() <= f32::EPSILON {
        return offset;
    }
    let ratio = new_zoom / old_zoom;
    Point {
        x: anchor.x - (anchor.x - offset.x) * ratio,
        y: anchor.y - (anchor.y - offset.y) * ratio,
    }
}

/// 限制平移偏移，保证内容最多只有 `max_out`（默认 80%）移出视口。
pub(super) fn clamp_offset(
    offset: Point<f32>,
    content_scaled: Size<f32>,
    viewport: Size<f32>,
    max_out: f32,
) -> Point<f32> {
    let keep = (1.0 - max_out).clamp(0.01, 1.0);
    let margin_x = content_scaled.width.max(0.0) * keep;
    let margin_y = content_scaled.height.max(0.0) * keep;
    let min_x = margin_x - content_scaled.width;
    let max_x = viewport.width - margin_x;
    let min_y = margin_y - content_scaled.height;
    let max_y = viewport.height - margin_y;
    let clamp_axis = |value: f32, min: f32, max: f32| {
        if !value.is_finite() {
            (min + max) * 0.5
        } else if min <= max {
            value.clamp(min, max)
        } else {
            (min + max) * 0.5
        }
    };
    Point {
        x: clamp_axis(offset.x, min_x, max_x),
        y: clamp_axis(offset.y, min_y, max_y),
    }
}

/// 计算视口与图形的交集在逻辑坐标中的可见区域；完全不相交时返回 `None`。
pub(super) fn visible_region(
    offset: Point<f32>,
    zoom: f32,
    content: Size<f32>,
    viewport: Size<f32>,
) -> Option<Bounds<f32>> {
    if !zoom.is_finite() || zoom <= 0.0 || content.width <= 0.0 || content.height <= 0.0 {
        return None;
    }
    let scaled_w = content.width * zoom;
    let scaled_h = content.height * zoom;
    let left = offset.x.max(0.0);
    let top = offset.y.max(0.0);
    let right = (offset.x + scaled_w).min(viewport.width);
    let bottom = (offset.y + scaled_h).min(viewport.height);
    if right - left <= 0.0 || bottom - top <= 0.0 {
        return None;
    }
    Some(Bounds::new(
        point((left - offset.x) / zoom, (top - offset.y) / zoom),
        size((right - left) / zoom, (bottom - top) / zoom),
    ))
}

/// 惯性平移单步积分：指数摩擦衰减（时间常数约 60ms，约 300ms 内衰减至停止阈值）。
pub(super) fn inertia_step(velocity: Point<f32>, dt: f32) -> (Point<f32>, Point<f32>) {
    if !dt.is_finite() || dt <= 0.0 {
        return (
            Point { x: 0.0, y: 0.0 },
            velocity,
        );
    }
    let dt = dt.min(0.05);
    let decay = (-dt / INERTIA_TAU).exp();
    let travel = INERTIA_TAU * (1.0 - decay);
    let delta = Point {
        x: velocity.x * travel,
        y: velocity.y * travel,
    };
    let mut next_velocity = Point {
        x: velocity.x * decay,
        y: velocity.y * decay,
    };
    if next_velocity.x.hypot(next_velocity.y) < INERTIA_STOP_SPEED {
        next_velocity = Point { x: 0.0, y: 0.0 };
    }
    (delta, next_velocity)
}

fn centered_offset(content: Size<f32>, viewport: Size<f32>, zoom: f32) -> Point<f32> {
    Point {
        x: (viewport.width - content.width * zoom) * 0.5,
        y: (viewport.height - content.height * zoom) * 0.5,
    }
}

fn scaled_size(content: Size<f32>, zoom: f32) -> Size<f32> {
    Size {
        width: content.width * zoom,
        height: content.height * zoom,
    }
}

/// 矢量动画期间把缩放量化到 24 档/倍频程，避免字形图集随连续字号反复写入。
fn quantize_vector_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() || zoom <= 0.0 {
        return 1.0;
    }
    let step = (zoom.log2() * VECTOR_ZOOM_STEPS_PER_OCTAVE).round()
        / VECTOR_ZOOM_STEPS_PER_OCTAVE;
    2.0_f32.powf(step).clamp(MIN_ZOOM, MAX_ZOOM)
}

/// 过滤倍率输入：仅保留 ASCII 数字且最多 4 位。
fn sanitize_zoom_input(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_digit())
        .take(4)
        .collect()
}

/// 解析整数百分比文本：空串或含非数字返回 `None`，否则钳制到 10%–1600% 并换算为倍率。
fn parse_zoom_percent(text: &str) -> Option<f32> {
    if text.is_empty() || !text.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let pct = text.parse::<u32>().ok()?;
    Some(pct.clamp(10, 1600) as f32 / 100.0)
}

/// 按目标倍率判断缩小/放大按钮是否禁用（缩小, 放大）。
fn zoom_disabled(target_zoom: f32) -> (bool, bool) {
    (
        target_zoom <= MIN_ZOOM + 1e-4,
        target_zoom >= MAX_ZOOM - 1e-4,
    )
}

/// 倍率对应的整数百分比文本（不含 `%`）。
fn zoom_target_text(zoom: f32) -> String {
    format!("{}", (zoom * 100.0).round() as i32)
}

/// 居中动画模式下某一时刻的偏移插值：起点偏移平滑过渡到 `zoom` 对应的居中偏移。
fn centered_anim_offset(
    from_offset: Point<f32>,
    content: Size<f32>,
    viewport: Size<f32>,
    zoom: f32,
    eased: f32,
) -> Point<f32> {
    let target = centered_offset(content, viewport, zoom);
    Point {
        x: anim::lerp(from_offset.x, target.x, eased),
        y: anim::lerp(from_offset.y, target.y, eased),
    }
}

/// 计算缩放动画一帧的倍率与偏移：锚点模式保持指针下逻辑点不动，居中模式倍率与偏移同步插值。
fn zoom_anim_step(
    anim_state: &ZoomAnim,
    prev_zoom: f32,
    prev_offset: Point<f32>,
    content: Size<f32>,
    viewport: Size<f32>,
    eased: f32,
) -> (f32, Point<f32>) {
    let next_zoom = anim::lerp(anim_state.from, anim_state.to, eased);
    let raw_offset = match anim_state.anchor {
        Some(anchor) => zoom_at(anchor, prev_zoom, next_zoom, prev_offset),
        None => centered_anim_offset(
            anim_state.from_offset,
            content,
            viewport,
            next_zoom,
            eased,
        ),
    };
    let clamped = clamp_offset(
        raw_offset,
        scaled_size(content, next_zoom),
        viewport,
        MAX_OFFSET_OUT,
    );
    (next_zoom, clamped)
}

fn bounds_contains(outer: Bounds<f32>, inner: Bounds<f32>) -> bool {
    outer.origin.x <= inner.origin.x + 0.01
        && outer.origin.y <= inner.origin.y + 0.01
        && outer.origin.x + outer.size.width >= inner.origin.x + inner.size.width - 0.01
        && outer.origin.y + outer.size.height >= inner.origin.y + inner.size.height - 0.01
}

#[derive(Clone)]
struct ZoomAnim {
    started: Instant,
    from: f32,
    to: f32,
    /// 动画起点偏移，供居中模式平滑平移。
    from_offset: Point<f32>,
    /// `Some` 表示以该视口局部坐标点为锚点；`None` 表示目标始终居中。
    anchor: Option<Point<f32>>,
}

struct DragState {
    start_pointer: Point<f32>,
    start_offset: Point<f32>,
    samples: VecDeque<(Instant, Point<f32>)>,
    moved: bool,
    pressed_on_content: bool,
    /// 提交输入启动的动画需保留到真正越过拖动阈值时才停止。
    defer_motion_stop: bool,
}

/// 内联倍率编辑态：持有输入框与过滤/失焦订阅，退出编辑时一并释放。
struct ZoomEdit {
    field: Entity<Field>,
    _filter_sub: Subscription,
    _blur_sub: Subscription,
}

struct InertiaState {
    velocity: Point<f32>,
    last: Instant,
}

struct Tile {
    image: Arc<RenderImage>,
    region_logical: Bounds<f32>,
    scale: f32,
    #[allow(dead_code)]
    generation: u64,
}

struct TilePaint {
    image: Arc<RenderImage>,
    region_logical: Bounds<f32>,
}

enum TileOutcome {
    ParseFailed,
    Rendered {
        tree: Option<Arc<resvg::usvg::Tree>>,
        region: Bounds<f32>,
        raster: Result<RasterizedRegion, String>,
    },
}

fn release_velocity(samples: &VecDeque<(Instant, Point<f32>)>, now: Instant) -> Point<f32> {
    let zero = Point { x: 0.0, y: 0.0 };
    let Some(&(last_time, last_pos)) = samples.back() else {
        return zero;
    };
    if now.saturating_duration_since(last_time) > VELOCITY_WINDOW {
        return zero;
    }
    let Some(&(first_time, first_pos)) = samples
        .iter()
        .find(|(time, _)| now.saturating_duration_since(*time) <= VELOCITY_WINDOW)
    else {
        return zero;
    };
    let dt = last_time.saturating_duration_since(first_time).as_secs_f32();
    if dt < 0.008 {
        return zero;
    }
    let mut velocity = Point {
        x: (last_pos.x - first_pos.x) / dt,
        y: (last_pos.y - first_pos.y) / dt,
    };
    let speed = velocity.x.hypot(velocity.y);
    if speed > MAX_INERTIA_SPEED {
        let scale = MAX_INERTIA_SPEED / speed;
        velocity.x *= scale;
        velocity.y *= scale;
    }
    velocity
}

/// 编辑区灯箱预览实体，独立持有焦点、内容快照、变换状态与高清贴片。
pub(super) struct Lightbox {
    content: LightboxContent,
    source: LightboxSource,
    math_renderer: Rc<MathRenderer>,
    diagram_renderer: Rc<DiagramRenderer>,
    editor: WeakEntity<EditorView>,
    editor_focus: FocusHandle,
    focus: FocusHandle,
    dark: bool,
    awaiting_theme: bool,
    viewport_cell: Rc<RefCell<Option<Bounds<Pixels>>>>,
    viewport_bounds: Option<Bounds<Pixels>>,
    viewport: Size<f32>,
    initialized: bool,
    zoom: f32,
    offset: Point<f32>,
    zoom_anim: Option<ZoomAnim>,
    zoom_anim_eased: f32,
    zoom_edit: Option<ZoomEdit>,
    drag: Option<DragState>,
    inertia: Option<InertiaState>,
    settle_seq: u64,
    settle_task: Option<Task<()>>,
    generation: u64,
    generation_shared: Arc<AtomicU64>,
    tile: Option<Tile>,
    tile_task: Option<Task<()>>,
    tree: Option<Arc<resvg::usvg::Tree>>,
    tree_failed: bool,
    pending_drops: Vec<Arc<RenderImage>>,
    scale_factor: f32,
}

impl Lightbox {
    #[allow(clippy::too_many_arguments)]
    fn new(
        content: LightboxContent,
        source: LightboxSource,
        math_renderer: Rc<MathRenderer>,
        diagram_renderer: Rc<DiagramRenderer>,
        editor: WeakEntity<EditorView>,
        editor_focus: FocusHandle,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            content,
            source,
            math_renderer,
            diagram_renderer,
            editor,
            editor_focus,
            focus: cx.focus_handle(),
            dark,
            awaiting_theme: false,
            viewport_cell: Rc::new(RefCell::new(None)),
            viewport_bounds: None,
            viewport: Size {
                width: 0.0,
                height: 0.0,
            },
            initialized: false,
            zoom: 1.0,
            offset: Point { x: 0.0, y: 0.0 },
            zoom_anim: None,
            zoom_anim_eased: 0.0,
            zoom_edit: None,
            drag: None,
            inertia: None,
            settle_seq: 0,
            settle_task: None,
            generation: 0,
            generation_shared: Arc::new(AtomicU64::new(0)),
            tile: None,
            tile_task: None,
            tree: None,
            tree_failed: false,
            pending_drops: Vec::new(),
            scale_factor: 1.0,
        }
    }

    fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.generation_shared
            .store(self.generation, Ordering::Release);
        self.generation
    }

    fn invalidate_settle(&mut self) {
        self.settle_seq = self.settle_seq.wrapping_add(1);
    }

    fn schedule_settle(&mut self, cx: &mut Context<Self>) {
        self.settle_seq = self.settle_seq.wrapping_add(1);
        let seq = self.settle_seq;
        self.settle_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(SHARP_DELAY).await;
            let _ = weak.update(cx, |this, cx| {
                if this.settle_seq == seq {
                    this.maybe_request_tile(cx);
                }
            });
        }));
    }

    fn clamped_offset(&self, offset: Point<f32>, zoom: f32) -> Point<f32> {
        clamp_offset(
            offset,
            scaled_size(self.content.logical_size(), zoom),
            self.viewport,
            MAX_OFFSET_OUT,
        )
    }

    fn zoom_target(&self) -> f32 {
        self.zoom_anim.as_ref().map_or(self.zoom, |anim| anim.to)
    }

    fn local_point(&self, position: Point<Pixels>) -> Point<f32> {
        let (origin_x, origin_y) = self.viewport_bounds.as_ref().map_or((0.0, 0.0), |bounds| {
            (f32::from(bounds.origin.x), f32::from(bounds.origin.y))
        });
        Point {
            x: f32::from(position.x) - origin_x,
            y: f32::from(position.y) - origin_y,
        }
    }

    fn content_hit(&self, local: Point<f32>) -> bool {
        let content = self.content.logical_size();
        let w = content.width * self.zoom;
        let h = content.height * self.zoom;
        local.x >= self.offset.x
            && local.x <= self.offset.x + w
            && local.y >= self.offset.y
            && local.y <= self.offset.y + h
    }

    fn draw_transform(&self) -> (f32, Point<f32>) {
        if matches!(self.content, LightboxContent::Vector(_))
            && let Some(anim) = &self.zoom_anim
        {
            let qz = quantize_vector_zoom(self.zoom);
            let content = self.content.logical_size();
            let raw_offset = match anim.anchor {
                Some(anchor) => zoom_at(anchor, self.zoom, qz, self.offset),
                None => centered_anim_offset(
                    anim.from_offset,
                    content,
                    self.viewport,
                    qz,
                    self.zoom_anim_eased,
                ),
            };
            let clamped = clamp_offset(
                raw_offset,
                scaled_size(content, qz),
                self.viewport,
                MAX_OFFSET_OUT,
            );
            return (qz, clamped);
        }
        (self.zoom, self.offset)
    }

    fn stop_motion(&mut self) {
        self.zoom_anim = None;
        self.inertia = None;
    }

    fn advance(&mut self, now: Instant, cx: &mut Context<Self>) -> bool {
        let mut running = false;
        let mut finished = false;
        if let Some(anim) = self.zoom_anim.clone() {
            let total = ZOOM_EASE.as_secs_f32();
            let progress = (now.saturating_duration_since(anim.started).as_secs_f32() / total)
                .clamp(0.0, 1.0);
            let eased = anim::ease_out(progress);
            self.zoom_anim_eased = eased;
            let content = self.content.logical_size();
            let (next_zoom, next_offset) =
                zoom_anim_step(&anim, self.zoom, self.offset, content, self.viewport, eased);
            self.zoom = next_zoom;
            self.offset = next_offset;
            if progress >= 1.0 {
                self.zoom = anim.to;
                self.offset = self.clamped_offset(self.offset, self.zoom);
                self.zoom_anim = None;
                finished = true;
            } else {
                running = true;
            }
        }
        if let Some(mut inertia) = self.inertia.take() {
            let dt = now.saturating_duration_since(inertia.last).as_secs_f32();
            if dt < 1e-5 {
                self.inertia = Some(inertia);
                running = true;
            } else {
                let (delta, mut next_velocity) = inertia_step(inertia.velocity, dt);
                let raw = Point {
                    x: self.offset.x + delta.x,
                    y: self.offset.y + delta.y,
                };
                let clamped = self.clamped_offset(raw, self.zoom);
                if (clamped.x - raw.x).abs() > 0.01 {
                    next_velocity.x = 0.0;
                }
                if (clamped.y - raw.y).abs() > 0.01 {
                    next_velocity.y = 0.0;
                }
                self.offset = clamped;
                if next_velocity.x.hypot(next_velocity.y) < INERTIA_STOP_SPEED {
                    finished = true;
                } else {
                    inertia.velocity = next_velocity;
                    inertia.last = now;
                    self.inertia = Some(inertia);
                    running = true;
                }
            }
        }
        if finished && !running {
            self.invalidate_settle();
            self.schedule_settle(cx);
        }
        running
    }

    fn sync_viewport(&mut self) {
        let cell = self.viewport_cell.borrow().clone();
        let Some(bounds) = cell else {
            return;
        };
        let new_size = Size {
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
        };
        self.viewport_bounds = Some(bounds);
        if (new_size.width - self.viewport.width).abs() > 0.01
            || (new_size.height - self.viewport.height).abs() > 0.01
        {
            self.viewport = new_size;
            if self.initialized {
                self.offset = self.clamped_offset(self.offset, self.zoom);
            }
        }
    }

    fn initialize(&mut self, cx: &mut Context<Self>) {
        if self.initialized || self.viewport.width <= 0.0 || self.viewport.height <= 0.0 {
            return;
        }
        self.initialized = true;
        let content = self.content.logical_size();
        let zoom = fit_zoom(content, self.viewport, FIT_PADDING);
        self.zoom = zoom;
        self.offset = self.clamped_offset(centered_offset(content, self.viewport, zoom), zoom);
        self.bump_generation();
        self.invalidate_settle();
        self.schedule_settle(cx);
    }

    fn viewport_center(&self) -> Point<f32> {
        Point {
            x: self.viewport.width * 0.5,
            y: self.viewport.height * 0.5,
        }
    }

    fn start_zoom_anim(
        &mut self,
        target: f32,
        anchor: Option<Point<f32>>,
        cx: &mut Context<Self>,
    ) {
        self.inertia = None;
        self.zoom_anim_eased = 0.0;
        self.zoom_anim = Some(ZoomAnim {
            started: Instant::now(),
            from: self.zoom,
            to: target,
            from_offset: self.offset,
            anchor,
        });
        self.bump_generation();
        self.invalidate_settle();
        cx.notify();
    }

    /// 播放缩放/居中动画；返回是否实际启动了动画。
    fn animate_zoom_to(
        &mut self,
        target: f32,
        anchor: Option<Point<f32>>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.initialized {
            return false;
        }
        let target = target.clamp(MIN_ZOOM, MAX_ZOOM);
        let same_zoom = (target - self.zoom_target()).abs() < 1e-4;
        let should_start = match anchor {
            Some(_) => !same_zoom,
            None => {
                let content = self.content.logical_size();
                let centered = clamp_offset(
                    centered_offset(content, self.viewport, target),
                    scaled_size(content, target),
                    self.viewport,
                    MAX_OFFSET_OUT,
                );
                let same_offset = (centered.x - self.offset.x).abs() <= 0.01
                    && (centered.y - self.offset.y).abs() <= 0.01;
                !(same_zoom && same_offset)
            }
        };
        if should_start {
            self.start_zoom_anim(target, anchor, cx);
        }
        self.sync_zoom_edit_target(cx);
        should_start
    }

    fn zoom_step(&mut self, factor: f32, cx: &mut Context<Self>) {
        let anchor = self.viewport_center();
        let target = self.zoom_target() * factor;
        self.animate_zoom_to(target, Some(anchor), cx);
    }

    fn fit_window(&mut self, cx: &mut Context<Self>) {
        let content = self.content.logical_size();
        let target = fit_zoom(content, self.viewport, FIT_PADDING);
        self.animate_zoom_to(target, None, cx);
    }

    fn toggle_zoom_at(&mut self, anchor: Point<f32>, cx: &mut Context<Self>) {
        let fit = fit_zoom(self.content.logical_size(), self.viewport, FIT_PADDING);
        let target = if (self.zoom_target() - fit).abs() < DOUBLE_CLICK_EPSILON {
            1.0
        } else {
            fit
        };
        self.animate_zoom_to(target, Some(anchor), cx);
    }

    fn apply_direct_zoom(&mut self, target: f32, anchor: Point<f32>, cx: &mut Context<Self>) {
        if !self.initialized {
            return;
        }
        self.zoom_anim = None;
        self.inertia = None;
        let target = target.clamp(MIN_ZOOM, MAX_ZOOM);
        let old = self.zoom;
        if (target - old).abs() < 1e-5 {
            self.sync_zoom_edit_target(cx);
            return;
        }
        self.zoom = target;
        self.offset = self.clamped_offset(zoom_at(anchor, old, target, self.offset), target);
        self.bump_generation();
        self.invalidate_settle();
        self.schedule_settle(cx);
        self.sync_zoom_edit_target(cx);
        cx.notify();
    }

    fn begin_zoom_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zoom_edit.is_some() {
            return;
        }
        let theme = *cx.theme();
        let initial = zoom_target_text(self.zoom_target());
        let field = cx.new(|cx| {
            Field::new_mono(&initial, cx).inline_cell(
                px(12.),
                px(22.),
                FontWeight::NORMAL,
                theme.overlay.floating_bar_fg,
                Alignment::Center,
                None,
            )
        });
        let filter_sub = cx.observe(&field, |_this, field, cx| {
            let raw = field.read(cx).text();
            let cleaned = sanitize_zoom_input(&raw);
            if cleaned != raw {
                field.update(cx, |field, cx| field.set(&cleaned, cx));
            }
        });
        let field_focus = field.read(cx).focus().clone();
        let blur_sub = cx.on_blur(&field_focus, window, |this, window, cx| {
            if this.zoom_edit.is_some() {
                this.commit_zoom_edit(false, window, cx);
            }
        });
        field.update(cx, |field, cx| field.select_all(cx));
        self.zoom_edit = Some(ZoomEdit {
            field,
            _filter_sub: filter_sub,
            _blur_sub: blur_sub,
        });
        if let Some(edit) = &self.zoom_edit {
            edit.field.read(cx).focus().focus(window);
        }
        cx.notify();
    }

    /// 提交内联编辑：有效输入以视口中心为锚点动画缩放，空/非法输入恢复原倍率；返回是否启动了动画。
    fn commit_zoom_edit(
        &mut self,
        refocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(edit) = self.zoom_edit.take() else {
            return false;
        };
        let text = edit.field.read(cx).text();
        // 先释放输入框与订阅，避免回焦/失焦触发重入。
        drop(edit);
        let anchor = self.viewport_center();
        let started = match parse_zoom_percent(&text) {
            Some(target) => self.animate_zoom_to(target, Some(anchor), cx),
            None => false,
        };
        if refocus {
            self.focus.focus(window);
        }
        cx.notify();
        started
    }

    /// 取消内联编辑：丢弃未提交输入并把焦点交还灯箱根。
    fn cancel_zoom_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zoom_edit.take().is_none() {
            return;
        }
        self.focus.focus(window);
        cx.notify();
    }

    /// 编辑态下把目标倍率（取整后的整数百分比）同步到输入框，文本未变化时不写入。
    fn sync_zoom_edit_target(&mut self, cx: &mut Context<Self>) {
        let Some(field) = self.zoom_edit.as_ref().map(|edit| edit.field.clone()) else {
            return;
        };
        let text = zoom_target_text(self.zoom_target());
        if field.read(cx).text() != text {
            field.update(cx, |field, cx| field.set(&text, cx));
        }
    }

    fn on_wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        if !self.initialized {
            return;
        }
        let anchor = self.local_point(event.position);
        match event.delta {
            ScrollDelta::Lines(pt) => {
                let dy = pt.y;
                if dy.abs() <= 1e-4 {
                    return;
                }
                let precise = dy.abs() < 0.98 || (dy - dy.round()).abs() > 0.02;
                if precise {
                    self.apply_direct_zoom(self.zoom * WHEEL_FACTOR.powf(dy), anchor, cx);
                } else {
                    let target = self.zoom_target() * WHEEL_FACTOR.powf(dy);
                    self.animate_zoom_to(target, Some(anchor), cx);
                }
            }
            ScrollDelta::Pixels(pt) => {
                let dy = f32::from(pt.y);
                if dy.abs() <= 1e-4 {
                    return;
                }
                let factor = WHEEL_FACTOR.powf(dy / WHEEL_PIXELS_PER_LINE);
                self.apply_direct_zoom(self.zoom * factor, anchor, cx);
            }
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.initialized {
            return;
        }
        let local = self.local_point(event.position);
        let inside = self.content_hit(local);
        let was_editing = self.zoom_edit.is_some();
        let mut defer_motion_stop = false;
        if was_editing {
            // 编辑中点击画布/遮罩：先按 Enter 规则提交，再执行点击原本动作。
            defer_motion_stop = self.commit_zoom_edit(true, window, cx);
            self.focus.focus(window);
        }
        if event.click_count >= 2 {
            if was_editing && inside {
                // 保留提交后的 zoom_target 参与 100% / fit 判定，由切换动画替换当前动画。
                self.toggle_zoom_at(local, cx);
            } else {
                self.stop_motion();
                if inside {
                    self.toggle_zoom_at(local, cx);
                }
            }
            return;
        }
        if !defer_motion_stop {
            self.stop_motion();
        }
        self.bump_generation();
        self.invalidate_settle();
        let now = Instant::now();
        let mut samples = VecDeque::new();
        samples.push_back((now, local));
        self.drag = Some(DragState {
            start_pointer: local,
            start_offset: self.offset,
            samples,
            moved: false,
            pressed_on_content: inside,
            defer_motion_stop,
        });
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        let local = self.local_point(event.position);
        let delta = Point {
            x: local.x - drag.start_pointer.x,
            y: local.y - drag.start_pointer.y,
        };
        if !drag.moved && delta.x.hypot(delta.y) >= DRAG_THRESHOLD {
            drag.moved = true;
            if drag.defer_motion_stop {
                // 真正进入拖动时才停止提交触发的动画，并以当前偏移为新基准避免跳动。
                drag.defer_motion_stop = false;
                self.stop_motion();
                drag.start_offset = self.offset;
                drag.start_pointer = local;
                drag.samples.clear();
            }
        }
        if drag.defer_motion_stop {
            self.drag = Some(drag);
            return;
        }
        let delta = Point {
            x: local.x - drag.start_pointer.x,
            y: local.y - drag.start_pointer.y,
        };
        let raw = Point {
            x: drag.start_offset.x + delta.x,
            y: drag.start_offset.y + delta.y,
        };
        let now = Instant::now();
        drag.samples.push_back((now, local));
        while drag.samples.len() > 1
            && drag
                .samples
                .front()
                .is_some_and(|(time, _)| now.saturating_duration_since(*time) > VELOCITY_WINDOW)
        {
            drag.samples.pop_front();
        }
        let clamped = self.clamped_offset(raw, self.zoom);
        self.offset = clamped;
        self.drag = Some(drag);
        self.bump_generation();
        self.invalidate_settle();
        cx.notify();
    }

    fn end_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if !drag.moved && !drag.pressed_on_content {
            self.close(window, cx);
            return;
        }
        let now = Instant::now();
        let velocity = release_velocity(&drag.samples, now);
        self.bump_generation();
        if drag.moved && velocity.x.hypot(velocity.y) >= MIN_FLING_SPEED {
            self.invalidate_settle();
            self.inertia = Some(InertiaState {
                velocity,
                last: now,
            });
            cx.notify();
            return;
        }
        self.invalidate_settle();
        self.schedule_settle(cx);
        cx.notify();
    }

    fn maybe_request_tile(&mut self, cx: &mut Context<Self>) {
        if !self.initialized {
            return;
        }
        let (svg, logical_w, logical_h, base_scale) = match &self.content {
            LightboxContent::Raster {
                svg,
                logical_w,
                logical_h,
                base_scale,
                ..
            } => (svg.clone(), *logical_w, *logical_h, *base_scale),
            LightboxContent::Vector(_) => return,
        };
        if self.tree_failed || svg.is_empty() {
            return;
        }
        let content = Size {
            width: logical_w.max(1.0),
            height: logical_h.max(1.0),
        };
        let dpi = self.scale_factor.max(1.0);
        let needed_scale = self.zoom * dpi;
        if needed_scale <= base_scale + 0.05 {
            return;
        }
        let Some(visible) = visible_region(self.offset, self.zoom, content, self.viewport) else {
            return;
        };
        let margin_x = visible.size.width * TILE_PADDING_FRACTION;
        let margin_y = visible.size.height * TILE_PADDING_FRACTION;
        let x0 = (visible.origin.x - margin_x).max(0.0);
        let y0 = (visible.origin.y - margin_y).max(0.0);
        let x1 = (visible.origin.x + visible.size.width + margin_x).min(content.width);
        let y1 = (visible.origin.y + visible.size.height + margin_y).min(content.height);
        let region = Bounds::new(
            point(x0, y0),
            size((x1 - x0).max(0.5), (y1 - y0).max(0.5)),
        );
        if let Some(tile) = &self.tile
            && tile.scale + 0.01 >= needed_scale
            && bounds_contains(tile.region_logical, region)
        {
            return;
        }
        let max_pixels = (f64::from(self.viewport.width)
            * f64::from(self.viewport.height)
            * f64::from(dpi)
            * f64::from(dpi)
            * 1.1)
            .max(1.0) as u64;
        let generation = self.bump_generation();
        let shared = self.generation_shared.clone();
        let cached_tree = self.tree.clone();
        let svg_for_job = svg;
        let task = cx.spawn(async move |weak, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if shared.load(Ordering::Acquire) != generation {
                        return None;
                    }
                    let mut new_tree = None;
                    let tree = match cached_tree {
                        Some(tree) => tree,
                        None => {
                            let mut fonts = FontState::new();
                            if svg_for_job.contains("<text") {
                                let _ = fonts.ensure_cjk_font();
                            }
                            match resvg::usvg::Tree::from_str(
                                svg_for_job.as_ref(),
                                &fonts.options,
                            ) {
                                Ok(tree) => {
                                    let tree = Arc::new(tree);
                                    new_tree = Some(tree.clone());
                                    tree
                                }
                                Err(_) => return Some(TileOutcome::ParseFailed),
                            }
                        }
                    };
                    if shared.load(Ordering::Acquire) != generation {
                        return None;
                    }
                    let raster = svg_raster::rasterize_region(
                        &tree,
                        region,
                        content,
                        needed_scale,
                        max_pixels,
                    );
                    if shared.load(Ordering::Acquire) != generation {
                        return None;
                    }
                    Some(TileOutcome::Rendered {
                        tree: new_tree,
                        region,
                        raster,
                    })
                })
                .await;
            let Some(outcome) = outcome else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                if this.generation == generation {
                    this.apply_tile_outcome(generation, outcome, cx);
                }
            });
        });
        self.tile_task = Some(task);
    }

    fn apply_tile_outcome(
        &mut self,
        generation: u64,
        outcome: TileOutcome,
        cx: &mut Context<Self>,
    ) {
        if self.generation != generation {
            return;
        }
        match outcome {
            TileOutcome::ParseFailed => {
                self.tree_failed = true;
            }
            TileOutcome::Rendered { tree, region, raster } => {
                if let Some(tree) = tree {
                    self.tree = Some(tree);
                }
                if let Ok(raster) = raster {
                    if self.generation != generation {
                        return;
                    }
                    let new_tile = Tile {
                        image: raster.image,
                        region_logical: region,
                        scale: raster.scale,
                        generation,
                    };
                    if let Some(old) = self.tile.replace(new_tile) {
                        self.pending_drops.push(old.image);
                    }
                    cx.notify();
                }
            }
        }
    }

    fn try_apply_theme_content(&mut self, cx: &mut Context<Self>) {
        if !self.awaiting_theme {
            return;
        }
        enum Fetched {
            Content(LightboxContent),
            Failed,
            Pending,
        }
        let fetched = match &self.source {
            LightboxSource::Math(key) => {
                if let Some(image) = self.math_renderer.peek_ok(key) {
                    Fetched::Content(LightboxContent::from_formula(image))
                } else {
                    match self.math_renderer.get(key, true, false) {
                        Some(Ok(image)) => Fetched::Content(LightboxContent::from_formula(image)),
                        Some(Err(_)) => Fetched::Failed,
                        None => Fetched::Pending,
                    }
                }
            }
            LightboxSource::Diagram(key) => {
                if let Some(graphic) = self.diagram_renderer.peek_ok(key) {
                    Fetched::Content(LightboxContent::from_graphic(graphic))
                } else {
                    match self.diagram_renderer.get(key, true, false) {
                        Some(Ok(graphic)) => {
                            Fetched::Content(LightboxContent::from_graphic(graphic))
                        }
                        Some(Err(_)) => Fetched::Failed,
                        None => Fetched::Pending,
                    }
                }
            }
        };
        match fetched {
            Fetched::Content(content) => {
                self.awaiting_theme = false;
                self.replace_content(content, cx);
            }
            Fetched::Failed => {
                // 新主题渲染失败时保留旧图，避免灯箱空白。
                self.awaiting_theme = false;
            }
            Fetched::Pending => {}
        }
    }

    fn sync_theme(&mut self, dark: bool, cx: &mut Context<Self>) {
        if self.dark == dark {
            if self.awaiting_theme {
                self.try_apply_theme_content(cx);
            }
            return;
        }
        self.dark = dark;
        self.awaiting_theme = true;
        match &mut self.source {
            LightboxSource::Math(key) => key.dark = dark,
            LightboxSource::Diagram(key) => key.dark = dark,
        }
        self.try_apply_theme_content(cx);
    }

    fn refresh_themed_content(&mut self, cx: &mut Context<Self>) {
        if self.awaiting_theme {
            self.try_apply_theme_content(cx);
        }
    }

    fn replace_content(&mut self, content: LightboxContent, cx: &mut Context<Self>) {
        if let LightboxContent::Raster { image, .. } = &self.content {
            let same = match &content {
                LightboxContent::Raster { image: new, .. } => Arc::ptr_eq(image, new),
                LightboxContent::Vector(_) => false,
            };
            if !same {
                self.pending_drops.push(image.clone());
            }
        }
        if let Some(tile) = self.tile.take() {
            self.pending_drops.push(tile.image);
        }
        self.tree = None;
        self.tree_failed = false;
        self.content = content;
        self.bump_generation();
        self.invalidate_settle();
        self.schedule_settle(cx);
        cx.notify();
    }

    fn take_all_images(&mut self) -> Vec<Arc<RenderImage>> {
        let mut out = Vec::new();
        if let LightboxContent::Raster { image, .. } = &self.content {
            out.push(image.clone());
        }
        if let Some(tile) = self.tile.take() {
            out.push(tile.image);
        }
        out.append(&mut self.pending_drops);
        out
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 关闭时直接丢弃未提交的编辑输入。
        self.zoom_edit = None;
        let drops = self.take_all_images();
        self.generation = self.generation.wrapping_add(1).max(1);
        self.generation_shared
            .store(self.generation, Ordering::Release);
        self.settle_seq = self.settle_seq.wrapping_add(1);
        if let Some(editor) = self.editor.upgrade() {
            let _ = editor.update(cx, |editor, cx| {
                editor.picture.lightbox = None;
                cx.notify();
            });
        }
        for image in drops {
            let _ = window.drop_image(image);
        }
        self.editor_focus.focus(window);
    }
}

fn paint_content(
    content: &LightboxContent,
    zoom: f32,
    offset: Point<f32>,
    tile: Option<&TilePaint>,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let logical = content.logical_size();
    let target = Bounds::new(
        point(
            bounds.left() + px(offset.x),
            bounds.top() + px(offset.y),
        ),
        size(px(logical.width * zoom), px(logical.height * zoom)),
    );
    window.with_content_mask(Some(ContentMask { bounds }), |window| match content {
        LightboxContent::Vector(draw_list) => {
            diagram_vector::paint_draw_list(draw_list, target, window, cx);
        }
        LightboxContent::Raster { image, .. } => {
            let _ = window.paint_image(target, Corners::default(), image.clone(), 0, false);
            if let Some(tile) = tile {
                let tile_rect = Bounds::new(
                    point(
                        bounds.left() + px(offset.x + tile.region_logical.origin.x * zoom),
                        bounds.top() + px(offset.y + tile.region_logical.origin.y * zoom),
                    ),
                    size(
                        px(tile.region_logical.size.width * zoom),
                        px(tile.region_logical.size.height * zoom),
                    ),
                );
                let _ = window.paint_image(
                    tile_rect,
                    Corners::default(),
                    tile.image.clone(),
                    0,
                    false,
                );
            }
        }
    });
}

impl Render for Lightbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.scale_factor = window.scale_factor();
        for image in self.pending_drops.drain(..) {
            let _ = window.drop_image(image);
        }
        self.sync_viewport();
        self.initialize(cx);
        let now = Instant::now();
        let running = self.advance(now, cx);
        if running {
            window.request_animation_frame();
        }

        let theme = *cx.theme();
        let ready = self.initialized;
        let (draw_zoom, draw_offset) = self.draw_transform();
        let content_for_paint = self.content.clone();
        let tile_paint = self.tile.as_ref().map(|tile| TilePaint {
            image: tile.image.clone(),
            region_logical: tile.region_logical,
        });
        let viewport_cell = self.viewport_cell.clone();
        let view_id = cx.entity_id();
        let paint_canvas = canvas(
            move |bounds, _window, cx| {
                let changed = {
                    let mut cell = viewport_cell.borrow_mut();
                    if cell.as_ref().is_none_or(|prev| *prev != bounds) {
                        *cell = Some(bounds);
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    cx.notify(view_id);
                }
            },
            move |bounds, (), window, cx| {
                if !ready {
                    return;
                }
                paint_content(
                    &content_for_paint,
                    draw_zoom,
                    draw_offset,
                    tile_paint.as_ref(),
                    bounds,
                    window,
                    cx,
                );
            },
        )
        .absolute()
        .inset_0();

        let editing = self.zoom_edit.is_some();
        let (zoom_out_disabled, zoom_in_disabled) = zoom_disabled(self.zoom_target());
        let ov = &theme.overlay;
        let percent_control: AnyElement = if let Some(edit) = &self.zoom_edit {
            let field = edit.field.clone();
            let focused = field.read(cx).focus().is_focused(window);
            let border = if focused {
                theme.accent.primary
            } else {
                theme.borders.strong
            };
            let entity_enter = cx.entity();
            let entity_esc = cx.entity();
            let field_box = bind_submit_cancel(
                div()
                    .w(px(52.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .bg(ov.floating_bar_hover)
                    .border_1()
                    .border_color(border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(div().w(px(32.)).child(field)),
                move |window, cx| {
                    entity_enter.update(cx, |this, cx| {
                        this.commit_zoom_edit(true, window, cx);
                    });
                },
                move |window, cx| {
                    entity_esc.update(cx, |this, cx| {
                        this.cancel_zoom_edit(window, cx);
                    });
                },
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(ov.floating_bar_fg_muted)
                    .child("%"),
            );
            field_box.into_any_element()
        } else {
            let label: SharedString = format!("{}%", zoom_target_text(self.zoom_target())).into();
            let hover_bg = ov.floating_bar_hover;
            let el = div()
                .id("lightbox-zoom-percent")
                .w(px(52.))
                .h(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(transparent_black())
                .text_size(px(12.))
                .text_color(ov.floating_bar_fg)
                .cursor_pointer()
                .hover(move |el| el.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.begin_zoom_edit(window, cx);
                }))
                .child(label);
            attach_anchored_tooltip(
                el,
                "lightbox-zoom-percent".into(),
                "点击编辑倍率".into(),
                cx,
            )
            .into_any_element()
        };
        let bar = div()
            .id("lightbox-toolbar")
            .absolute()
            .top(px(16.))
            .right(px(16.))
            .flex()
            .justify_end()
            .child(
                div()
                    .id("lightbox-toolbar-surface")
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .p(px(4.))
                    .rounded(px(8.))
                    .bg(ov.floating_bar_bg)
                    .border_1()
                    .border_color(ov.floating_bar_border)
                    .shadow(theme.shadow_floating_bar())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        IconButton::new("lightbox-fit", icons::FIT)
                            .floating_dark()
                            .size(IconButtonSize::Sm)
                            .height(22.)
                            .icon_size(12.5)
                            .stop_propagation()
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.fit_window(cx);
                            }))
                            .tooltip("适应窗口 (0)"),
                    )
                    .child(
                        IconButton::new("lightbox-zoom-out", icons::MINUS)
                            .floating_dark()
                            .size(IconButtonSize::Sm)
                            .height(22.)
                            .icon_size(12.5)
                            .stop_propagation()
                            .disabled(zoom_out_disabled)
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.zoom_step(1.0 / BUTTON_ZOOM_FACTOR, cx);
                            }))
                            .tooltip("缩小 (-)"),
                    )
                    .child(percent_control)
                    .child(
                        IconButton::new("lightbox-zoom-in", icons::PLUS)
                            .floating_dark()
                            .size(IconButtonSize::Sm)
                            .height(22.)
                            .icon_size(12.5)
                            .stop_propagation()
                            .disabled(zoom_in_disabled)
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.zoom_step(BUTTON_ZOOM_FACTOR, cx);
                            }))
                            .tooltip("放大 (+)"),
                    )
                    .child(
                        IconButton::new("lightbox-close", icons::CLOSE)
                            .floating_dark()
                            .size(IconButtonSize::Sm)
                            .height(22.)
                            .icon_size(12.5)
                            .stop_propagation()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.close(window, cx);
                            }))
                            .tooltip("关闭 (Esc)"),
                    ),
            );

        let key_context: &'static str = if editing {
            "LightboxEditing"
        } else {
            "Lightbox"
        };
        div()
            .id("lightbox")
            .key_context(key_context)
            .track_focus(&self.focus)
            .absolute()
            .inset_0()
            .occlude()
            .overflow_hidden()
            .cursor(CursorStyle::Arrow)
            .bg(fade(theme.surfaces.window_bg, 0.94))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.zoom_edit.is_some() {
                    cx.stop_propagation();
                    this.cancel_zoom_edit(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &LightboxClose, window, cx| {
                cx.stop_propagation();
                if this.zoom_edit.is_some() {
                    this.cancel_zoom_edit(window, cx);
                } else {
                    this.close(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &LightboxZoomIn, _window, cx| {
                cx.stop_propagation();
                this.zoom_step(BUTTON_ZOOM_FACTOR, cx);
            }))
            .on_action(cx.listener(|this, _: &LightboxZoomOut, _window, cx| {
                cx.stop_propagation();
                this.zoom_step(1.0 / BUTTON_ZOOM_FACTOR, cx);
            }))
            .on_action(cx.listener(|this, _: &LightboxFit, _window, cx| {
                cx.stop_propagation();
                this.fit_window(cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.on_mouse_down(event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.on_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, window, cx| {
                    this.end_drag(window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, window, cx| {
                    this.end_drag(window, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _window, cx| {
                cx.stop_propagation();
                this.on_wheel(event, cx);
            }))
            .child(paint_canvas)
            .child(bar)
    }
}

impl EditorView {
    fn present_lightbox(
        &mut self,
        content: LightboxContent,
        source: LightboxSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.picture.lightbox.is_some() {
            self.close_lightbox(window, cx);
        }
        let dark = cx.theme().dark;
        let editor = cx.weak_entity();
        let editor_focus = self.editor.focus.clone();
        let math_renderer = Rc::clone(&self.math.renderer);
        let diagram_renderer = Rc::clone(&self.diagram.renderer);
        let lightbox = cx.new(|cx| {
            Lightbox::new(
                content,
                source,
                math_renderer,
                diagram_renderer,
                editor,
                editor_focus,
                dark,
                cx,
            )
        });
        let focus = lightbox.read(cx).focus.clone();
        self.picture.lightbox = Some(lightbox);
        focus.focus(window);
        cx.notify();
    }

    pub(super) fn open_math_lightbox(
        &mut self,
        start: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(formula) = self.math_by_start(start) else {
            return;
        };
        let dark = cx.theme().dark;
        let key = self.math_key(
            &formula,
            px(self.scale.body_size() * metrics::MATH_DISPLAY_SCALE),
            dark,
        );
        let Some(image) = self.math.renderer.peek_ok(&key) else {
            return;
        };
        if image.empty_macro {
            return;
        }
        self.present_lightbox(
            LightboxContent::from_formula(image),
            LightboxSource::Math(key),
            window,
            cx,
        );
    }

    pub(super) fn open_diagram_lightbox(
        &mut self,
        block_start: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(block) = self.mermaid_block_by_start(block_start).cloned() else {
            return;
        };
        let dark = cx.theme().dark;
        let key = self.mermaid_key(&block, dark);
        let Some(graphic) = self.diagram.renderer.peek_ok(&key) else {
            return;
        };
        self.present_lightbox(
            LightboxContent::from_graphic(graphic),
            LightboxSource::Diagram(key),
            window,
            cx,
        );
    }

    pub(super) fn close_lightbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(lightbox) = self.picture.lightbox.take() {
            let mut drops = Vec::new();
            let _ = lightbox.update(cx, |lightbox, _| {
                drops = lightbox.take_all_images();
                lightbox.generation = lightbox.generation.wrapping_add(1).max(1);
                lightbox
                    .generation_shared
                    .store(lightbox.generation, Ordering::Release);
                lightbox.settle_seq = lightbox.settle_seq.wrapping_add(1);
            });
            for image in drops {
                let _ = window.drop_image(image);
            }
            self.editor.focus.focus(window);
            cx.notify();
        }
    }

    pub(super) fn sync_lightbox_theme(&mut self, dark: bool, cx: &mut Context<Self>) {
        if let Some(lightbox) = self.picture.lightbox.clone() {
            let _ = lightbox.update(cx, |lightbox, cx| lightbox.sync_theme(dark, cx));
        }
    }

    pub(super) fn refresh_lightbox(&mut self, cx: &mut Context<Self>) {
        if let Some(lightbox) = self.picture.lightbox.clone() {
            let _ = lightbox.update(cx, |lightbox, cx| {
                lightbox.refresh_themed_content(cx);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{
        MAX_ZOOM, MIN_ZOOM, ZoomAnim, centered_anim_offset, centered_offset, clamp_offset,
        fit_zoom, inertia_step, parse_zoom_percent, quantize_vector_zoom, sanitize_zoom_input,
        visible_region, zoom_anim_step, zoom_at, zoom_disabled,
    };
    use crate::ui::anim;
    use gpui::{point, size};

    #[test]
    fn zoom_at_keeps_pointer_logical_point_stable() {
        let offset = point(-120.0_f32, 40.0_f32);
        let anchor = point(420.0_f32, 310.0_f32);
        let old_zoom = 1.0_f32;
        let new_zoom = 3.25_f32;
        let before = point(
            (anchor.x - offset.x) / old_zoom,
            (anchor.y - offset.y) / old_zoom,
        );
        let next_offset = zoom_at(anchor, old_zoom, new_zoom, offset);
        let after = point(
            (anchor.x - next_offset.x) / new_zoom,
            (anchor.y - next_offset.y) / new_zoom,
        );
        assert!((before.x - after.x).abs() < 1e-3, "dx={}", before.x - after.x);
        assert!((before.y - after.y).abs() < 1e-3, "dy={}", before.y - after.y);
        assert!((before.x - after.x).abs() < 0.5);
        assert!((before.y - after.y).abs() < 0.5);

        // 连续缩放到 16x 再缩回仍保持指针下的逻辑点。
        let mut offset = point(-120.0_f32, 40.0_f32);
        let mut zoom = 1.0_f32;
        for target in [1.15_f32, 2.0, 4.0, 8.0, 16.0, 3.0, 1.0] {
            offset = zoom_at(anchor, zoom, target, offset);
            zoom = target;
            let logical = point(
                (anchor.x - offset.x) / zoom,
                (anchor.y - offset.y) / zoom,
            );
            assert!((logical.x - before.x).abs() < 0.5);
            assert!((logical.y - before.y).abs() < 0.5);
        }
    }

    #[test]
    fn fit_zoom_respects_padding_and_caps_at_100_percent() {
        let viewport = size(800.0_f32, 600.0_f32);
        // 可用区域 700×500；内容 1000×500 => fit=min(0.7,1.0,1.0)=0.7。
        let z = fit_zoom(size(1000.0_f32, 500.0_f32), viewport, 50.0);
        assert!((z - 0.7).abs() < 1e-4, "z={z}");
        // 高度成为瓶颈：内容 1000×1000 => min(0.7,0.5)=0.5。
        let z = fit_zoom(size(1000.0_f32, 1000.0_f32), viewport, 50.0);
        assert!((z - 0.5).abs() < 1e-4, "z={z}");
        // 小内容不放大超过 100%。
        let z = fit_zoom(size(100.0_f32, 80.0_f32), viewport, 50.0);
        assert!((z - 1.0).abs() < 1e-6, "z={z}");
        // 极小内容不会低于 10% 下限。
        let z = fit_zoom(size(100_000.0_f32, 100_000.0_f32), viewport, 50.0);
        assert!((z - MIN_ZOOM).abs() < 1e-6, "z={z}");
    }

    #[test]
    fn clamp_offset_enforces_80_percent_max_offscreen() {
        let content_scaled = size(200.0_f32, 100.0_f32);
        let viewport = size(500.0_f32, 400.0_f32);
        // x 范围 [margin_x - w, vw - margin_x] = [40-200, 500-40] = [-160, 460]
        // y 范围 [20-100, 400-20] = [-80, 380]
        let out = clamp_offset(point(-1000.0_f32, 1000.0_f32), content_scaled, viewport, 0.8);
        assert!((out.x + 160.0).abs() < 1e-4, "x={}", out.x);
        assert!((out.y - 380.0).abs() < 1e-4, "y={}", out.y);

        let out = clamp_offset(point(1000.0_f32, -1000.0_f32), content_scaled, viewport, 0.8);
        assert!((out.x - 460.0).abs() < 1e-4, "x={}", out.x);
        assert!((out.y + 80.0).abs() < 1e-4, "y={}", out.y);

        let inside = point(10.0_f32, 20.0_f32);
        let out = clamp_offset(inside, content_scaled, viewport, 0.8);
        assert_eq!(out, inside);

        // 恰好在边界时至少保留 20% 内容可见。
        let edge = clamp_offset(point(-160.0_f32, 0.0_f32), content_scaled, viewport, 0.8);
        let visible_w = (edge.x + content_scaled.width).min(viewport.width) - edge.x.max(0.0);
        assert!((visible_w - 40.0).abs() < 1e-4, "visible_w={visible_w}");
    }

    #[test]
    fn visible_region_converts_to_logical_bounds_and_detects_disjoint() {
        let content = size(400.0_f32, 300.0_f32);
        let viewport = size(500.0_f32, 400.0_f32);
        // 2 倍缩放，内容原点在视口 (-100, -50)，可见屏幕区域 (0,0)-(500,400)。
        let region = visible_region(point(-100.0_f32, -50.0_f32), 2.0, content, viewport)
            .expect("visible");
        assert!((region.origin.x - 50.0).abs() < 1e-4);
        assert!((region.origin.y - 25.0).abs() < 1e-4);
        assert!((region.size.width - 250.0).abs() < 1e-4);
        assert!((region.size.height - 200.0).abs() < 1e-4);

        // 内容完全移出视口时返回 None。
        assert!(
            visible_region(point(600.0_f32, 0.0_f32), 1.0, content, viewport).is_none()
        );
        assert!(
            visible_region(point(0.0_f32, -400.0_f32), 1.0, content, viewport).is_none()
        );
    }

    #[test]
    fn inertia_step_decays_velocity_exponentially_and_stops() {
        let v0 = point(1500.0_f32, -900.0_f32);
        let dt = 1.0 / 60.0;
        let (delta, v1) = inertia_step(v0, dt);
        assert!(delta.x > 0.0 && delta.y < 0.0);
        let speed0 = v0.x.hypot(v0.y);
        let speed1 = v1.x.hypot(v1.y);
        assert!(speed1 < speed0 && speed1 > speed0 * 0.5);

        // 连续步进约 300ms 后应衰减到停止阈值以下且不再移动。
        let mut velocity = v0;
        let mut total = point(0.0_f32, 0.0_f32);
        let mut elapsed = 0.0_f32;
        while elapsed < 0.5 {
            let (step, next) = inertia_step(velocity, dt);
            total.x += step.x;
            total.y += step.y;
            velocity = next;
            elapsed += dt;
            if velocity.x == 0.0 && velocity.y == 0.0 {
                break;
            }
        }
        assert!(total.x > 0.0 && total.y < 0.0);
        assert_eq!(velocity, point(0.0_f32, 0.0_f32));
        assert!(elapsed <= 0.4, "惯性应在约 300ms 内停止，实际 {elapsed}s");
    }

    #[test]
    fn parse_zoom_percent_clamps_and_rejects_invalid() {
        assert_eq!(parse_zoom_percent("100"), Some(1.0));
        assert_eq!(parse_zoom_percent("10"), Some(0.1));
        assert_eq!(parse_zoom_percent("1600"), Some(16.0));
        assert_eq!(parse_zoom_percent("5"), Some(0.1));
        assert_eq!(parse_zoom_percent("9999"), Some(16.0));
        assert_eq!(parse_zoom_percent(""), None);
        assert_eq!(parse_zoom_percent("12a"), None);
        assert_eq!(parse_zoom_percent(" 100"), None);
        assert_eq!(parse_zoom_percent("+100"), None);
        assert_eq!(parse_zoom_percent("-100"), None);
    }

    #[test]
    fn sanitize_zoom_input_keeps_ascii_digits_and_caps_at_four() {
        assert_eq!(sanitize_zoom_input("12a-+3.5"), "1235");
        assert_eq!(sanitize_zoom_input("123456"), "1234");
        assert_eq!(sanitize_zoom_input("abc"), "");
        assert_eq!(sanitize_zoom_input("0"), "0");
        assert_eq!(sanitize_zoom_input("１２３"), "");
    }

    #[test]
    fn zoom_disabled_marks_min_and_max_boundaries() {
        assert_eq!(zoom_disabled(MIN_ZOOM), (true, false));
        assert_eq!(zoom_disabled(MAX_ZOOM), (false, true));
        assert_eq!(zoom_disabled(MIN_ZOOM + 5e-5), (true, false));
        assert_eq!(zoom_disabled(MAX_ZOOM - 5e-5), (false, true));
        assert_eq!(zoom_disabled(MIN_ZOOM + 0.01), (false, false));
        assert_eq!(zoom_disabled(MAX_ZOOM - 0.01), (false, false));
        assert_eq!(zoom_disabled(1.0), (false, false));
    }

    #[test]
    fn centered_zoom_anim_pans_smoothly_when_zoom_unchanged() {
        let content = size(400.0_f32, 300.0_f32);
        let viewport = size(1000.0_f32, 800.0_f32);
        let zoom = 1.0_f32;
        let start = point(100.0_f32, 100.0_f32);
        let anim_state = ZoomAnim {
            started: Instant::now(),
            from: zoom,
            to: zoom,
            from_offset: start,
            anchor: None,
        };
        let target = centered_offset(content, viewport, zoom);

        // 进度 0：保持起点偏移与倍率。
        let (z0, o0) = zoom_anim_step(
            &anim_state,
            zoom,
            start,
            content,
            viewport,
            anim::ease_out(0.0),
        );
        assert!((z0 - zoom).abs() < 1e-6);
        assert!((o0.x - start.x).abs() < 1e-3 && (o0.y - start.y).abs() < 1e-3);

        // 中间帧：倍率不变，偏移单调逼近居中位置。
        let mut prev_x = start.x;
        let mut prev_y = start.y;
        for step in 1..=5 {
            let eased = anim::ease_out(step as f32 / 6.0);
            let (z, o) = zoom_anim_step(&anim_state, zoom, start, content, viewport, eased);
            assert!((z - zoom).abs() < 1e-6);
            assert!(o.x > prev_x && o.x < target.x, "x={} prev={prev_x}", o.x);
            assert!(o.y > prev_y && o.y < target.y, "y={} prev={prev_y}", o.y);
            prev_x = o.x;
            prev_y = o.y;
        }

        // 结束帧：倍率不变且精确居中。
        let (z1, o1) = zoom_anim_step(
            &anim_state,
            zoom,
            start,
            content,
            viewport,
            anim::ease_out(1.0),
        );
        assert!((z1 - zoom).abs() < 1e-6);
        assert!((o1.x - target.x).abs() < 1e-3, "x={} target={}", o1.x, target.x);
        assert!((o1.y - target.y).abs() < 1e-3, "y={} target={}", o1.y, target.y);
    }

    #[test]
    fn centered_zoom_anim_interpolates_zoom_and_offset_together() {
        let content = size(400.0_f32, 300.0_f32);
        let viewport = size(1000.0_f32, 800.0_f32);
        let start = point(100.0_f32, 100.0_f32);
        let anim_state = ZoomAnim {
            started: Instant::now(),
            from: 1.0,
            to: 2.0,
            from_offset: start,
            anchor: None,
        };
        let eased = anim::ease_out(0.5);
        let (z, o) = zoom_anim_step(&anim_state, 1.0, start, content, viewport, eased);
        assert!((z - anim::lerp(1.0, 2.0, eased)).abs() < 1e-5);
        let expected = centered_anim_offset(start, content, viewport, z, eased);
        let clamped = clamp_offset(
            expected,
            size(content.width * z, content.height * z),
            viewport,
            super::MAX_OFFSET_OUT,
        );
        assert!((o.x - clamped.x).abs() < 1e-4);
        assert!((o.y - clamped.y).abs() < 1e-4);
    }

    #[test]
    fn centered_vector_draw_uses_same_interpolated_offset() {
        let content = size(400.0_f32, 300.0_f32);
        let viewport = size(1000.0_f32, 800.0_f32);
        let from_offset = point(120.0_f32, 90.0_f32);
        let anim_state = ZoomAnim {
            started: Instant::now(),
            from: 1.0,
            to: 16.0,
            from_offset,
            anchor: None,
        };
        let qz = quantize_vector_zoom(1.42);
        let target = centered_offset(content, viewport, qz);
        for progress in [0.0_f32, 0.25, 0.7, 1.0] {
            let eased = anim::ease_out(progress);
            let offset = centered_anim_offset(from_offset, content, viewport, qz, eased);
            assert!(
                (offset.x - anim::lerp(from_offset.x, target.x, eased)).abs() < 1e-4
            );
            assert!(
                (offset.y - anim::lerp(from_offset.y, target.y, eased)).abs() < 1e-4
            );
        }
        // 结束帧精确落在量化倍率的居中偏移上。
        let end = centered_anim_offset(from_offset, content, viewport, qz, 1.0);
        assert!((end.x - target.x).abs() < 1e-4);
        assert!((end.y - target.y).abs() < 1e-4);
        // 与精确动画步进使用同一进度时，偏移方向一致且终点不跳回起点。
        let (_, exact_end) = zoom_anim_step(
            &anim_state,
            anim_state.from,
            from_offset,
            content,
            viewport,
            1.0,
        );
        let exact_target = centered_offset(content, viewport, anim_state.to);
        assert!((exact_end.x - exact_target.x).abs() < 1e-3);
        assert!((exact_end.y - exact_target.y).abs() < 1e-3);
    }

    #[test]
    fn tagged_formula_lightbox_composes_valid_svg_and_bitmap() {
        use std::sync::Arc;
        let body_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 40" width="100" height="40"><defs><path id="MJX-1" d="M0 0h10v10H0z"/></defs><rect x="0" y="0" width="100" height="40" fill="#111111"/></svg>"##;
        let tag_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 30 40" width="30" height="40"><defs><path id="MJX-1" d="M0 0h5v5H0z"/></defs><rect x="0" y="0" width="30" height="40" fill="#222222"/></svg>"##;
        let body_nested = super::rewrite_svg_root_box(body_svg, 0.0, 0.0, 100.0, 40.0);
        let tag_prefixed = tag_svg
            .replace("id=\"MJX-", "id=\"TAG-MJX-")
            .replace("href=\"#MJX-", "href=\"#TAG-MJX-");
        let tag_nested = super::rewrite_svg_root_box(&tag_prefixed, 124.0, 0.0, 30.0, 40.0);
        let combined = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"154\" height=\"40\" viewBox=\"0 0 154 40\">{body_nested}{tag_nested}</svg>"
        );
        let tree = resvg::usvg::Tree::from_str(&combined, &resvg::usvg::Options::default())
            .expect("组合带编号 SVG 应能被 usvg 解析");
        assert!((tree.size().width() - 154.0).abs() < 0.1);
        assert!((tree.size().height() - 40.0).abs() < 0.1);

        let body_img = Arc::new(gpui::RenderImage::new([image::Frame::new(
            image::RgbaImage::from_pixel(20, 10, image::Rgba([0, 0, 255, 255])),
        )]));
        let tag_img = Arc::new(gpui::RenderImage::new([image::Frame::new(
            image::RgbaImage::from_pixel(8, 10, image::Rgba([255, 0, 0, 255])),
        )]));
        let merged = super::compose_tagged_render_image(&body_img, &tag_img, 0.0, 0.0, 4.0, 2.0)
            .expect("位图合成应成功");
        assert_eq!(merged.size(0).width.0, 20 + 8 + 8);
        assert_eq!(merged.size(0).height.0, 10);
    }
}
