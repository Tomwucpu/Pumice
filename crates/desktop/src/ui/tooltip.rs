//! 全局主题感知 Tooltip 实体与 Typora 式锚定按钮定位系统。

use std::{
    cell::Cell,
    rc::Rc,
    time::Duration,
};

use gpui::{
    AnyElement, AnyView, App, AppContext, Bounds, Context, Div, Element, ElementId, Entity,
    Global, GlobalElementId, InspectorElementId, InteractiveElement, IntoElement, LayoutId,
    MouseButton, ParentElement, Point, Position, Render, SharedString, Size, Stateful,
    StatefulInteractiveElement, Style, Styled, Task, Window, canvas, div, point, px,
};

use crate::ui::theme::{ActiveTheme, Theme};

const TOOLTIP_SHOW_DELAY_MS: u64 = 450;
const TIP_GAP_PX: f32 = 4.0;
const TIP_EDGE_MARGIN_PX: f32 = 6.0;

pub struct Tip {
    text: SharedString,
}

impl Tip {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self { text: text.into() }
    }
}

fn render_tip_box(text: SharedString, theme: &Theme) -> Div {
    div()
        .px(px(8.))
        .py(px(6.))
        .rounded(px(5.))
        .bg(theme.overlay.tip_bg)
        .text_color(theme.overlay.tip_fg)
        .text_size(px(11.5))
        .whitespace_nowrap()
        .child(text)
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
    active_id: Option<ElementId>,
    text: SharedString,
    anchor: Cell<Bounds<gpui::Pixels>>,
    visible: bool,
    timer: Option<Task<()>>,
    render_gen: Cell<u64>,
    seen_gen: Cell<u64>,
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
    fn enter(
        &mut self,
        id: ElementId,
        text: SharedString,
        bounds: Bounds<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return;
        }
        if self.active_id.as_ref() == Some(&id) && (self.visible || self.timer.is_some()) {
            self.anchor.set(bounds);
            self.seen_gen.set(self.render_gen.get());
            return;
        }
        let was_visible = self.visible;
        self.active_id = Some(id);
        self.text = text;
        self.anchor.set(bounds);
        self.seen_gen.set(self.render_gen.get());
        self.timer.take();
        self.visible = false;
        if was_visible {
            cx.refresh_windows();
        }
        self.timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TOOLTIP_SHOW_DELAY_MS))
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.active_id.is_some() {
                    this.visible = true;
                    cx.refresh_windows();
                }
            });
        }));
    }

    fn leave(&mut self, id: &ElementId, cx: &mut Context<Self>) {
        if self.active_id.as_ref() != Some(id) {
            return;
        }
        self.clear(cx);
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.clear(cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        let was_visible = self.visible;
        self.timer.take();
        self.active_id = None;
        self.visible = false;
        if was_visible {
            cx.refresh_windows();
        }
    }
}

/// 立即隐藏当前显示的按钮提示（窗口失活或切换视图时调用）。
pub fn dismiss_tooltip(cx: &mut App) {
    if let Some(entity) = cx.try_global::<TooltipGlobal>().map(|g| g.0.clone()) {
        entity.update(cx, |ctrl, cx| ctrl.dismiss(cx));
    }
}

/// 为按钮附加 Typora 式锚定悬浮提示（不阻断鼠标按下/抬起冒泡，兼容窗口控制按钮）。
pub fn attach_anchored_tooltip(
    el: Stateful<Div>,
    id: ElementId,
    text: SharedString,
    cx: &mut App,
) -> Stateful<Div> {
    let controller = ensure_controller(cx);
    let bounds_cell = Rc::new(Cell::new(Bounds::default()));
    let prepaint_bounds = bounds_cell.clone();
    let prepaint_id = id.clone();
    let prepaint_ctrl = controller.clone();

    let hover_bounds = bounds_cell;
    let hover_id = id;
    let hover_ctrl = controller.clone();
    let click_ctrl = controller;

    el.child(
        canvas(
            move |bounds, _, cx| {
                prepaint_bounds.set(bounds);
                let ctrl = prepaint_ctrl.read(cx);
                if ctrl.active_id.as_ref() == Some(&prepaint_id) {
                    ctrl.anchor.set(bounds);
                    ctrl.seen_gen.set(ctrl.render_gen.get());
                }
            },
            |_, _, _, _| (),
        )
        .absolute()
        .inset_0(),
    )
    .on_hover(move |&hovered, _, cx| {
        let id = hover_id.clone();
        let text = text.clone();
        let bounds = hover_bounds.get();
        hover_ctrl.update(cx, |ctrl, cx| {
            if hovered {
                ctrl.enter(id, text, bounds, cx);
            } else {
                ctrl.leave(&id, cx);
            }
        });
    })
    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
        click_ctrl.update(cx, |ctrl, cx| ctrl.dismiss(cx));
    })
}

/// 按 Typora `#ty-tooltip` 规则计算提示框左上角坐标：
/// 上半屏锚定在按钮正下方居中、下半屏在正上方居中，贴近左右边缘自动收拢留白。
pub fn compute_tooltip_origin(
    anchor: Bounds<gpui::Pixels>,
    tip_size: Size<gpui::Pixels>,
    viewport: Size<gpui::Pixels>,
) -> Point<gpui::Pixels> {
    let gap = px(TIP_GAP_PX);
    let margin = px(TIP_EDGE_MARGIN_PX);

    let max_x = (viewport.width - tip_size.width - margin).max(margin);
    let desired_x = anchor.center().x - tip_size.width * 0.5;
    let x = desired_x.clamp(margin, max_x);

    let max_y = (viewport.height - tip_size.height - margin).max(margin);
    let desired_y = if anchor.center().y <= viewport.height * 0.5 {
        anchor.bottom() + gap
    } else {
        anchor.top() - tip_size.height - gap
    };
    let y = desired_y.clamp(margin, max_y);

    point(x.round(), y.round())
}

struct AnchoredTipOverlay {
    child: Option<AnyElement>,
    controller: Entity<TooltipController>,
}

impl Element for AnchoredTipOverlay {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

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
        let child_layout = self.child.as_mut().unwrap().request_layout(window, cx);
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
    ) {
        let Some(child) = self.child.take() else {
            return;
        };
        let ctrl = self.controller.read(cx);
        if !ctrl.visible || ctrl.seen_gen.get() != ctrl.render_gen.get() {
            return;
        }
        let anchor = ctrl.anchor.get();
        if anchor.size.width <= px(0.) || anchor.size.height <= px(0.) {
            return;
        }
        let child_bounds = window.layout_bounds(*child_layout);
        let origin = compute_tooltip_origin(anchor, child_bounds.size, window.viewport_size());
        window.defer_draw(
            child,
            origin - child_bounds.origin + window.element_offset(),
            10,
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<gpui::Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

impl IntoElement for AnchoredTipOverlay {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// 在根容器渲染当前激活的按钮锚定提示（由 `Workspace::render` 最末层调用）。
pub fn render_active_tooltip(cx: &App) -> Option<AnyElement> {
    let controller = cx.try_global::<TooltipGlobal>()?.0.clone();
    let ctrl = controller.read(cx);
    let next_gen = ctrl.render_gen.get().wrapping_add(1);
    ctrl.render_gen.set(next_gen);

    if !ctrl.visible {
        return None;
    }
    let text = ctrl.text.clone();
    Some(
        AnchoredTipOverlay {
            child: Some(render_tip_box(text, cx.theme()).into_any_element()),
            controller,
        }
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
}
