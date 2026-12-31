//! 全局主题感知 Tooltip 实体与 Typora 式锚定按钮定位系统。

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    AnyElement, AnyView, App, AppContext, Bounds, Context, DispatchPhase, Div, Element, ElementId,
    Entity, Global, GlobalElementId, HitboxBehavior, HitboxId, InspectorElementId,
    InteractiveElement, IntoElement, LayoutId, MouseButton, MouseMoveEvent, ParentElement, Pixels,
    Point, Position, Render, SharedString, Size, Stateful, StatefulInteractiveElement, Style,
    Styled, Task, Window, WindowId, canvas, deferred, div, point, px,
};

use crate::ui::theme::{ActiveTheme, Theme};

const TOOLTIP_SHOW_DELAY_MS: u64 = 450;
const TOOLTIP_SIDE_SHOW_DELAY_MS: u64 = 250;
const TIP_GAP_PX: f32 = 4.0;
const TIP_SIDE_GAP_PX: f32 = 12.0;
const TIP_EDGE_MARGIN_PX: f32 = 6.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TooltipPlacement {
    /// 常规垂直锚定：上半屏在下方居中、下半屏在上方居中。
    #[default]
    Vertical,
    /// 侧栏条目右侧锚定：位于锚点右侧外缘、垂直居中，不遮挡上下相邻条目。
    Right,
}

pub struct Tip {
    text: SharedString,
}

impl Tip {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self { text: text.into() }
    }
}

const TOOLTIP_WRAP_THRESHOLD_COLS: usize = 48;
const TOOLTIP_MAX_W_PX: f32 = 420.0;

fn tooltip_should_wrap(text: &str) -> bool {
    let cols: usize = text
        .chars()
        .map(|ch| if ch.is_ascii() { 1 } else { 2 })
        .sum();
    cols > TOOLTIP_WRAP_THRESHOLD_COLS
}

fn render_tip_box(text: SharedString, theme: &Theme) -> Div {
    let wrap = tooltip_should_wrap(text.as_ref());
    let base = div()
        .px(px(8.))
        .py(px(6.))
        .rounded(px(5.))
        .bg(theme.overlay.tip_bg)
        .text_color(theme.overlay.tip_fg)
        .text_size(px(11.5));
    if wrap {
        base.max_w(px(TOOLTIP_MAX_W_PX))
            .line_height(px(16.5))
            .child(text)
    } else {
        base.whitespace_nowrap().child(text)
    }
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render_tip_box(self.text.clone(), cx.theme())
    }
}

/// 生成 `.tooltip(...)` 所需的构造闭包，自动从全局主题取色（供行内链接提示复用）。
pub fn tooltip_text(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| {
        let text = text.clone();
        cx.new(|_| Tip::new(text)).into()
    }
}

#[derive(Default)]
struct TooltipController {
    target: Option<TooltipTarget>,
    anchor: Cell<Option<TooltipAnchor>>,
    visible: bool,
    timer: Option<Task<()>>,
}

#[derive(Clone, PartialEq, Eq)]
struct TooltipTarget {
    window: WindowId,
    id: ElementId,
    text: SharedString,
    placement: TooltipPlacement,
}

impl TooltipTarget {
    fn belongs_to(&self, window: &Window) -> bool {
        self.window == window.window_handle().window_id()
    }
}

#[derive(Clone, Copy)]
struct TooltipAnchor {
    hitbox: HitboxId,
    bounds: Bounds<Pixels>,
}

impl TooltipAnchor {
    fn is_hovered(self, window: &Window) -> bool {
        // Win32 离窗只更新窗口悬停状态，光标位置可能仍停在窗口内的最后一点。
        window.is_window_hovered() && self.hitbox.is_hovered(window)
    }
}

struct TooltipGlobal(Entity<TooltipController>);

impl Global for TooltipGlobal {}

fn ensure_controller(cx: &mut App) -> Entity<TooltipController> {
    if let Some(global) = cx.try_global::<TooltipGlobal>() {
        return global.0.clone();
    }
    let entity = cx.new(|_| TooltipController::default());
    cx.set_global(TooltipGlobal(entity.clone()));
    entity
}

impl TooltipController {
    fn can_paint(&self, anchor_hovered: bool) -> bool {
        self.visible && anchor_hovered
    }

    fn enter(
        &mut self,
        target: TooltipTarget,
        anchor: TooltipAnchor,
        delay_ms: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !anchor.is_hovered(window) {
            return;
        }
        self.anchor.set(Some(anchor));
        if self.target.as_ref() == Some(&target) && (self.visible || self.timer.is_some()) {
            return;
        }
        let was_visible = self.visible;
        self.target = Some(target.clone());
        self.visible = false;
        if was_visible {
            cx.refresh_windows();
        }
        self.timer = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay_ms))
                .await;
            _ = weak.update_in(cx, |this, window, cx| {
                if this.target.as_ref() != Some(&target) {
                    return;
                }
                if this
                    .anchor
                    .get()
                    .is_some_and(|anchor| anchor.is_hovered(window))
                {
                    this.visible = true;
                    cx.refresh_windows();
                } else {
                    this.clear(cx);
                }
            });
        }));
    }

    fn leave(&mut self, target: &TooltipTarget, cx: &mut Context<Self>) {
        if self.target.as_ref() == Some(target) {
            self.clear(cx);
        }
    }

    fn unhovered(&self, window: &Window) -> bool {
        self.target
            .as_ref()
            .is_some_and(|target| target.belongs_to(window))
            && !self
                .anchor
                .get()
                .is_some_and(|anchor| anchor.is_hovered(window))
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        let was_visible = self.visible;
        self.timer.take();
        self.target = None;
        self.anchor.set(None);
        self.visible = false;
        if was_visible {
            cx.refresh_windows();
        }
    }
}

/// 立即隐藏当前显示的按钮提示（窗口失活或切换视图时调用）。
pub fn dismiss_tooltip(cx: &mut App) {
    if let Some(entity) = cx.try_global::<TooltipGlobal>().map(|g| g.0.clone()) {
        entity.update(cx, |ctrl, cx| ctrl.clear(cx));
    }
}

/// 为按钮附加 Typora 式锚定悬浮提示（不阻断鼠标按下/抬起冒泡，兼容窗口控制按钮）。
pub fn attach_anchored_tooltip(
    el: Stateful<Div>,
    id: ElementId,
    text: SharedString,
    cx: &mut App,
) -> Stateful<Div> {
    attach_anchored_tooltip_inner(
        el,
        id,
        text,
        TooltipPlacement::Vertical,
        TOOLTIP_SHOW_DELAY_MS,
        |_, _| true,
        cx,
    )
}

/// 为侧栏列表行附加右侧锚定悬浮提示，并允许在预绘期按实测尺寸按需启用（如仅在文本被截断时弹出）。
pub fn attach_anchored_tooltip_right_when(
    el: Stateful<Div>,
    id: ElementId,
    text: SharedString,
    should_show: impl Fn(Bounds<Pixels>, &Window) -> bool + 'static,
    cx: &mut App,
) -> Stateful<Div> {
    attach_anchored_tooltip_inner(
        el,
        id,
        text,
        TooltipPlacement::Right,
        TOOLTIP_SIDE_SHOW_DELAY_MS,
        should_show,
        cx,
    )
}

fn attach_anchored_tooltip_inner(
    el: Stateful<Div>,
    id: ElementId,
    text: SharedString,
    placement: TooltipPlacement,
    delay_ms: u64,
    should_show: impl Fn(Bounds<Pixels>, &Window) -> bool + 'static,
    cx: &mut App,
) -> Stateful<Div> {
    let controller = ensure_controller(cx);
    let anchor_cell = Rc::new(Cell::new(None));
    let prepaint_anchor = anchor_cell.clone();
    let prepaint_id = id.clone();
    let prepaint_text = text.clone();
    let prepaint_ctrl = controller.clone();

    let hover_ctrl = controller.clone();
    let click_ctrl = controller;

    el.child(
        canvas(
            move |bounds, window, cx| {
                let clipped = bounds.intersect(&window.content_mask().bounds);
                if clipped.is_empty() || !should_show(bounds, window) {
                    prepaint_anchor.set(None);
                    let ctrl = prepaint_ctrl.read(cx);
                    if ctrl.target.as_ref().is_some_and(|target| {
                        target.belongs_to(window)
                            && target.id == prepaint_id
                            && target.text == prepaint_text
                    }) {
                        ctrl.anchor.set(None);
                    }
                    return;
                }
                // GPUI 复用侧栏预绘缓存时会保留命中区，画布回调无需每帧重跑。
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal).id;
                let anchor = TooltipAnchor { hitbox, bounds };
                prepaint_anchor.set(Some(anchor));
                let ctrl = prepaint_ctrl.read(cx);
                if clipped.contains(&window.mouse_position())
                    && ctrl.target.as_ref().is_some_and(|target| {
                        target.belongs_to(window)
                            && target.id == prepaint_id
                            && target.text == prepaint_text
                    })
                {
                    ctrl.anchor.set(Some(anchor));
                }
            },
            |_, _, _, _| (),
        )
        .absolute()
        .inset_0(),
    )
    .on_hover(move |&hovered, window, cx| {
        let target = TooltipTarget {
            window: window.window_handle().window_id(),
            id: id.clone(),
            text: text.clone(),
            placement,
        };
        hover_ctrl.update(cx, |ctrl, cx| {
            if hovered {
                if let Some(anchor) = anchor_cell.get() {
                    ctrl.enter(target, anchor, delay_ms, window, cx);
                }
            } else {
                ctrl.leave(&target, cx);
            }
        });
    })
    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
        click_ctrl.update(cx, |ctrl, cx| ctrl.clear(cx));
    })
}

/// 按 Typora `#ty-tooltip` 规则计算提示框左上角坐标：
/// 上半屏锚定在按钮正下方居中、下半屏在正上方居中，贴近左右边缘自动收拢留白。
pub fn compute_tooltip_origin(
    anchor: Bounds<gpui::Pixels>,
    tip_size: Size<gpui::Pixels>,
    viewport: Size<gpui::Pixels>,
) -> Point<gpui::Pixels> {
    compute_tooltip_origin_with(anchor, tip_size, viewport, TooltipPlacement::Vertical)
}

/// 按指定锚定方向计算提示框左上角坐标。
pub fn compute_tooltip_origin_with(
    anchor: Bounds<gpui::Pixels>,
    tip_size: Size<gpui::Pixels>,
    viewport: Size<gpui::Pixels>,
    placement: TooltipPlacement,
) -> Point<gpui::Pixels> {
    let margin = px(TIP_EDGE_MARGIN_PX);
    let max_x = (viewport.width - tip_size.width - margin).max(margin);
    let max_y = (viewport.height - tip_size.height - margin).max(margin);

    let (desired_x, desired_y) = match placement {
        TooltipPlacement::Vertical => {
            let gap = px(TIP_GAP_PX);
            let x = anchor.center().x - tip_size.width * 0.5;
            let y = if anchor.center().y <= viewport.height * 0.5 {
                anchor.bottom() + gap
            } else {
                anchor.top() - tip_size.height - gap
            };
            (x, y)
        }
        TooltipPlacement::Right => {
            let x = anchor.right() + px(TIP_SIDE_GAP_PX);
            let y = anchor.center().y - tip_size.height * 0.5;
            (x, y)
        }
    };

    point(
        desired_x.clamp(margin, max_x).round(),
        desired_y.clamp(margin, max_y).round(),
    )
}

struct AnchoredTipOverlay {
    child: AnyElement,
    controller: Entity<TooltipController>,
}

impl Element for AnchoredTipOverlay {
    type RequestLayoutState = LayoutId;
    type PrepaintState = Option<TooltipAnchor>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let child_layout = self.child.request_layout(window, cx);
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        let layout_id = window.request_layout(style, [child_layout], cx);
        (layout_id, child_layout)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<gpui::Pixels>,
        child_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let ctrl = self.controller.read(cx);
        let anchor = ctrl.anchor.get()?;
        let placement = ctrl
            .target
            .as_ref()
            .map_or(TooltipPlacement::Vertical, |t| t.placement);
        let child_bounds = window.layout_bounds(*child_layout);
        let origin = compute_tooltip_origin_with(
            anchor.bounds,
            child_bounds.size,
            window.viewport_size(),
            placement,
        );
        self.child.prepaint_at(
            origin - child_bounds.origin + window.element_offset(),
            window,
            cx,
        );
        Some(anchor)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<gpui::Pixels>,
        _: &mut Self::RequestLayoutState,
        anchor: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let ctrl = self.controller.read(cx);
        // 本帧命中测试在预绘后才完成，此时才能识别已移除、遮挡或裁剪的锚点。
        if !ctrl.can_paint(anchor.is_some_and(|anchor| anchor.is_hovered(window))) {
            let controller = self.controller.clone();
            window.defer(cx, move |window, cx| {
                if controller.read(cx).unhovered(window) {
                    controller.update(cx, |ctrl, cx| ctrl.clear(cx));
                }
            });
            return;
        }
        self.child.paint(window, cx);

        // 先于其他控件的冒泡监听处理离开，避免快速移动时漏掉隐藏。
        let controller = self.controller.clone();
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture && controller.read(cx).unhovered(window) {
                controller.update(cx, |ctrl, cx| ctrl.clear(cx));
            }
        });
    }
}

impl IntoElement for AnchoredTipOverlay {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// 在根容器渲染当前激活的按钮锚定提示（由 `Workspace::render` 最末层调用）。
pub fn render_active_tooltip(window: &Window, cx: &App) -> Option<AnyElement> {
    let controller = cx.try_global::<TooltipGlobal>()?.0.clone();
    let ctrl = controller.read(cx);
    let target = ctrl.target.as_ref()?;
    if !ctrl.visible || !target.belongs_to(window) {
        return None;
    }
    Some(
        deferred(crate::ui::elevate_layer(AnchoredTipOverlay {
            child: render_tip_box(target.text.clone(), cx.theme()).into_any_element(),
            controller,
        }))
        .with_priority(10)
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::*;

    fn viewport() -> Size<gpui::Pixels> {
        size(px(1280.), px(820.))
    }

    #[test]
    fn cached_anchor_keeps_the_tip_while_still_hovered() {
        let tooltip = TooltipController {
            visible: true,
            ..Default::default()
        };
        // 缓存复用保留原命中区，重绘时不需要收到新的进入事件。
        assert!(tooltip.can_paint(true));
    }

    #[test]
    fn re_rendered_anchor_cannot_keep_a_tip_after_pointer_exit() {
        let tooltip = TooltipController {
            visible: true,
            ..Default::default()
        };
        assert!(!tooltip.can_paint(false));
    }

    #[test]
    fn top_center_button_places_tooltip_centered_below() {
        let anchor = Bounds::new(point(px(600.), px(0.)), size(px(28.), px(28.)));
        let tip = size(px(80.), px(26.));
        let origin = compute_tooltip_origin(anchor, tip, viewport());
        // anchor.center().x = 614 -> 614 - 40 = 574
        assert_eq!(origin.x, px(574.));
        assert_eq!(origin.y, px(28. + TIP_GAP_PX));
    }

    #[test]
    fn top_right_close_button_clamps_within_right_margin() {
        // 贴近最右侧的关闭按钮（x=1236..1280）
        let anchor = Bounds::new(point(px(1236.), px(0.)), size(px(44.), px(40.)));
        let tip = size(px(48.), px(26.));
        let origin = compute_tooltip_origin(anchor, tip, viewport());
        assert_eq!(origin.x, px(1280. - 48. - TIP_EDGE_MARGIN_PX));
        assert_eq!(origin.y, px(40. + TIP_GAP_PX));
    }

    #[test]
    fn top_left_button_clamps_within_left_margin() {
        let anchor = Bounds::new(point(px(10.), px(6.)), size(px(28.), px(28.)));
        let tip = size(px(120.), px(26.));
        let origin = compute_tooltip_origin(anchor, tip, viewport());
        assert_eq!(origin.x, px(TIP_EDGE_MARGIN_PX));
        assert_eq!(origin.y, px(34. + TIP_GAP_PX));
    }

    #[test]
    fn lower_half_button_places_tooltip_above_anchor() {
        let anchor = Bounds::new(point(px(500.), px(760.)), size(px(28.), px(28.)));
        let tip = size(px(90.), px(26.));
        let origin = compute_tooltip_origin(anchor, tip, viewport());
        assert_eq!(origin.x, px(514. - 45.));
        assert_eq!(origin.y, px(760. - 26. - TIP_GAP_PX));
    }

    #[test]
    fn tooltip_wraps_only_for_long_content() {
        assert!(!tooltip_should_wrap("切换侧边栏  Ctrl+Shift+L"));
        assert!(tooltip_should_wrap(
            "这是一个非常长的章节大纲标题，用来验证悬浮提示会在超过单行宽度时自动换行显示完整内容"
        ));
    }

    #[test]
    fn right_placement_anchors_outside_sidebar_and_vertically_centers() {
        let anchor = Bounds::new(point(px(8.), px(120.)), size(px(252.), px(27.)));
        let tip = size(px(300.), px(44.));
        let origin = compute_tooltip_origin_with(anchor, tip, viewport(), TooltipPlacement::Right);
        assert_eq!(origin.x, px(260. + TIP_SIDE_GAP_PX));
        // anchor.center().y = 133.5; 133.5 - 22.0 = 111.5 -> round = 112.0
        assert_eq!(origin.y, px(112.));
    }

    #[test]
    fn right_placement_clamps_within_narrow_viewport_and_top_edge() {
        let anchor = Bounds::new(point(px(8.), px(4.)), size(px(252.), px(27.)));
        let tip = size(px(360.), px(50.));
        let narrow = size(px(500.), px(400.));
        let origin = compute_tooltip_origin_with(anchor, tip, narrow, TooltipPlacement::Right);
        assert_eq!(origin.x, px(500. - 360. - TIP_EDGE_MARGIN_PX));
        assert_eq!(origin.y, px(TIP_EDGE_MARGIN_PX));
    }
}
