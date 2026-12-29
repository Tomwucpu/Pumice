//! 表格交互功能模块：状态、网格渲染、浮出工具条与拖拽排序。

pub mod actions;
mod drag;
pub mod render;
mod state;
mod toolbar;

use std::ops::Range;

use gpui::{AnyElement, App, Bounds, Context, Entity, Pixels, Point, Rgba, SharedString, TextRun, Window};
use pumice_core::{Alignment, Markdown, Selection};

use crate::ui::theme::{EditorScale, Theme};

pub use actions::{
    TableCopyMode, clear_grid_selection, grid_commit, grid_copy_as, grid_copy_table,
    grid_delete_table, grid_enter_down, grid_escape, grid_insert_column_after,
    grid_insert_column_before, grid_insert_line_break, grid_insert_row_above,
    grid_insert_row_below, grid_leave, grid_move_column_left, grid_move_column_right,
    grid_move_row_down, grid_move_row_up, grid_paste_text, grid_reformat_table,
    grid_remove_column, grid_remove_row_shortcut, grid_select_all, grid_step_horizontal,
    grid_step_vertical, grid_tab, grid_toggle_source, handle_grid_mouse_move,
    handle_grid_mouse_up, sync_table_after_selection_change,
};
pub use render::{grid_for_row, hit_table_at, nearest_table_hit, nudge_table_scroll_for_drag};
pub(crate) use actions::{GridCaret, GridEntry, grid_entry, grid_line_edge, set_keyboard_cell};
pub use state::{Cell, TableState};
#[cfg(test)]
pub use state::LockedColWidths;

pub struct ProjectedCell<C> {
    pub(crate) display: SharedString,
    pub(crate) runs: Vec<TextRun>,
    pub(crate) rich: Option<C>,
    pub(crate) pill_pad_x: f32,
    pub(crate) selection: Option<Range<usize>>,
}

/// 表格渲染与编辑对宿主编辑器的最小依赖契约。
pub trait TableHost: Sized + 'static {
    type RichCellProjection;

    fn table_state(&self) -> &TableState;
    fn table_state_mut(&mut self) -> &mut TableState;
    fn editor_source(&self) -> bool;
    fn editor_scale(&self) -> EditorScale;
    fn overlay_blocked(&self) -> bool;
    fn is_readonly(&self) -> bool {
        false
    }
    fn is_text_dragging(&self) -> bool {
        false
    }
    fn inline_math_enabled(&self) -> bool {
        false
    }
    fn render_epoch(&self) -> u64 {
        0
    }
    fn focus_readonly_range(&mut self, _range: Range<usize>, _cx: &mut Context<Self>) {}
    fn is_editor_focused(&self, window: &Window) -> bool;
    fn caret_visible(&self) -> bool;
    fn doc_len(&self) -> usize;
    fn doc_slice(&self, range: Range<usize>) -> String;
    fn doc_grapheme_step(&self, offset: usize, forward: bool) -> usize;
    fn view_syntax(&self) -> Option<&Markdown>;
    fn doc_selection(&self) -> Selection;
    fn doc_selection_range(&self) -> Range<usize> {
        self.doc_selection().range()
    }
    fn collapsed_gap_before(&self, line: usize) -> f32;
    fn replace_table(&mut self, range: Range<usize>, encoded: &str, cx: &mut Context<Self>);
    fn replace_cell_span(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    );
    fn delete_table_range(&mut self, range: Range<usize>, cx: &mut Context<Self>);
    fn set_caret(&mut self, offset: usize);
    fn set_selection(&mut self, selection: Selection, reveal: bool);
    fn reveal_offset(&mut self, offset: usize);
    fn reveal_keyboard_cell(&mut self, table_start: usize, cell: Cell);
    fn focus_editor(&self, window: &mut Window);
    fn start_cell_text_drag(&mut self, pos: Point<Pixels>, window: &Window, cx: &mut Context<Self>);
    fn cancel_text_drag(&mut self);
    fn word_range_in(&self, span: Range<usize>, offset: usize) -> Range<usize>;
    fn move_out_of_table(
        &mut self,
        table_range: Range<usize>,
        forward: bool,
        vertical: bool,
        extend: bool,
        cx: &mut Context<Self>,
    );
    #[allow(clippy::too_many_arguments)]
    fn project_cell_text(
        &self,
        span: Range<usize>,
        syntax: Option<&Markdown>,
        text_color: Rgba,
        is_header: bool,
        doc_sel: Option<&Range<usize>>,
        reveal_for_caret: bool,
        force_rich: bool,
        measure_only: bool,
        theme: &Theme,
        window: &Window,
        cx: &App,
    ) -> ProjectedCell<Self::RichCellProjection>;
    fn rich_cell_width(&self, cell: &Self::RichCellProjection, window: &Window) -> Pixels;
    fn rich_cell_has_pending_image(&self, _cell: &Self::RichCellProjection) -> bool {
        false
    }
    #[allow(clippy::too_many_arguments)]
    fn render_rich_cell(
        &self,
        table_start: usize,
        cell_id: Cell,
        span: Range<usize>,
        cell: &Self::RichCellProjection,
        selection: Option<Range<usize>>,
        caret: Option<(usize, bool)>,
        width: Pixels,
        alignment: Alignment,
        record_layout: bool,
        theme: Theme,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement;
    fn cell_hit_offset(&self, table_start: usize, cell_id: Cell, pos: Point<Pixels>) -> Option<usize>;
    fn cell_caret_bounds(&self, table_start: usize, cell_id: Cell, offset: usize) -> Option<Bounds<Pixels>>;
    fn cell_vertical_step(
        &self,
        table_start: usize,
        cell_id: Cell,
        offset: usize,
        preferred_x: Option<f32>,
        dir: isize,
    ) -> Option<usize>;
    fn open_table_context_menu(
        &mut self,
        _table_range: Range<usize>,
        _cell: Cell,
        _pos: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

/// 同一套解析条件决定一段源码是否会显示为可导航网格。
pub(crate) fn rendered_table<H: TableHost>(
    host: &H,
    range: &Range<usize>,
) -> Option<(String, pumice_core::Table)> {
    if host.editor_source()
        || range.end > host.doc_len()
        || host.table_state().source_tables.contains(&range.start)
    {
        return None;
    }
    let source = host.doc_slice(range.clone());
    let table = pumice_core::Table::parse_with(&source, host.inline_math_enabled())?;
    Some((source, table))
}
