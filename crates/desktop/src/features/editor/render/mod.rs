//! 编辑器视图渲染子模块入口：聚合视口、键鼠交互、行与源码卡片渲染、脚注浮层、列表标记与文本层绘制。

mod actions;
mod code_line;
mod footnote_tip;
mod inline_wrap;
mod list_marks;
mod mouse;
mod popovers;
mod row;
mod text_layer;
mod viewport;

use std::ops::Range;

use super::picture_wrap::PictureWrapKey;

pub(super) use list_marks::{render_list_bullet, soft_break_list_alignment};
pub(super) use row::render_live_line_number;
pub(super) use text_layer::{paint_rich_subline_text, render_rich_cell};

/// 行内公式的浮动预览内容（实时渲染图像、错误文字或空块提示）。
pub(self) struct InlineMathPreview {
    pub(self) offset: usize,
    pub(self) image: Option<super::math_render::FormulaImage>,
    pub(self) error: Option<String>,
    pub(self) hint: Option<&'static str>,
}

pub(self) struct EditorRowSpan<'a> {
    pub(self) row: usize,
    pub(self) line: usize,
    pub(self) range: Range<usize>,
    pub(self) line_text: &'a str,
    pub(self) picture_wrap: Option<&'a PictureWrapKey>,
    pub(self) suppress_block_preview: bool,
    pub(self) force_reveal_picture: Option<usize>,
    pub(self) gutter_inset_x: f32,
    pub(self) suppress_live_line_number: bool,
}
