use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, Hsla, InspectorElementId, IntoElement,
    LayoutId, Pixels, Radians, SharedString, Style, TransformationMatrix, Window, px,
};

/// 图标资源的公开路径，与 `assets.rs` 中 `include_bytes!` 的键保持一致。
pub const SIDEBAR: &str = "icons/sidebar.svg";
pub const BACK: &str = "icons/back.svg";
pub const SUN: &str = "icons/sun.svg";
pub const MOON: &str = "icons/moon.svg";
pub const SETTINGS: &str = "icons/settings.svg";
pub const MINIMIZE: &str = "icons/minimize.svg";
pub const MAXIMIZE: &str = "icons/maximize.svg";
pub const CLOSE: &str = "icons/close.svg";
pub const SEARCH: &str = "icons/search.svg";
pub const ARROW_UP: &str = "icons/arrow-up.svg";
pub const ARROW_DOWN: &str = "icons/arrow-down.svg";
pub const CHEVRON_DOWN: &str = "icons/chevron-down.svg";
pub const CHEVRON_RIGHT: &str = "icons/chevron-right.svg";
pub const FOLDER: &str = "icons/folder.svg";
pub const FILE: &str = "icons/file.svg";
pub const OUTLINE: &str = "icons/outline.svg";
pub const MODE: &str = "icons/mode.svg";
pub const CHECK: &str = "icons/check.svg";
pub const ALIGN_LEFT: &str = "icons/align-left.svg";
pub const ALIGN_CENTER: &str = "icons/align-center.svg";
pub const ALIGN_RIGHT: &str = "icons/align-right.svg";
pub const GRIP_VERTICAL: &str = "icons/grip-vertical.svg";
pub const GRIP_HORIZONTAL: &str = "icons/grip-horizontal.svg";
pub const PLUS: &str = "icons/plus.svg";
pub const MORE_VERTICAL: &str = "icons/more-vertical.svg";
pub const FILE_TREE: &str = "icons/file-tree.svg";
pub const FILE_LIST: &str = "icons/file-list.svg";
pub const FOLDER_OPEN: &str = "icons/folder-open.svg";
pub const PIN: &str = "icons/pin.svg";
pub const TRASH: &str = "icons/trash.svg";
pub const REFRESH: &str = "icons/refresh.svg";
pub const FOLDER_GROUP: &str = "icons/folder-group.svg";
pub const SORT_NATURAL: &str = "icons/sort-natural.svg";
pub const SORT_ALPHA: &str = "icons/sort-alpha.svg";
pub const SORT_MODIFIED: &str = "icons/sort-modified.svg";
pub const SORT_CREATED: &str = "icons/sort-created.svg";
pub const CASE_SENSITIVE: &str = "icons/case-sensitive.svg";
pub const WHOLE_WORD: &str = "icons/whole-word.svg";
pub const REGEX: &str = "icons/regex.svg";

/// 单色描边图标元素。
///
/// GPUI 自带的 `Svg` 元素只读取**自身**样式里的 `text.color`，父级设置的
/// `text_color` 不会传下来，于是 `svg().path(..)` 会静默地什么都不画。
/// 这里改为在绘制阶段从窗口的文字样式栈取色，颜色继承、悬停变色都成立。
/// 同时 GPUI 会把 SVG 渲成 alpha mask 再用该颜色填充，同一份资源因此
/// 天然适配浅色与深色主题。
pub struct Icon {
    path: SharedString,
    size: f32,
    color: Option<Hsla>,
    rotation: Option<Radians>,
}

impl Icon {
    /// 绕图标中心旋转，用于折叠箭头的展开/收起过渡。
    pub fn with_rotation(mut self, rotation: impl Into<Radians>) -> Self {
        self.rotation = Some(rotation.into());
        self
    }
}

/// GPUI 内部的 SVG 超采样倍率，对应 `svg_renderer::SMOOTH_SVG_SCALE_FACTOR`。
///
/// 该常量在 gpui 0.2.2 里未对外导出（`mod svg_renderer;` 私有，只在 crate 根 `use
/// svg_renderer::*`），因此本地复刻一份，供 [`rotation_pivot`] 反算 sprite 几何。
/// 升级 gpui 时必须与 `Window::paint_svg` 的实现一同核对。
const SMOOTH_SVG_SCALE: f32 = 2.;

impl Element for Icon {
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
        let mut style = Style::default();
        style.size.width = px(self.size).into();
        style.size.height = px(self.size).into();
        style.flex_shrink = 0.;
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let color = self.color.unwrap_or_else(|| window.text_style().color);
        let transformation = match self.rotation {
            // 等价于 translate(pivot) · rotate(θ) · translate(-pivot)，但 GPUI 的
            // ScaledPixels 无法在外部构造负值，这里直接写出合成后的矩阵。
            // 轴心取 sprite 矩形真实中心（见 rotation_pivot），不能用未取整的布局中心。
            Some(rotation) => {
                let [cx, cy] = rotation_pivot(bounds, window.scale_factor());
                let (sin, cos) = rotation.0.sin_cos();
                TransformationMatrix {
                    rotation_scale: [[cos, -sin], [sin, cos]],
                    translation: [cx - cos * cx + sin * cy, cy - sin * cx - cos * cy],
                }
            }
            None => TransformationMatrix::default(),
        };
        let _ = window.paint_svg(bounds, self.path.clone(), transformation, color, cx);
    }
}

impl IntoElement for Icon {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// 复刻 gpui 0.2.2 `Window::paint_svg` 的取整几何，返回旋转应围绕的设备像素轴心。
///
/// `paint_svg` 会把 sprite 矩形对齐到整设备像素（`origin.round()`、`size.ceil()`），
/// 但旋转矩阵由调用方提供。若轴心直接取未取整的布局中心，二者最多错开半像素；
/// 旋转后最外缘像素的纹理坐标会落到 `[0, 1]` 之外，而 atlas 的 tile 之间 `padding: 0`
/// 紧排、采样器为 WRAP，于是把相邻图标的 texel 采了进来，画成图标边缘的一条 1px 细线
/// （上游同类问题：zed #65441、#67729）。这里按同一套取整规则反算矩形真实中心，
/// 使旋转 90° 后的覆盖范围与原矩形重合，最外缘采样回到不越界的栅格上。
fn rotation_pivot(bounds: Bounds<Pixels>, factor: f32) -> [f32; 2] {
    /// 单轴：先按 gpui 的规则得到 tile 与 quad，再取 quad 中心。
    fn axis(center: f32, size: f32) -> f32 {
        let tile = (size * SMOOTH_SVG_SCALE).ceil().max(1.);
        let quad_origin = (center - tile / SMOOTH_SVG_SCALE / 2.).round();
        let quad_size = (tile / SMOOTH_SVG_SCALE).ceil();
        quad_origin + quad_size / 2.
    }

    // 运算顺序必须与 paint_svg 一致：先换算到设备像素，再 center = origin + size / 2。
    // 改写成 (origin + size / 2) * factor 这类等价变形会改变 f32 末位，在 .5 边界上
    // 把 round 翻到另一侧，轴心重新错开半像素。
    let device = |value: Pixels| f64::from(value.scale(factor)) as f32;
    let origin_x = device(bounds.origin.x);
    let origin_y = device(bounds.origin.y);
    let width = device(bounds.size.width);
    let height = device(bounds.size.height);

    [
        axis(origin_x + width / 2., width),
        axis(origin_y + height / 2., height),
    ]
}

/// 固定颜色的图标。
pub fn icon(path: &'static str, size: f32, color: impl Into<Hsla>) -> Icon {
    Icon {
        path: path.into(),
        size,
        color: Some(color.into()),
        rotation: None,
    }
}

/// 沿用当前文字颜色的图标，用于需要随悬停/激活态变色的按钮。
pub fn inherit(path: &'static str, size: f32) -> Icon {
    Icon {
        path: path.into(),
        size,
        color: None,
        rotation: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Point, Size};

    fn test_bounds(origin: (f32, f32), size: (f32, f32)) -> Bounds<Pixels> {
        Bounds {
            origin: Point {
                x: px(origin.0),
                y: px(origin.1),
            },
            size: Size {
                width: px(size.0),
                height: px(size.1),
            },
        }
    }

    /// 按 `Window::paint_svg` 的规则复算 sprite 矩形（设备像素）：x, y, w, h。
    fn sprite_quad(bounds: Bounds<Pixels>, factor: f32) -> (f32, f32, f32, f32) {
        let device = |value: Pixels| f64::from(value.scale(factor)) as f32;
        let width = device(bounds.size.width);
        let height = device(bounds.size.height);
        let center_x = device(bounds.origin.x) + width / 2.;
        let center_y = device(bounds.origin.y) + height / 2.;
        let tile_w = (width * 2.).ceil().max(1.);
        let tile_h = (height * 2.).ceil().max(1.);
        (
            (center_x - tile_w / 2. / 2.).round(),
            (center_y - tile_h / 2. / 2.).round(),
            (tile_w / 2.).ceil(),
            (tile_h / 2.).ceil(),
        )
    }

    #[test]
    fn pivot_sits_on_sprite_quad_center() {
        // 大纲行高 27px、图标 9px，图标原点常落在半像素上；再叠加小数滚动偏移后
        // 会出现各种对齐。轴心必须始终等于 sprite 矩形中心，否则 90° 旋转后
        // 矩形边缘压到像素中心，采样会越出 atlas tile 露出相邻图标的像素。
        for factor in [1., 1.25, 1.5] {
            for step in 0..48 {
                let offset = step as f32 * 0.25 - 4.;
                let bounds = test_bounds((offset, offset + 0.5), (9., 9.));
                let (x, y, w, h) = sprite_quad(bounds, factor);
                let pivot = rotation_pivot(bounds, factor);

                assert_eq!(pivot[0], x + w / 2., "factor {factor} offset {offset}");
                assert_eq!(pivot[1], y + h / 2., "factor {factor} offset {offset}");
                assert_eq!(x.fract(), 0., "sprite 左边界必须对齐整设备像素");
                assert_eq!(y.fract(), 0., "sprite 上边界必须对齐整设备像素");
            }
        }
    }

    #[test]
    fn quarter_turn_keeps_sprite_footprint() {
        // 旋转 90° 后四个角落点必须仍落在同一个矩形的角上：
        // 覆盖范围与原矩形重合，纹理采样也就落在与未旋转时相同的栅格内。
        for origin in [10., 10.25, 10.5, 11.75] {
            let bounds = test_bounds((origin, origin + 5.5), (9., 9.));
            let (x, y, w, h) = sprite_quad(bounds, 1.);
            let pivot = rotation_pivot(bounds, 1.);
            let corners = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];

            for (corner_x, corner_y) in corners {
                let (dx, dy) = (corner_x - pivot[0], corner_y - pivot[1]);
                let (turned_x, turned_y) = (pivot[0] - dy, pivot[1] + dx);
                assert!(
                    corners
                        .iter()
                        .any(|&(cx, cy)| (cx - turned_x).abs() < 1e-3
                            && (cy - turned_y).abs() < 1e-3),
                    "原点 {origin} 的 sprite 旋转后越出了原矩形"
                );
            }
        }
    }

    #[test]
    fn tiny_icons_keep_a_finite_pivot() {
        // 极小尺寸下 tile 至少为 1 像素，轴心不能退化或变成非有限值。
        let bounds = test_bounds((0., 0.), (0.2, 0.2));
        let (x, y, w, h) = sprite_quad(bounds, 1.);
        let pivot = rotation_pivot(bounds, 1.);

        assert!(w >= 1. && h >= 1.);
        assert!(pivot[0].is_finite() && pivot[1].is_finite());
        assert_eq!(pivot[0], x + w / 2.);
        assert_eq!(pivot[1], y + h / 2.);
    }
}
