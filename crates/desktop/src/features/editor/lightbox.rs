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

use super::{
    EditorView,
    diagram_render::{DiagramGraphic, DiagramKey, DiagramRenderer},
    diagram_vector,
    math_render::{self, FormulaImage, MathRenderer},
    svg_raster::{self, FontState, RasterizedRegion},
};
use crate::ui::{
    actions::{LightboxClose, LightboxFit, LightboxZoomIn, LightboxZoomOut},
    anim,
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
        Self::Raster {
            image: image.image,
            svg: image.svg,
            logical_w: f32::from(image.width).max(1.0),
            logical_h: f32::from(image.ascent + image.descent).max(1.0),
            base_scale: image.raster_scale,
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
    /// `Some` 表示以该视口局部坐标点为锚点；`None` 表示目标始终居中。
    anchor: Option<Point<f32>>,
}

struct DragState {
    start_pointer: Point<f32>,
    start_offset: Point<f32>,
    samples: VecDeque<(Instant, Point<f32>)>,
    moved: bool,
    pressed_on_content: bool,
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
                None => centered_offset(content, self.viewport, qz),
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
            let prev_zoom = self.zoom;
            let next_zoom = anim::lerp(anim.from, anim.to, eased);
            self.zoom = next_zoom;
            match anim.anchor {
                Some(anchor) => {
                    self.offset = zoom_at(anchor, prev_zoom, next_zoom, self.offset);
                }
                None => {
                    self.offset = centered_offset(
                        self.content.logical_size(),
                        self.viewport,
                        next_zoom,
                    );
                }
            }
            self.offset = self.clamped_offset(self.offset, next_zoom);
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

    fn animate_zoom_to(
        &mut self,
        target: f32,
        anchor: Option<Point<f32>>,
        cx: &mut Context<Self>,
    ) {
        if !self.initialized {
            return;
        }
        let target = target.clamp(MIN_ZOOM, MAX_ZOOM);
        if (target - self.zoom_target()).abs() < 1e-4 {
            if anchor.is_none() {
                let content = self.content.logical_size();
                let centered = centered_offset(content, self.viewport, target);
                let clamped = clamp_offset(
                    centered,
                    scaled_size(content, target),
                    self.viewport,
                    MAX_OFFSET_OUT,
                );
                if (clamped.x - self.offset.x).abs() > 0.01
                    || (clamped.y - self.offset.y).abs() > 0.01
                {
                    self.zoom = target;
                    self.zoom_anim = None;
                    self.inertia = None;
                    self.offset = clamped;
                    self.bump_generation();
                    self.invalidate_settle();
                    self.schedule_settle(cx);
                    cx.notify();
                }
            }
            return;
        }
        self.inertia = None;
        self.zoom_anim = Some(ZoomAnim {
            started: Instant::now(),
            from: self.zoom,
            to: target,
            anchor,
        });
        self.bump_generation();
        self.invalidate_settle();
        cx.notify();
    }

    fn zoom_step(&mut self, factor: f32, cx: &mut Context<Self>) {
        let anchor = Point {
            x: self.viewport.width * 0.5,
            y: self.viewport.height * 0.5,
        };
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
        let target = if (self.zoom_target() - fit).abs() < DOUBLE_CLICK_EPSILON
            || (self.zoom - fit).abs() < DOUBLE_CLICK_EPSILON
        {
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
            return;
        }
        self.zoom = target;
        self.offset = self.clamped_offset(zoom_at(anchor, old, target, self.offset), target);
        self.bump_generation();
        self.invalidate_settle();
        self.schedule_settle(cx);
        cx.notify();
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

    fn on_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if !self.initialized {
            return;
        }
        let local = self.local_point(event.position);
        let inside = self.content_hit(local);
        if event.click_count >= 2 {
            self.stop_motion();
            if inside {
                self.toggle_zoom_at(local, cx);
            }
            return;
        }
        self.stop_motion();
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
        }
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
        let drops = self.take_all_images();
        self.generation = self.generation.wrapping_add(1).max(1);
        self.generation_shared
            .store(self.generation, Ordering::Release);
        self.settle_seq = self.settle_seq.wrapping_add(1);
        if let Some(editor) = self.editor.upgrade() {
            let _ = editor.update(cx, |editor, cx| {
                editor.lightbox = None;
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

/// 底部居中工具条上的小按钮。
#[derive(IntoElement)]
struct LightboxBarButton {
    id: &'static str,
    label: SharedString,
    on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl LightboxBarButton {
    fn new(
        id: &'static str,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id,
            label: label.into(),
            on_click: Box::new(on_click),
        }
    }
}

impl RenderOnce for LightboxBarButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let fg = theme.overlay.floating_bar_fg;
        let hover = theme.overlay.floating_bar_hover;
        let on_click = self.on_click;
        div()
            .id(self.id)
            .h(px(22.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(12.))
            .text_color(fg)
            .cursor_pointer()
            .hover(move |el| el.bg(hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                on_click(event, window, cx);
            })
            .child(self.label)
    }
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

        let zoom_label: SharedString = format!("{}%", (self.zoom * 100.0).round() as i32).into();
        let ov = &theme.overlay;
        let bar = div()
            .id("lightbox-toolbar")
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(16.))
            .flex()
            .justify_center()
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
                    .child(LightboxBarButton::new(
                        "lightbox-zoom-out",
                        "−",
                        cx.listener(|this, _: &ClickEvent, _window, cx| {
                            this.zoom_step(1.0 / BUTTON_ZOOM_FACTOR, cx);
                        }),
                    ))
                    .child(
                        div()
                            .min_w(px(52.))
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.))
                            .text_color(ov.floating_bar_fg)
                            .child(zoom_label),
                    )
                    .child(LightboxBarButton::new(
                        "lightbox-zoom-in",
                        "+",
                        cx.listener(|this, _: &ClickEvent, _window, cx| {
                            this.zoom_step(BUTTON_ZOOM_FACTOR, cx);
                        }),
                    ))
                    .child(LightboxBarButton::new(
                        "lightbox-fit",
                        "适应",
                        cx.listener(|this, _: &ClickEvent, _window, cx| {
                            this.fit_window(cx);
                        }),
                    ))
                    .child(LightboxBarButton::new(
                        "lightbox-close",
                        "关闭",
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.close(window, cx);
                        }),
                    )),
            );

        div()
            .id("lightbox")
            .key_context("Lightbox")
            .track_focus(&self.focus)
            .absolute()
            .inset_0()
            .occlude()
            .overflow_hidden()
            .cursor(CursorStyle::Arrow)
            .bg(fade(theme.surfaces.window_bg, 0.94))
            .on_action(cx.listener(|this, _: &LightboxClose, window, cx| {
                cx.stop_propagation();
                this.close(window, cx);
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
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    this.on_mouse_down(event, cx);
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
        if self.lightbox.is_some() {
            self.close_lightbox(window, cx);
        }
        let dark = cx.theme().dark;
        let editor = cx.weak_entity();
        let editor_focus = self.editor.focus.clone();
        let math_renderer = Rc::clone(&self.math_renderer);
        let diagram_renderer = Rc::clone(&self.diagram_renderer);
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
        focus.focus(window);
        self.lightbox = Some(lightbox);
        cx.notify();
    }

    pub(super) fn open_math_lightbox(
        &mut self,
        start: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(formula) = self.math_by_start(start).cloned() else {
            return;
        };
        let dark = cx.theme().dark;
        let key = self.math_key(
            &formula,
            px(self.scale.body_size() * metrics::MATH_DISPLAY_SCALE),
            dark,
        );
        let Some(image) = self.math_renderer.peek_ok(&key) else {
            return;
        };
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
        let Some(graphic) = self.diagram_renderer.peek_ok(&key) else {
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
        if let Some(lightbox) = self.lightbox.take() {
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
        if let Some(lightbox) = self.lightbox.clone() {
            let _ = lightbox.update(cx, |lightbox, cx| lightbox.sync_theme(dark, cx));
        }
    }

    pub(super) fn refresh_lightbox(&mut self, cx: &mut Context<Self>) {
        if let Some(lightbox) = self.lightbox.clone() {
            let _ = lightbox.update(cx, |lightbox, cx| {
                lightbox.refresh_themed_content(cx);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MIN_ZOOM, clamp_offset, fit_zoom, inertia_step, visible_region, zoom_at};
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
}
