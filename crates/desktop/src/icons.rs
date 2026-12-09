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
            // 等价于 translate(center) · rotate(θ) · translate(-center)，但 GPUI 的
            // ScaledPixels 无法在外部构造负值，这里直接写出合成后的矩阵。
            Some(rotation) => {
                let center = bounds.center();
                let factor = window.scale_factor();
                let cx = f64::from(center.x.scale(factor)) as f32;
                let cy = f64::from(center.y.scale(factor)) as f32;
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
