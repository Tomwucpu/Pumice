//! 帧率无关的轻阻尼平滑滚动状态机与 GPUI Capture 阶段滚轮捕获封装。

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Element, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, IntoElement, ParentElement, Pixels, Refineable as _, ScrollDelta,
    ScrollHandle, ScrollWheelEvent, Style, StyleRefinement, Styled, Window, div, point, px,
};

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

/// 供普通 `Div::overflow_y_scroll()` 容器使用的平滑滚动句柄，封装 `ScrollHandle` 与 `SmoothScroller`。
#[derive(Clone, Debug, Default)]
pub struct SmoothScrollHandle {
    handle: ScrollHandle,
    scroller: Rc<RefCell<SmoothScroller>>,
}

impl SmoothScrollHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// 供 `.track_scroll(...)` 绑定的底层 `ScrollHandle`。
    pub fn handle(&self) -> &ScrollHandle {
        &self.handle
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

    /// 取消尚未完成的平滑滚动动画（如关闭/重开弹层时调用）。
    pub fn reset(&self) {
        self.scroller.borrow_mut().cancel();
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
}
