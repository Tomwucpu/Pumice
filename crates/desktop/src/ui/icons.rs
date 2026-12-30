//! 图标路径常量与支持主题着色和像素对齐旋转的 `Icon` 元素。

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
pub const RESTORE: &str = "icons/restore.svg";
pub const CLOSE: &str = "icons/close.svg";
pub const SEARCH: &str = "icons/search.svg";
pub const ARROW_UP: &str = "icons/arrow-up.svg";
pub const ARROW_DOWN: &str = "icons/arrow-down.svg";
pub const CHEVRON_DOWN: &str = "icons/chevron-down.svg";
pub const CHEVRON_LEFT: &str = "icons/chevron-left.svg";
pub const SPLIT_HORIZONTAL: &str = "icons/split-horizontal.svg";
pub const MERGE_LEFT: &str = "icons/merge-left.svg";
pub const MERGE_RIGHT: &str = "icons/merge-right.svg";
pub const CHEVRON_RIGHT: &str = "icons/chevron-right.svg";
pub const CHEVRONS_UP_DOWN: &str = "icons/chevrons-up-down.svg";
pub const APPEARANCE: &str = "icons/appearance.svg";
pub const IMAGE: &str = "icons/image.svg";
pub const IMAGE_OFF: &str = "icons/image-off.svg";
pub const MARKDOWN: &str = "icons/markdown.svg";
pub const KEYBOARD: &str = "icons/keyboard.svg";
pub const FOLDER: &str = "icons/folder.svg";
pub const FILE: &str = "icons/file.svg";
pub const OUTLINE: &str = "icons/outline.svg";
pub const MODE: &str = "icons/mode.svg";
pub const EYE: &str = "icons/eye.svg";
pub const VIEW: &str = "icons/view.svg";
pub const CHECK: &str = "icons/check.svg";
pub const ALIGN_LEFT: &str = "icons/align-left.svg";
pub const ALIGN_CENTER: &str = "icons/align-center.svg";
pub const ALIGN_RIGHT: &str = "icons/align-right.svg";
pub const GRIP_VERTICAL: &str = "icons/grip-vertical.svg";
pub const GRIP_HORIZONTAL: &str = "icons/grip-horizontal.svg";
pub const PLUS: &str = "icons/plus.svg";
pub const MINUS: &str = "icons/minus.svg";
pub const FIT: &str = "icons/fit.svg";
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
pub const REPLACE: &str = "icons/replace.svg";
pub const REPLACE_ALL: &str = "icons/replace-all.svg";
pub const COPY: &str = "icons/copy.svg";
pub const PREVIEW: &str = "icons/maximize-2.svg";
pub const MENU: &str = "icons/menu.svg";
pub const NEW_WINDOW: &str = "icons/new-window.svg";
pub const HISTORY: &str = "icons/history.svg";
pub const SAVE: &str = "icons/save.svg";
pub const SAVE_AS: &str = "icons/save-as.svg";
pub const RENAME: &str = "icons/rename.svg";
pub const BOLD: &str = "icons/bold.svg";
pub const ITALIC: &str = "icons/italic.svg";
pub const CODE: &str = "icons/code.svg";
pub const LINK: &str = "icons/link.svg";
pub const QUOTE: &str = "icons/quote.svg";
pub const LIST_BULLET: &str = "icons/list-bullet.svg";
pub const LIST_ORDERED: &str = "icons/list-ordered.svg";
pub const LIST_CHECK: &str = "icons/list-check.svg";
pub const MORE_HORIZONTAL: &str = "icons/more-horizontal.svg";
pub const PASTE: &str = "icons/paste.svg";
pub const CUT: &str = "icons/cut.svg";
pub const OUTDENT: &str = "icons/outdent.svg";
pub const INDENT: &str = "icons/indent.svg";
pub const ALERT_NOTE: &str = "icons/alert-note.svg";
pub const ALERT_TIP: &str = "icons/alert-tip.svg";
pub const ALERT_IMPORTANT: &str = "icons/alert-important.svg";
pub const ALERT_WARNING: &str = "icons/alert-warning.svg";
pub const ALERT_CAUTION: &str = "icons/alert-caution.svg";

/// 单色描边图标元素。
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
fn rotation_pivot(bounds: Bounds<Pixels>, factor: f32) -> [f32; 2] {
    fn axis(center: f32, size: f32) -> f32 {
        let tile = (size * SMOOTH_SVG_SCALE).ceil().max(1.);
        let quad_origin = (center - tile / SMOOTH_SVG_SCALE / 2.).round();
        let quad_size = (tile / SMOOTH_SVG_SCALE).ceil();
        quad_origin + quad_size / 2.
    }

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
        let bounds = test_bounds((0., 0.), (0.2, 0.2));
        let (x, y, w, h) = sprite_quad(bounds, 1.);
        let pivot = rotation_pivot(bounds, 1.);

        assert!(w >= 1. && h >= 1.);
        assert!(pivot[0].is_finite() && pivot[1].is_finite());
        assert_eq!(pivot[0], x + w / 2.);
        assert_eq!(pivot[1], y + h / 2.);
    }
}
