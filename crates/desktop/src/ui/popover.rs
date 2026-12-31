//! 通用视口避让延迟浮层定位锚点（合并原 LangPopupPin / FloatingToolbarPin / SettingsDropdownPin）。

use gpui::{
    AnyElement, App, Bounds, Display, Edges, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Length, Pixels, Point, Position, Size, Style,
    Window, point, px,
};

use crate::ui::theme::metrics;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverPlacement {
    Above,
    Below,
    AutoFlip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverAlign {
    Start,
    End,
}

/// 统一绘制层作用域：通过 `window.paint_layer` 让子树内所有图元共享同一个 GPUI `BoundsTree`
/// 绘制层级 `K`，严格高于先前所有已绘制内容与阴影，并保证同一层内各浮层的阴影
///（`Shadow`）统一位于各浮层背景、边框与文字（`Quad` / `MonochromeSprite`）之下、互不遮挡。
pub fn elevate_layer(child: impl IntoElement) -> ElevateLayer {
    ElevateLayer {
        child: Some(child.into_any_element()),
    }
}

pub struct ElevateLayer {
    child: Option<AnyElement>,
}

impl Element for ElevateLayer {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let layout_id = self.child.as_mut().unwrap().request_layout(window, cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.as_mut().unwrap().prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        window.paint_layer(viewport, |window| {
            if let Some(child) = self.child.as_mut() {
                child.paint(window, cx);
            }
        });
    }
}

impl IntoElement for ElevateLayer {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// 使用 GPUI `window.defer_draw` 脱离外层裁剪并自动避让标题栏、状态栏与屏幕边缘。
pub struct DeferredPopoverPin {
    child: Option<AnyElement>,
    placement: PopoverPlacement,
    align: PopoverAlign,
    gap: f32,
    bottom_margin: f32,
    priority: usize,
    match_anchor_width: bool,
    anchor_height: Option<f32>,
    fill_anchor: bool,
}

impl DeferredPopoverPin {
    pub fn new(child: impl IntoElement) -> Self {
        Self {
            child: Some(elevate_layer(child).into_any_element()),
            placement: PopoverPlacement::AutoFlip,
            align: PopoverAlign::Start,
            gap: 4.,
            bottom_margin: 8.,
            priority: 2,
            match_anchor_width: false,
            anchor_height: None,
            fill_anchor: false,
        }
    }

    pub fn placement(mut self, placement: PopoverPlacement) -> Self {
        self.placement = placement;
        self
    }

    pub fn align(mut self, align: PopoverAlign) -> Self {
        self.align = align;
        self
    }

    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    pub fn bottom_margin(mut self, margin: f32) -> Self {
        self.bottom_margin = margin;
        self
    }

    pub fn priority(mut self, priority: usize) -> Self {
        self.priority = priority;
        self
    }

    pub fn match_anchor_width(mut self, height: f32) -> Self {
        self.match_anchor_width = true;
        self.anchor_height = Some(height);
        self
    }

    /// 将锚点铺满最近的定位父容器，使浮层能同时使用锚点的上、下、左、右边界。
    pub fn fill_anchor(mut self) -> Self {
        self.fill_anchor = true;
        self
    }
}

impl Element for DeferredPopoverPin {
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
        let style = if self.fill_anchor {
            Style {
                position: Position::Absolute,
                inset: Edges {
                    top: px(0.).into(),
                    bottom: px(0.).into(),
                    left: px(0.).into(),
                    right: px(0.).into(),
                },
                size: Size {
                    width: Length::Auto,
                    height: Length::Auto,
                },
                ..Style::default()
            }
        } else if self.match_anchor_width {
            Style {
                position: Position::Absolute,
                inset: Edges {
                    top: px(0.).into(),
                    bottom: Length::Auto,
                    left: px(0.).into(),
                    right: px(0.).into(),
                },
                size: Size {
                    width: Length::Auto,
                    height: px(self.anchor_height.unwrap_or(metrics::FIELD_H)).into(),
                },
                ..Style::default()
            }
        } else {
            Style {
                position: Position::Absolute,
                ..Style::default()
            }
        };
        let content_node = if self.fill_anchor {
            // 脱离锚点窄宽约束，让浮层按自身固有内容尺寸布局，避免被窄触发按钮挤压宽度。
            window.request_layout(
                Style {
                    position: Position::Absolute,
                    display: Display::Flex,
                    ..Style::default()
                },
                [child_layout],
                cx,
            )
        } else {
            child_layout
        };
        let layout_id = window.request_layout(style, [content_node], cx);
        (layout_id, child_layout)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(child) = self.child.take() else {
            return;
        };
        let child_bounds = window.layout_bounds(*child_layout);
        let viewport = window.viewport_size();
        let offset = popover_origin(
            bounds,
            child_bounds.size,
            viewport,
            self.placement,
            self.align,
            self.gap,
            self.bottom_margin,
        );
        window.defer_draw(
            child,
            offset - child_bounds.origin + window.element_offset(),
            self.priority,
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

impl IntoElement for DeferredPopoverPin {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// 根据锚点边界、浮层尺寸与视口计算浮层左上角坐标（右/下优先，自动翻转并夹紧到视口内）。
pub(crate) fn popover_origin(
    anchor: Bounds<Pixels>,
    child_size: Size<Pixels>,
    viewport: Size<Pixels>,
    placement: PopoverPlacement,
    align: PopoverAlign,
    gap: f32,
    bottom_margin: f32,
) -> Point<Pixels> {
    let top_limit = px(metrics::TITLEBAR_H + 8.);
    let bottom_limit = (viewport.height - px(bottom_margin)).max(top_limit);
    let right_limit = (viewport.width - px(10.)).max(px(10.));
    let gap = px(gap);

    let mut desired_x = match align {
        PopoverAlign::Start => anchor.origin.x,
        PopoverAlign::End => (anchor.right() - child_size.width).max(px(8.)),
    };
    if desired_x + child_size.width > right_limit {
        desired_x = (right_limit - child_size.width).max(px(8.));
    }
    if desired_x < px(8.) {
        desired_x = px(8.);
    }

    let below_y = anchor.bottom() + gap;
    let above_y = anchor.origin.y - child_size.height - gap;
    let mut desired_y = match placement {
        PopoverPlacement::Below => below_y,
        PopoverPlacement::Above => above_y,
        PopoverPlacement::AutoFlip => {
            if below_y + child_size.height <= bottom_limit {
                below_y
            } else {
                above_y
            }
        }
    };

    if desired_y < top_limit {
        desired_y = top_limit;
    }
    if desired_y + child_size.height > bottom_limit {
        desired_y = (bottom_limit - child_size.height).max(top_limit);
    }

    point(desired_x.round(), desired_y.round())
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::{PopoverAlign, PopoverPlacement, popover_origin};

    const VIEWPORT: gpui::Size<gpui::Pixels> = gpui::Size {
        width: px(1000.),
        height: px(720.),
    };

    fn anchor(x: f32, y: f32, w: f32, h: f32) -> Bounds<gpui::Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn opens_below_and_right_aligned_to_anchor() {
        let origin = popover_origin(
            anchor(300., 100., 110., 24.),
            size(px(136.), px(60.)),
            VIEWPORT,
            PopoverPlacement::AutoFlip,
            PopoverAlign::End,
            4.,
            28.,
        );
        // 右边缘对齐输入框右侧，紧贴输入框下方 4px。
        assert_eq!(origin, point(px(274.), px(128.)));
    }

    #[test]
    fn clamps_to_right_viewport_edge() {
        let anchor_bounds = anchor(960., 100., 110., 24.);
        let origin = popover_origin(
            anchor_bounds,
            size(px(136.), px(60.)),
            VIEWPORT,
            PopoverPlacement::AutoFlip,
            PopoverAlign::End,
            4.,
            28.,
        );
        assert!(origin.x >= px(8.));
        assert!(origin.x + px(136.) <= px(990.));
        assert_eq!(origin.x, px(854.));
    }

    #[test]
    fn flips_above_when_below_has_no_room() {
        let origin = popover_origin(
            anchor(300., 660., 110., 24.),
            size(px(136.), px(60.)),
            VIEWPORT,
            PopoverPlacement::AutoFlip,
            PopoverAlign::End,
            4.,
            28.,
        );
        // 下方：688+4+60 > 692 放不下，翻到输入框上方。
        assert_eq!(origin.y, px(596.));
    }

    #[test]
    fn clamps_to_top_and_bottom_limits() {
        let top = popover_origin(
            anchor(300., 20., 110., 24.),
            size(px(136.), px(60.)),
            VIEWPORT,
            PopoverPlacement::AutoFlip,
            PopoverAlign::Start,
            4.,
            28.,
        );
        assert_eq!(top.y, px(48.));

        let bottom = popover_origin(
            anchor(300., 650., 110., 24.),
            size(px(136.), px(60.)),
            VIEWPORT,
            PopoverPlacement::Below,
            PopoverAlign::Start,
            4.,
            28.,
        );
        assert_eq!(bottom.y, px(632.));
    }

    #[test]
    fn end_aligned_wide_menu_on_narrow_anchor_aligns_right_edges() {
        // 模拟底部工具栏 28px 宽「更多」按钮上弹 228px 宽右对齐菜单。
        let origin = popover_origin(
            anchor(620., 660., 28., 26.),
            size(px(228.), px(280.)),
            VIEWPORT,
            PopoverPlacement::Above,
            PopoverAlign::End,
            8.,
            8.,
        );
        // 右缘对齐 620 + 28 = 648，左缘 648 - 228 = 420；上弹 660 - 280 - 8 = 372。
        assert_eq!(origin, point(px(420.), px(372.)));
    }
}
