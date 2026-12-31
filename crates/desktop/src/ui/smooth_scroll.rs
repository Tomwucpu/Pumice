//! 帧率无关的轻阻尼平滑滚动状态机与 GPUI Capture 阶段滚轮捕获封装。

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, BorderStyle, Bounds, Corners, CursorStyle, DispatchPhase, Edges, Element,
    ElementId, GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Refineable as _, Rgba, ScrollDelta, ScrollHandle, ScrollWheelEvent, StatefulInteractiveElement,
    Style, StyleRefinement, Styled, Window, canvas, div, linear_color_stop, linear_gradient,
    point, prelude::FluentBuilder as _, px, quad, size, transparent_black,
};

use super::theme::{ActiveTheme, fade};

/// 离散鼠标滚轮每行滚动像素（Windows 默认 3 行 ≈ 96px，对齐主流浏览器单格步幅）。
pub const WHEEL_LINE_PX: f32 = 32.0;
/// 精密触控板 / 无极滚轮的每行直通换算像素，对齐原生 GPUI 速度。
pub const PRECISE_LINE_PX: f32 = 20.0;
/// 离散滚轮临界阻尼弹簧角频率（rad/s，约 180–200ms 顺滑落位，接近 Typora / Chrome 曲线）。
pub const WHEEL_OMEGA: f32 = 36.0;
/// `PageUp` / `PageDown` 整页翻页临界阻尼弹簧角频率（rad/s，约 220ms 顺滑落位）。
pub const PAGE_OMEGA: f32 = 30.0;
/// 精密触控板连续手势识别宽限期，防止手势中途偶发整数值触发延迟平滑。
const PRECISE_GRACE: Duration = Duration::from_millis(180);
/// 认为滚动已落位的剩余像素阈值。
const SNAP_EPSILON: f32 = 0.35;
/// 认为弹簧速度已衰减至静止的阈值（px/s）。
const SNAP_VEL_EPSILON: f32 = 40.0;
/// 单帧最大积分时间步长，防止切后台恢复时大幅跳变。
const MAX_DT_SECS: f32 = 0.05;
/// 视为整数离散行刻度的容差。
const LINE_INT_EPSILON: f32 = 0.02;

/// 滚轮输入分类与处理结果（正值代表向下滚动）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WheelOutcome {
    /// 无需纵向平滑滚动处理（如纯横向滚动或零增量），放行给子元素。
    Ignore,
    /// 精密触控板 / 无极高分辨率滚轮：直接按该像素增量 1:1 滚动，不叠加延迟。
    Direct(f32),
    /// 离散刻度鼠标滚轮：已并入平滑滚动余量，需要驱动帧动画。
    Smooth,
}

/// 帧率无关的临界阻尼平滑滚动状态机（正值代表向下滚动，零超调）。
#[derive(Clone, Debug, Default)]
pub struct SmoothScroller {
    remaining: f32,
    velocity: f32,
    omega: f32,
    last_step: Option<Instant>,
    last_precise_at: Option<Instant>,
}

impl SmoothScroller {
    /// 接收一次平台滚轮事件，自动区分精密触控板直通与离散鼠标平滑。
    pub fn ingest_wheel(&mut self, delta: ScrollDelta, now: Instant) -> WheelOutcome {
        match delta {
            ScrollDelta::Pixels(pt) => {
                let dy = f32::from(pt.y);
                if dy.abs() <= 1e-4 {
                    return WheelOutcome::Ignore;
                }
                self.last_precise_at = Some(now);
                self.cancel();
                WheelOutcome::Direct(-dy)
            }
            ScrollDelta::Lines(pt) => {
                if pt.y.abs() <= 1e-4 {
                    return WheelOutcome::Ignore;
                }
                let fractional =
                    pt.y.abs() < 0.98 || (pt.y - pt.y.round()).abs() > LINE_INT_EPSILON;
                let in_precise_grace = self
                    .last_precise_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) <= PRECISE_GRACE);
                if fractional || in_precise_grace {
                    self.last_precise_at = Some(now);
                    self.cancel();
                    return WheelOutcome::Direct(-pt.y * PRECISE_LINE_PX);
                }
                self.push_smooth(-pt.y * WHEEL_LINE_PX, WHEEL_OMEGA, now);
                WheelOutcome::Smooth
            }
        }
    }

    /// 推入一段相对像素位移（正值向下，负值向上），使用指定角频率的临界阻尼弹簧逼近。
    pub fn push_smooth(&mut self, delta_px: f32, omega: f32, now: Instant) {
        if delta_px.abs() <= 1e-4 {
            return;
        }
        // 反向输入立即刹车清零旧余量与旧速度，避免黏滞感；同向则保留速度自然叠加。
        if self.remaining.abs() > 1e-4 && self.remaining.signum() != delta_px.signum() {
            self.remaining = delta_px;
            self.velocity = 0.0;
            self.last_step = Some(now);
        } else {
            self.remaining += delta_px;
            if self.last_step.is_none() {
                self.velocity = 0.0;
                self.last_step = Some(now);
            }
        }
        self.omega = omega.max(10.0);
    }

    /// 推进一帧临界阻尼弹簧解析积分，返回本帧应应用的像素位移（正值向下）。
    pub fn step(&mut self, now: Instant) -> Option<f32> {
        if self.remaining.abs() <= SNAP_EPSILON && self.velocity.abs() <= SNAP_VEL_EPSILON {
            let snap = (self.remaining.abs() > 1e-4).then_some(self.remaining);
            self.cancel();
            return snap;
        }
        let prev = self.last_step.replace(now).unwrap_or(now);
        let dt = now
            .saturating_duration_since(prev)
            .as_secs_f32()
            .clamp(0.0, MAX_DT_SECS);
        if dt <= 1e-6 {
            return None;
        }
        let x0 = -self.remaining;
        let v0 = self.velocity;
        let w = self.omega.max(10.0);
        let decay = (-w * dt).exp();
        let c = v0 + w * x0;
        let x1 = (x0 + c * dt) * decay;
        let v1 = (v0 - c * w * dt) * decay;
        let next_remaining = -x1;
        if next_remaining.abs() <= 1e-4
            || next_remaining.signum() != self.remaining.signum()
            || (next_remaining.abs() <= SNAP_EPSILON && v1.abs() <= SNAP_VEL_EPSILON)
        {
            let total = self.remaining;
            self.cancel();
            return (total.abs() > 1e-4).then_some(total);
        }
        let move_px = self.remaining - next_remaining;
        self.remaining = next_remaining;
        self.velocity = v1;
        Some(move_px)
    }

    /// 取消当前未完成的平滑余量与速度（保留触控板宽限时间戳）。
    pub fn cancel(&mut self) {
        self.remaining = 0.0;
        self.velocity = 0.0;
        self.last_step = None;
    }

    /// 是否仍有平滑滚动正在推进。
    pub fn is_active(&self) -> bool {
        self.remaining.abs() > 1e-4
    }

    /// 当前剩余滚动方向（`> 0` 向下，`< 0` 向上，`0.0` 空闲）。
    pub fn direction(&self) -> f32 {
        if self.remaining.abs() <= 1e-4 {
            0.0
        } else {
            self.remaining.signum()
        }
    }
}

/// 在 GPUI `DispatchPhase::Capture` 阶段捕获滚轮事件的透明覆盖层元素。
///
/// 使用 `HitboxBehavior::Normal`，绝不阻挡点击、悬停、文字拖选或光标样式；
/// 当被上层 `.occlude()` 浮层遮挡时，`hitbox.should_handle_scroll(window)` 自动返回 `false`。
pub fn capture_scroll_wheel<F>(handler: F) -> CaptureScrollWheel
where
    F: FnMut(&ScrollWheelEvent, &mut Window, &mut App) -> bool + 'static,
{
    CaptureScrollWheel {
        handler: Box::new(handler),
        style: StyleRefinement::default(),
    }
}

type WheelHandlerFn = dyn FnMut(&ScrollWheelEvent, &mut Window, &mut App) -> bool + 'static;

pub struct CaptureScrollWheel {
    handler: Box<WheelHandlerFn>,
    style: StyleRefinement,
}

impl IntoElement for CaptureScrollWheel {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Styled for CaptureScrollWheel {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl Element for CaptureScrollWheel {
    type RequestLayoutState = Style;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        let layout_id = window.request_layout(style.clone(), [], cx);
        (layout_id, style)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Style,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Style,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let hitbox = hitbox.clone();
        let current_view = window.current_view();
        let handler_cell = Rc::new(RefCell::new(std::mem::replace(
            &mut self.handler,
            Box::new(|_, _, _| false),
        )));
        window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && hitbox.should_handle_scroll(window)
                && (handler_cell.borrow_mut())(event, window, cx)
            {
                cx.notify(current_view);
                cx.stop_propagation();
            }
        });
    }
}

/// 横向表格滚动区域左右渐隐过渡宽度（px）。
pub const OVERFLOW_FADE_W: f32 = 24.0;

/// 纵向滚动条滑块的最小高度（px）。
pub const SCROLLBAR_MIN_THUMB: f32 = 28.0;

/// 纵向浮动滑动条的轨道与滑块几何参数（相对于容器右外沿）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VerticalScrollbarStyle {
    pub top: f32,
    pub bottom: f32,
    pub track_right: f32,
    pub track_width: f32,
    pub idle_width: f32,
    pub idle_right_inset: f32,
    pub active_width: f32,
    pub active_right_inset: f32,
}

impl VerticalScrollbarStyle {
    /// 常规面板（如设置页）默认滑动条几何参数。
    pub const DEFAULT: Self = Self {
        top: 6.0,
        bottom: 8.0,
        track_right: 4.0,
        track_width: 12.0,
        idle_width: 5.0,
        idle_right_inset: 1.0,
        active_width: 7.0,
        active_right_inset: 1.0,
    };

    /// 紧贴 1px 边框菜单的紧凑滑动条：静息与悬停态滑块左沿均锁定在距容器右外沿 `8px` 处，
    /// 悬停时向右扩宽 1px，避免压住左侧选中项高亮。
    pub const COMPACT_MENU: Self = Self {
        top: 6.0,
        bottom: 6.0,
        track_right: 1.0,
        track_width: 10.0,
        idle_width: 4.0,
        idle_right_inset: 3.0,
        active_width: 5.0,
        active_right_inset: 2.0,
    };

    /// 静息态滑块左沿距容器右外沿的距离（px）。
    #[inline]
    pub const fn idle_left_from_outer_right(self) -> f32 {
        self.track_right + self.idle_right_inset + self.idle_width
    }

    /// 悬停/拖拽态滑块左沿距容器右外沿的距离（px）。
    #[inline]
    pub const fn active_left_from_outer_right(self) -> f32 {
        self.track_right + self.active_right_inset + self.active_width
    }
}

/// 纵向滚动条滑块与轨道的实时几何参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarMetrics {
    pub track_height: f32,
    pub thumb_height: f32,
    pub thumb_top: f32,
    pub max_scroll: f32,
    pub scroll_y: f32,
}

/// 根据视口高度、最大可滚动距离、当前滚动位置与轨道高度计算滚动条滑块几何参数。
pub fn compute_scrollbar_metrics(
    viewport_h: f32,
    max_scroll: f32,
    scroll_y: f32,
    track_h: f32,
) -> Option<ScrollbarMetrics> {
    if !viewport_h.is_finite()
        || !max_scroll.is_finite()
        || !track_h.is_finite()
        || viewport_h <= 1.0
        || max_scroll <= 1.0
        || track_h <= 1.0
    {
        return None;
    }
    let total_h = viewport_h + max_scroll;
    let thumb_height =
        ((viewport_h / total_h) * track_h).clamp(SCROLLBAR_MIN_THUMB.min(track_h), track_h);
    let scroll_y = scroll_y.clamp(0.0, max_scroll);
    let travel = (track_h - thumb_height).max(0.0);
    let thumb_top = if max_scroll > 0.0 && travel > 0.0 {
        (scroll_y / max_scroll) * travel
    } else {
        0.0
    };
    Some(ScrollbarMetrics {
        track_height: track_h,
        thumb_height,
        thumb_top,
        max_scroll,
        scroll_y,
    })
}

#[derive(Clone, Debug)]
struct ScrollbarDrag {
    start_mouse_y: Pixels,
    start_scroll_y: f32,
    track_height: f32,
    thumb_height: f32,
    max_scroll: f32,
}

#[derive(Debug, Default)]
struct ScrollbarState {
    hovered: bool,
    drag: Option<ScrollbarDrag>,
    track_bounds: Option<Bounds<Pixels>>,
}

impl ScrollbarDrag {
    fn scroll_y_for_mouse(&self, mouse_y: Pixels) -> f32 {
        let travel = (self.track_height - self.thumb_height).max(1.0);
        let delta_y = f32::from(mouse_y - self.start_mouse_y);
        (self.start_scroll_y + delta_y * (self.max_scroll / travel)).clamp(0.0, self.max_scroll)
    }
}

/// 供普通 `Div::overflow_y_scroll()` 容器使用的平滑滚动句柄，封装 `ScrollHandle`、`SmoothScroller` 与滚动条拖拽状态。
#[derive(Clone, Debug, Default)]
pub struct SmoothScrollHandle {
    handle: ScrollHandle,
    scroller: Rc<RefCell<SmoothScroller>>,
    scrollbar: Rc<RefCell<ScrollbarState>>,
}

impl SmoothScrollHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// 供 `.track_scroll(...)` 绑定的底层 `ScrollHandle`。
    pub fn handle(&self) -> &ScrollHandle {
        &self.handle
    }

    /// 当前内容高度是否超过视口高度（存在可滚动余量）。
    pub fn has_overflow(&self) -> bool {
        self.handle.max_offset().height > px(1.0)
    }

    /// 将一个正值向下的像素步长钳位并应用到 `ScrollHandle`，返回是否实际产生位移。
    fn apply_down_delta(&self, down_px: f32) -> bool {
        let max_y = self.handle.max_offset().height;
        if max_y <= px(0.5) {
            return false;
        }
        let cur = self.handle.offset();
        let next_y = (cur.y - px(down_px)).clamp(-max_y, px(0.));
        if (next_y - cur.y).abs() <= px(1e-3) {
            return false;
        }
        self.handle.set_offset(point(cur.x, next_y));
        true
    }

    /// 读取当前视口高度、最大可滚动距离及当前滚动像素，并计算滚动条几何参数。
    fn current_scrollbar_metrics(&self, track_h: f32) -> Option<ScrollbarMetrics> {
        let viewport_h = f32::from(self.handle.bounds().size.height);
        let max_scroll = f32::from(self.handle.max_offset().height).max(0.0);
        let scroll_y = (-f32::from(self.handle.offset().y)).clamp(0.0, max_scroll);
        compute_scrollbar_metrics(viewport_h, max_scroll, scroll_y, track_h)
    }

    fn set_scroll_y(&self, next_y: f32) {
        let max_y = f32::from(self.handle.max_offset().height).max(0.0);
        let clamped = next_y.clamp(0.0, max_y);
        let cur = self.handle.offset();
        self.handle.set_offset(point(cur.x, -px(clamped)));
    }

    fn handle_scrollbar_mouse_down(&self, event: &MouseDownEvent, window: &mut Window) -> bool {
        let Some(track_bounds) = self.scrollbar.borrow().track_bounds else {
            return false;
        };
        let Some(m) = self.current_scrollbar_metrics(f32::from(track_bounds.size.height)) else {
            return false;
        };
        self.scroller.borrow_mut().cancel();
        let local_y = f32::from(event.position.y - track_bounds.top());
        if local_y >= m.thumb_top && local_y <= m.thumb_top + m.thumb_height {
            self.scrollbar.borrow_mut().drag = Some(ScrollbarDrag {
                start_mouse_y: event.position.y,
                start_scroll_y: m.scroll_y,
                track_height: m.track_height,
                thumb_height: m.thumb_height,
                max_scroll: m.max_scroll,
            });
            window.refresh();
            return true;
        }
        // 点击轨道空白区时平滑跳转至对应位置（保持与翻页一致的阻尼曲线）。
        let travel = (m.track_height - m.thumb_height).max(1.0);
        let target_thumb_top = (local_y - m.thumb_height * 0.5).clamp(0.0, travel);
        let target_scroll_y = (target_thumb_top / travel) * m.max_scroll;
        let delta = target_scroll_y - m.scroll_y;
        if delta.abs() > 1.0 {
            self.scroller
                .borrow_mut()
                .push_smooth(delta, PAGE_OMEGA, Instant::now());
            // 事件回调阶段禁止调用 request_animation_frame，交由下方 window.refresh() 触发渲染顶部 advance() 调度帧。
        } else {
            self.set_scroll_y(target_scroll_y);
        }
        window.refresh();
        true
    }

    /// 在所属视图的 `render` 顶部调用，推进平滑滚动帧并自动请求下一动画帧。
    pub fn advance(&self, window: &mut Window) -> bool {
        let now = Instant::now();
        let step = self.scroller.borrow_mut().step(now);
        if let Some(step) = step
            && !self.apply_down_delta(step)
        {
            self.scroller.borrow_mut().cancel();
            return false;
        }
        let running = self.scroller.borrow().is_active();
        if running {
            window.request_animation_frame();
        }
        running
    }

    /// 触发整页平滑翻页（`direction > 0.0` 向下，`< 0.0` 向上）；由调用方 `cx.notify()` 触发帧调度。
    pub fn page_scroll(&self, direction: f32) -> bool {
        let max_y = f32::from(self.handle.max_offset().height);
        if max_y <= 0.5 || direction.abs() <= 1e-4 {
            return false;
        }
        let vp_h = f32::from(self.handle.bounds().size.height);
        let dist = direction.signum() * (vp_h * 0.85).max(120.0);
        self.scroller
            .borrow_mut()
            .push_smooth(dist, PAGE_OMEGA, Instant::now());
        true
    }

    /// 取消尚未完成的平滑滚动动画与拖拽态（如切换分组或关闭弹层时调用）。
    pub fn reset(&self) {
        self.scroller.borrow_mut().cancel();
        self.scrollbar.borrow_mut().drag = None;
    }

    /// 生成覆盖容器视口的透明滚轮捕获层，配合外层 `.relative()` 包裹使用。
    pub fn capture_wheel(&self) -> AnyElement {
        let me = self.clone();
        capture_scroll_wheel(move |event, _, _| {
            if me.handle.max_offset().height <= px(0.5) {
                return false;
            }
            let now = Instant::now();
            match me.scroller.borrow_mut().ingest_wheel(event.delta, now) {
                WheelOutcome::Ignore => false,
                WheelOutcome::Direct(px_delta) => {
                    me.apply_down_delta(px_delta);
                    true
                }
                WheelOutcome::Smooth => true,
            }
        })
        .absolute()
        .inset_0()
        .into_any_element()
    }

    /// 生成贴附在可滚动容器右侧的浮动纵向滑动条（内容超出视口时可见，支持悬停高亮、轨道点击跳转与滑块拖拽）。
    pub fn vertical_scrollbar(&self, id: impl Into<ElementId>) -> AnyElement {
        self.vertical_scrollbar_styled(id, VerticalScrollbarStyle::DEFAULT)
    }

    /// 按指定轨道与滑块几何参数生成浮动纵向滑动条（供常规面板与紧凑下拉菜单共用）。
    pub fn vertical_scrollbar_styled(
        &self,
        id: impl Into<ElementId>,
        style: VerticalScrollbarStyle,
    ) -> AnyElement {
        let me_hover = self.clone();
        let me_down = self.clone();
        let me_paint = self.clone();

        div()
            .id(id)
            .absolute()
            .top(px(style.top))
            .bottom(px(style.bottom))
            .right(px(style.track_right))
            .w(px(style.track_width))
            .when(self.has_overflow(), |el| el.cursor(CursorStyle::Arrow))
            .on_hover(move |&hovered, window, _| {
                let mut sb = me_hover.scrollbar.borrow_mut();
                if sb.hovered != hovered {
                    sb.hovered = hovered;
                    window.refresh();
                }
            })
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                if me_down.handle_scrollbar_mouse_down(event, window) {
                    cx.stop_propagation();
                }
            })
            .child(
                canvas(
                    {
                        let scrollbar = self.scrollbar.clone();
                        move |bounds, _, _| {
                            scrollbar.borrow_mut().track_bounds = Some(bounds);
                            bounds
                        }
                    },
                    move |bounds, _, window, cx| {
                        let is_dragging = me_paint.scrollbar.borrow().drag.is_some();
                        if is_dragging {
                            let current_view = window.current_view();
                            let me_move = me_paint.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Capture {
                                    return;
                                }
                                let mut sb = me_move.scrollbar.borrow_mut();
                                let Some(drag) = sb.drag.as_ref() else {
                                    return;
                                };
                                if event.pressed_button != Some(MouseButton::Left) {
                                    sb.drag = None;
                                    cx.notify(current_view);
                                    return;
                                }
                                let next_y = drag.scroll_y_for_mouse(event.position.y);
                                drop(sb);
                                me_move.set_scroll_y(next_y);
                                cx.notify(current_view);
                            });
                            let me_up = me_paint.clone();
                            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                if phase == DispatchPhase::Capture
                                    && event.button == MouseButton::Left
                                    && me_up.scrollbar.borrow_mut().drag.take().is_some()
                                {
                                    cx.notify(current_view);
                                    cx.stop_propagation();
                                }
                            });
                        }

                        let Some(m) =
                            me_paint.current_scrollbar_metrics(f32::from(bounds.size.height))
                        else {
                            return;
                        };
                        let theme = *cx.theme();
                        let active = {
                            let sb = me_paint.scrollbar.borrow();
                            sb.hovered || sb.drag.is_some()
                        };
                        let (bar_w, right_inset) = if active {
                            (style.active_width, style.active_right_inset)
                        } else {
                            (style.idle_width, style.idle_right_inset)
                        };
                        let x = bounds.right() - px(bar_w + right_inset);
                        let y = bounds.top() + px(m.thumb_top);
                        let alpha = if active { 0.56 } else { 0.34 };
                        let color = fade(theme.text.muted, alpha);
                        window.paint_quad(quad(
                            Bounds::new(point(x, y), size(px(bar_w), px(m.thumb_height))),
                            Corners::all(px(bar_w * 0.5)),
                            color,
                            Edges::default(),
                            transparent_black(),
                            BorderStyle::default(),
                        ));
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}

/// 根据视口宽度、最大可滚动距离、当前滚动位置与轨道宽度计算横向圆角滚动条滑块几何参数。
pub fn compute_horizontal_scrollbar_metrics(
    viewport_w: f32,
    max_scroll: f32,
    scroll_x: f32,
    track_w: f32,
) -> Option<ScrollbarMetrics> {
    compute_scrollbar_metrics(viewport_w, max_scroll, scroll_x, track_w)
}

#[derive(Clone, Debug)]
struct HorizontalScrollbarDrag {
    start_mouse_x: Pixels,
    start_scroll_x: f32,
    track_width: f32,
    thumb_width: f32,
    max_scroll: f32,
}

impl HorizontalScrollbarDrag {
    fn scroll_x_for_mouse(&self, mouse_x: Pixels) -> f32 {
        let travel = (self.track_width - self.thumb_width).max(1.0);
        let delta_x = f32::from(mouse_x - self.start_mouse_x);
        (self.start_scroll_x + delta_x * (self.max_scroll / travel)).clamp(0.0, self.max_scroll)
    }
}

/// 可复用横向圆角滚动条的交互状态（悬停高亮、拖拽与轨道边界）。
#[derive(Debug, Default)]
pub struct HorizontalScrollbarState {
    hovered: bool,
    drag: Option<HorizontalScrollbarDrag>,
    track_bounds: Option<Bounds<Pixels>>,
}

/// 生成左右两侧 `24px` 渐隐过渡遮罩元素（按当前滚动位置动态调节不透明度，贴合容器圆角）。
#[allow(clippy::too_many_arguments)]
pub fn render_horizontal_edge_fades(
    scroll_x: f32,
    max_scroll: f32,
    edge_bg: Rgba,
    corner_radius: f32,
    top_inset: f32,
    bottom_inset: f32,
    top_round: bool,
    bottom_round: bool,
) -> Vec<AnyElement> {
    if max_scroll <= 0.5 {
        return Vec::new();
    }
    let scrolled = scroll_x.clamp(0.0, max_scroll);
    let left_alpha = (scrolled / OVERFLOW_FADE_W).clamp(0.0, 1.0);
    let right_alpha = ((max_scroll - scrolled) / OVERFLOW_FADE_W).clamp(0.0, 1.0);
    let mut out = Vec::with_capacity(2);
    if left_alpha > 0.01 {
        out.push(
            div()
                .absolute()
                .top(px(top_inset))
                .bottom(px(bottom_inset))
                .left(px(1.))
                .w(px(OVERFLOW_FADE_W))
                .when(top_round && corner_radius > 0.0, |el| {
                    el.rounded_tl(px(corner_radius))
                })
                .when(bottom_round && corner_radius > 0.0, |el| {
                    el.rounded_bl(px(corner_radius))
                })
                .bg(linear_gradient(
                    90.,
                    linear_color_stop(fade(edge_bg, left_alpha), 0.),
                    linear_color_stop(fade(edge_bg, 0.), 1.),
                ))
                .into_any_element(),
        );
    }
    if right_alpha > 0.01 {
        out.push(
            div()
                .absolute()
                .top(px(top_inset))
                .bottom(px(bottom_inset))
                .right(px(1.))
                .w(px(OVERFLOW_FADE_W))
                .when(top_round && corner_radius > 0.0, |el| {
                    el.rounded_tr(px(corner_radius))
                })
                .when(bottom_round && corner_radius > 0.0, |el| {
                    el.rounded_br(px(corner_radius))
                })
                .bg(linear_gradient(
                    270.,
                    linear_color_stop(fade(edge_bg, right_alpha), 0.),
                    linear_color_stop(fade(edge_bg, 0.), 1.),
                ))
                .into_any_element(),
        );
    }
    out
}

/// 生成贴附在可横向滚动容器内部底边的圆角药丸滑块（支持悬停变粗高亮、点轨道跳转与滑块拖拽）。
#[allow(clippy::too_many_arguments)]
pub fn horizontal_scrollbar(
    id: impl Into<ElementId>,
    scroll: ScrollHandle,
    state: Rc<RefCell<HorizontalScrollbarState>>,
    bottom_inset: f32,
    side_inset: f32,
    max_scroll_override: Option<f32>,
    on_scroll: Option<Rc<dyn Fn(Pixels, &mut App)>>,
) -> AnyElement {
    build_horizontal_scrollbar(
        id,
        scroll,
        state,
        false,
        0.0,
        bottom_inset,
        side_inset,
        max_scroll_override,
        on_scroll,
    )
}

/// 生成位于容器底边框**外部下方**的流式圆角横向滑动条（垂直居中于 12px 命中轨道，不占用表内空间）。
#[allow(clippy::too_many_arguments)]
pub fn external_horizontal_scrollbar(
    id: impl Into<ElementId>,
    scroll: ScrollHandle,
    state: Rc<RefCell<HorizontalScrollbarState>>,
    top_gap: f32,
    side_inset: f32,
    max_scroll_override: Option<f32>,
    on_scroll: Option<Rc<dyn Fn(Pixels, &mut App)>>,
) -> AnyElement {
    build_horizontal_scrollbar(
        id,
        scroll,
        state,
        true,
        top_gap,
        0.0,
        side_inset,
        max_scroll_override,
        on_scroll,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_horizontal_scrollbar(
    id: impl Into<ElementId>,
    scroll: ScrollHandle,
    state: Rc<RefCell<HorizontalScrollbarState>>,
    external: bool,
    top_gap: f32,
    bottom_inset: f32,
    side_inset: f32,
    max_scroll_override: Option<f32>,
    on_scroll: Option<Rc<dyn Fn(Pixels, &mut App)>>,
) -> AnyElement {
    let read_metrics = |scroll: &ScrollHandle,
                        state: &HorizontalScrollbarState,
                        max_override: Option<f32>|
     -> Option<ScrollbarMetrics> {
        let track = state.track_bounds?;
        let track_w = f32::from(track.size.width);
        let vp_w = f32::from(scroll.bounds().size.width).max(track_w);
        let max_scroll = max_override.unwrap_or_else(|| f32::from(scroll.max_offset().width));
        let scroll_x = f32::from(-scroll.offset().x).max(0.0);
        compute_horizontal_scrollbar_metrics(vp_w, max_scroll, scroll_x, track_w)
    };

    let apply_scroll = |scroll: &ScrollHandle,
                        next_scroll_x: f32,
                        on_scroll: &Option<Rc<dyn Fn(Pixels, &mut App)>>,
                        cx: &mut App| {
        let next_offset_x = px(-next_scroll_x);
        let cur = scroll.offset();
        scroll.set_offset(point(next_offset_x, cur.y));
        if let Some(cb) = on_scroll {
            cb(next_offset_x, cx);
        }
    };

    let st_hover = state.clone();
    let st_down = state.clone();
    let st_track = state.clone();
    let st_paint = state.clone();
    let scroll_down = scroll.clone();
    let scroll_paint = scroll.clone();
    let cb_down = on_scroll.clone();
    let cb_paint = on_scroll.clone();

    let base = if external {
        div()
            .id(id)
            .w_full()
            .mt(px(top_gap))
            .px(px(side_inset))
            .h(px(12.))
    } else {
        div()
            .id(id)
            .absolute()
            .left(px(side_inset))
            .right(px(side_inset))
            .bottom(px(bottom_inset))
            .h(px(12.))
    };

    base
        .cursor(CursorStyle::Arrow)
        .on_hover(move |&hovered, window, _| {
            let mut sb = st_hover.borrow_mut();
            if sb.hovered != hovered {
                sb.hovered = hovered;
                window.refresh();
            }
        })
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            let Some(m) = read_metrics(&scroll_down, &st_down.borrow(), max_scroll_override) else {
                return;
            };
            let track_bounds = match st_down.borrow().track_bounds {
                Some(b) => b,
                None => return,
            };
            let click_x = f32::from(event.position.x - track_bounds.left());
            let in_thumb = click_x >= m.thumb_top && click_x <= m.thumb_top + m.thumb_height;
            let start_scroll = if in_thumb {
                m.scroll_y
            } else {
                let travel = (m.track_height - m.thumb_height).max(1.0);
                let target_thumb = (click_x - m.thumb_height * 0.5).clamp(0.0, travel);
                let next_x = (target_thumb / travel) * m.max_scroll;
                apply_scroll(&scroll_down, next_x, &cb_down, cx);
                window.refresh();
                next_x
            };
            st_down.borrow_mut().drag = Some(HorizontalScrollbarDrag {
                start_mouse_x: event.position.x,
                start_scroll_x: start_scroll,
                track_width: m.track_height,
                thumb_width: m.thumb_height,
                max_scroll: m.max_scroll,
            });
        })
        .child(
            canvas(
                move |bounds, _, _| {
                    st_track.borrow_mut().track_bounds = Some(bounds);
                    bounds
                },
                move |bounds, _, window, cx| {
                    let is_dragging = st_paint.borrow().drag.is_some();
                    if is_dragging {
                        let current_view = window.current_view();
                        let st_move = st_paint.clone();
                        let scroll_move = scroll_paint.clone();
                        let cb_move = cb_paint.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            let next_x = {
                                let mut sb = st_move.borrow_mut();
                                let Some(drag) = sb.drag.as_ref() else {
                                    return;
                                };
                                if event.pressed_button != Some(MouseButton::Left) {
                                    sb.drag = None;
                                    cx.notify(current_view);
                                    return;
                                }
                                drag.scroll_x_for_mouse(event.position.x)
                            };
                            apply_scroll(&scroll_move, next_x, &cb_move, cx);
                            cx.notify(current_view);
                        });
                        let st_up = st_paint.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture
                                && event.button == MouseButton::Left
                                && st_up.borrow_mut().drag.take().is_some()
                            {
                                cx.notify(current_view);
                                cx.stop_propagation();
                            }
                        });
                    }

                    let track_w = f32::from(bounds.size.width);
                    let vp_w = f32::from(scroll_paint.bounds().size.width).max(track_w);
                    let max_scroll = max_scroll_override
                        .unwrap_or_else(|| f32::from(scroll_paint.max_offset().width));
                    let scroll_x = f32::from(-scroll_paint.offset().x).max(0.0);
                    let Some(m) =
                        compute_horizontal_scrollbar_metrics(vp_w, max_scroll, scroll_x, track_w)
                    else {
                        return;
                    };
                    let theme = *cx.theme();
                    let active = {
                        let sb = st_paint.borrow();
                        sb.hovered || sb.drag.is_some()
                    };
                    let bar_h = if active { 7.0 } else { 5.0 };
                    let x = bounds.left() + px(m.thumb_top);
                    let y = if external {
                        bounds.top() + (bounds.size.height - px(bar_h)) * 0.5
                    } else {
                        bounds.bottom() - px(bar_h + 1.0)
                    };
                    let alpha = if active { 0.56 } else { 0.34 };
                    let color = fade(theme.text.muted, alpha);
                    window.paint_quad(quad(
                        Bounds::new(point(x, y), size(px(m.thumb_height), px(bar_h))),
                        Corners::all(px(bar_h * 0.5)),
                        color,
                        Edges::default(),
                        transparent_black(),
                        BorderStyle::default(),
                    ));
                },
            )
            .size_full(),
        )
        .into_any_element()
}

/// 将可滚动列表体包裹在 `.relative()` 壳中并挂载 Capture 阶段平滑滚轮捕获层。
pub fn smooth_scroll_box(container: impl IntoElement, scroll: &SmoothScrollHandle) -> gpui::Div {
    div()
        .relative()
        .w_full()
        .child(container)
        .child(scroll.capture_wheel())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discrete_wheel_uses_browser_step_and_settles_without_overshoot() {
        let t0 = Instant::now();
        let mut scroller = SmoothScroller::default();
        let outcome = scroller.ingest_wheel(ScrollDelta::Lines(point(0.0, -3.0)), t0);
        assert_eq!(outcome, WheelOutcome::Smooth);
        assert!(scroller.is_active());
        assert_eq!(scroller.direction(), 1.0);

        let mut moved = 0.0f32;
        let mut now = t0;
        for _ in 0..24 {
            now += Duration::from_millis(16);
            if let Some(step) = scroller.step(now) {
                assert!(step > 0.0, "不应向反方向回退或过冲: step={step}");
                moved += step;
            }
            if !scroller.is_active() {
                break;
            }
        }
        assert!(!scroller.is_active(), "应在约 200ms 内完成收敛");
        assert!(
            (moved - 96.0).abs() < 1e-3,
            "总位移应精确等于 3 行 * 32px = 96px，实际={moved}"
        );
    }

    #[test]
    fn opposite_wheel_cancels_remainder_and_reverses_immediately() {
        let t0 = Instant::now();
        let mut scroller = SmoothScroller::default();
        assert_eq!(
            scroller.ingest_wheel(ScrollDelta::Lines(point(0.0, -3.0)), t0),
            WheelOutcome::Smooth
        );
        let first_step = scroller.step(t0 + Duration::from_millis(16)).unwrap();
        assert!(first_step > 0.0 && first_step < 96.0);

        let t1 = t0 + Duration::from_millis(24);
        assert_eq!(
            scroller.ingest_wheel(ScrollDelta::Lines(point(0.0, 3.0)), t1),
            WheelOutcome::Smooth
        );
        assert_eq!(scroller.direction(), -1.0);
        let rev_step = scroller.step(t1 + Duration::from_millis(16)).unwrap();
        assert!(rev_step < 0.0, "反向滚动必须立即反向推进");
    }

    #[test]
    fn same_direction_wheel_accumulates_for_fast_scroll() {
        let t0 = Instant::now();
        let mut scroller = SmoothScroller::default();
        scroller.ingest_wheel(ScrollDelta::Lines(point(0.0, -3.0)), t0);
        scroller.ingest_wheel(
            ScrollDelta::Lines(point(0.0, -3.0)),
            t0 + Duration::from_millis(10),
        );
        let mut total = 0.0;
        let mut now = t0;
        for _ in 0..30 {
            now += Duration::from_millis(16);
            if let Some(step) = scroller.step(now) {
                total += step;
            }
            if !scroller.is_active() {
                break;
            }
        }
        assert!((total - 192.0).abs() < 1e-3);
    }

    #[test]
    fn precise_touchpad_and_horizontal_wheel_are_classified_properly() {
        let t0 = Instant::now();
        let mut scroller = SmoothScroller::default();

        // 纯横向滚轮不拦截
        assert_eq!(
            scroller.ingest_wheel(ScrollDelta::Lines(point(-3.0, 0.0)), t0),
            WheelOutcome::Ignore
        );
        assert_eq!(
            scroller.ingest_wheel(ScrollDelta::Pixels(point(px(24.0), px(0.0))), t0),
            WheelOutcome::Ignore
        );

        // 精密触控板分数增量直通
        assert_eq!(
            scroller.ingest_wheel(ScrollDelta::Lines(point(0.0, -0.35)), t0),
            WheelOutcome::Direct(7.0)
        );
        assert!(!scroller.is_active());

        // 180ms 宽限期内偶发整数增量仍保持直通
        assert_eq!(
            scroller.ingest_wheel(
                ScrollDelta::Lines(point(0.0, -1.0)),
                t0 + Duration::from_millis(50)
            ),
            WheelOutcome::Direct(20.0)
        );

        // 超过宽限期后的离散鼠标整数增量恢复平滑
        assert_eq!(
            scroller.ingest_wheel(
                ScrollDelta::Lines(point(0.0, -3.0)),
                t0 + Duration::from_millis(260)
            ),
            WheelOutcome::Smooth
        );
    }

    #[test]
    fn frame_rate_independence_matches_between_60hz_and_120hz() {
        let t0 = Instant::now();
        let mut s60 = SmoothScroller::default();
        let mut s120 = SmoothScroller::default();
        s60.ingest_wheel(ScrollDelta::Lines(point(0.0, -3.0)), t0);
        s120.ingest_wheel(ScrollDelta::Lines(point(0.0, -3.0)), t0);

        let mut moved60 = 0.0f32;
        for i in 1..=3 {
            if let Some(d) = s60.step(t0 + Duration::from_micros(i * 16_666)) {
                moved60 += d;
            }
        }

        let mut moved120 = 0.0f32;
        for i in 1..=6 {
            if let Some(d) = s120.step(t0 + Duration::from_micros(i * 8_333)) {
                moved120 += d;
            }
        }
        assert!(
            (moved60 - moved120).abs() < 0.2,
            "60Hz={moved60}, 120Hz={moved120}"
        );
    }

    #[test]
    fn scrollbar_metrics_and_drag_clamp_correctly() {
        assert_eq!(compute_scrollbar_metrics(600., 0., 0., 560.), None);
        assert_eq!(compute_scrollbar_metrics(600., 1., 0., 560.), None);

        let mid = compute_scrollbar_metrics(600., 600., 300., 560.).unwrap();
        assert!((mid.thumb_height - 280.).abs() < 0.01);
        assert!((mid.thumb_top - 140.).abs() < 0.01);

        let tiny = compute_scrollbar_metrics(500., 50_000., 50_000., 460.).unwrap();
        assert_eq!(tiny.thumb_height, SCROLLBAR_MIN_THUMB);
        assert!((tiny.thumb_top - (460. - SCROLLBAR_MIN_THUMB)).abs() < 0.01);

        let drag = ScrollbarDrag {
            start_mouse_y: px(100.),
            start_scroll_y: 300.,
            track_height: 560.,
            thumb_height: 280.,
            max_scroll: 600.,
        };
        assert!((drag.scroll_y_for_mouse(px(240.)) - 600.).abs() < 0.01);
        assert!((drag.scroll_y_for_mouse(px(-200.))).abs() < 0.01);
    }
}
