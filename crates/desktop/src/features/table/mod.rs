//! 表格交互功能模块：状态、网格渲染、浮出工具条与拖拽排序。

pub mod actions;
mod drag;
pub mod render;
mod state;
mod toolbar;

use std::ops::Range;

use gpui::{AnyElement, Context, Pixels, Rgba, SharedString, TextRun, Window};
use pumice_core::{Alignment, Markdown};

use crate::ui::theme::{EditorScale, Theme};

pub use actions::{
    TableCopyMode, clear_grid_selection, grid_apply_cell_format, grid_cell_inline_state,
    grid_commit, grid_copy_as, grid_delete_table, grid_escape, grid_insert_row_below, grid_leave,
    grid_paste_text, grid_remove_row_shortcut, grid_toggle_source, handle_grid_mouse_move,
    handle_grid_mouse_up,
};
pub use render::{grid_for_row, hit_table_offset};
pub use state::TableState;

pub struct ProjectedCell<C> {
    pub(crate) display: SharedString,
    pub(crate) runs: Vec<TextRun>,
    pub(crate) code: Option<C>,
    pub(crate) selection: Option<Range<usize>>,
}

/// 表格渲染与编辑对宿主编辑器的最小依赖契约。
pub trait TableHost: Sized + 'static {
    type CodeCellProjection;

    fn table_state(&self) -> &TableState;
    fn table_state_mut(&mut self) -> &mut TableState;
    fn editor_source(&self) -> bool;
    fn editor_scale(&self) -> EditorScale;
    fn overlay_blocked(&self) -> bool;
    fn doc_len(&self) -> usize;
    fn doc_slice(&self, range: Range<usize>) -> String;
    fn view_syntax(&self) -> Option<&Markdown>;
    fn doc_selection_range(&self) -> Range<usize>;
    fn collapsed_gap_before(&self, line: usize) -> f32;
    fn replace_table(&mut self, range: Range<usize>, encoded: &str, cx: &mut Context<Self>);
    fn delete_table_range(&mut self, range: Range<usize>, cx: &mut Context<Self>);
    fn set_caret(&mut self, offset: usize);
    fn reveal_offset(&mut self, offset: usize);
    fn focus_editor(&self, window: &mut Window);
    fn project_cell_text(
        &self,
        span: Range<usize>,
        syntax: Option<&Markdown>,
        text_color: Rgba,
        is_header: bool,
        doc_sel: Option<&Range<usize>>,
        theme: &Theme,
    ) -> ProjectedCell<Self::CodeCellProjection>;
    fn code_cell_width(&self, cell: &Self::CodeCellProjection, window: &Window) -> Pixels;
    fn render_code_cell(
        &self,
        cell: &Self::CodeCellProjection,
        selection: Option<Range<usize>>,
        width: Pixels,
        alignment: Alignment,
        theme: Theme,
        window: &Window,
    ) -> AnyElement;
}
