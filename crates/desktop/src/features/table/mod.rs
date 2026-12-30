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
    TableCopyMode, clear_grid_selection, grid_backspace_at_cell_start, grid_commit, grid_copy_as,
    grid_copy_table, grid_delete_table, grid_enter_down, grid_escape, grid_insert_column_after,
    grid_insert_column_before, grid_insert_line_break, grid_insert_row_above,
    grid_insert_row_below, grid_leave, grid_move_column_left, grid_move_column_right,
    grid_move_row_down, grid_move_row_up, grid_paste_text, grid_reformat_table,
    grid_remove_column, grid_remove_row_shortcut, grid_select_all, grid_step_horizontal,
    grid_step_vertical, grid_tab, grid_toggle_source, handle_grid_mouse_move,
    handle_grid_mouse_up, sync_table_after_selection_change,
};
pub use render::{
    TableChunkSlice, grid_for_block, grid_for_row, hit_table_at, nearest_table_hit,
    nudge_table_scroll_for_drag,
};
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
    /// 末行按 `Enter` 退出表格到下方可见块（若表格处于文末则自动在表后新建可见空段并退出表格态）。
    fn exit_table_below(&mut self, table_range: Range<usize>, cx: &mut Context<Self>);
    /// 在 `(0, 0)` 且整表为空时按 `Backspace` 智能删除整张表并将光标落至目标邻块。
    fn delete_whole_table_smart(&mut self, table_range: Range<usize>, cx: &mut Context<Self>);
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
    /// 进入或交互 GFM 表格前收起编辑器中其他已展开的源码块（HTML / 公式 / Mermaid / 图片）。
    fn dismiss_external_reveals(&mut self) {}
}

pub(crate) fn hash_table_source(source: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

/// 同一套解析条件决定一段源码是否会显示为可导航网格（优先复用帧间解析缓存，避免大表格每帧重解析）。
pub(crate) fn rendered_table_cached<H: TableHost>(
    host: &H,
    range: &Range<usize>,
) -> Option<(u64, usize, std::rc::Rc<pumice_core::Table>, std::rc::Rc<Vec<Vec<Range<usize>>>>)> {
    if host.editor_source()
        || range.end > host.doc_len()
        || host.table_state().source_tables.contains(&range.start)
    {
        return None;
    }
    let source = host.doc_slice(range.clone());
    let inline_math = host.inline_math_enabled();
    let source_hash = hash_table_source(&source);
    let source_len = source.len();
    let key = state::TableParseCacheKey {
        source_hash,
        source_len,
        inline_math,
    };
    if let Some(hit) = host.table_state().parsed_cache.borrow().get(&range.start)
        && hit.key == key
    {
        return Some((source_hash, source_len, hit.table.clone(), hit.raw_spans.clone()));
    }
    let table = std::rc::Rc::new(pumice_core::Table::parse_with(&source, inline_math)?);
    let raw_spans = std::rc::Rc::new(pumice_core::Table::raw_cell_spans_with(&source, inline_math));
    let mut cache = host.table_state().parsed_cache.borrow_mut();
    if cache.len() >= state::MAX_TABLE_FRAME_CACHE && !cache.contains_key(&range.start) {
        cache.clear();
    }
    cache.insert(
        range.start,
        state::CachedTableParse {
            key,
            table: table.clone(),
            raw_spans: raw_spans.clone(),
        },
    );
    Some((source_hash, source_len, table, raw_spans))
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
