//! 表格网格渲染、自适应列宽、横向溢出渐隐与单元格投影绘制。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Selection, TABLE_MIN_COL_WIDTH, Table, allocate_column_widths};

use super::{
    ProjectedCell, TableHost, actions, drag,
    state::{Cell, DragAxis, GridSelection, LockedColWidths, SETTLE_DURATION, TableLayoutFallback},
    toolbar,
};
use crate::ui::{
    DeferredPopoverPin, PopoverAlign, PopoverPlacement, anim,
    theme::{ActiveTheme, Theme, UI_FONT, fade, metrics},
};

const WRAP_MIN_EMS: f32 = 10.0;
const OVERFLOW_FADE_W: f32 = 24.0;

fn is_cjk_breakable(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xAC00..=0xD7AF
            | 0x20000..=0x2A6DF
    )
}

fn max_unbreakable_atom_width(
    display: &str,
    font_size: f32,
    is_header: bool,
    color: Rgba,
    window: &mut Window,
) -> f32 {
    if display.is_empty() {
        return 0.0;
    }
    let mut font_desc = font(UI_FONT);
    if is_header {
        font_desc.weight = FontWeight::BOLD;
    }
    let mut max_w: f32 = 0.0;
    let mut token_start: Option<usize> = None;
    let mut saw_cjk = false;

    let measure_piece = |piece: &str, window: &mut Window| -> f32 {
        if piece.is_empty() {
            return 0.0;
        }
        let run = TextRun {
            len: piece.len(),
            font: font_desc.clone(),
            color: color.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        f32::from(
            window
                .text_system()
                .shape_line(SharedString::from(piece.to_owned()), px(font_size), &[run], None)
                .width,
        )
    };

    for (idx, ch) in display.char_indices() {
        if ch.is_whitespace() || is_cjk_breakable(ch) {
            if let Some(start) = token_start.take() {
                max_w = max_w.max(measure_piece(&display[start..idx], window));
            }
            if is_cjk_breakable(ch) && !saw_cjk {
                let end = idx + ch.len_utf8();
                max_w = max_w.max(measure_piece(&display[idx..end], window));
                saw_cjk = true;
            }
        } else if token_start.is_none() {
            token_start = Some(idx);
        }
    }
    if let Some(start) = token_start {
        max_w = max_w.max(measure_piece(&display[start..], window));
    }
    max_w
}

/// 表格精确命中结果（供统一文档选区调度与表内焦点/边距起拖复用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableHit {
    pub offset: usize,
    pub table_range: Range<usize>,
    pub cell: Cell,
    pub inside_viewport: bool,
}

fn valid_row_index_for_y(rows: &[Bounds<Pixels>], y: Pixels) -> Option<usize> {
    let mut last_valid = None;
    for (idx, bounds) in rows.iter().enumerate() {
        if bounds.size.height <= px(0.) {
            continue;
        }
        last_valid = Some(idx);
        if y <= bounds.bottom() {
            return Some(idx);
        }
    }
    last_valid
}

fn visible_col_index_for_x(
    cols: &[Bounds<Pixels>],
    viewport: Bounds<Pixels>,
    x: Pixels,
) -> Option<usize> {
    let mut visible: Vec<(usize, Bounds<Pixels>)> = cols
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            b.size.width > px(0.)
                && b.right() > viewport.left() + px(0.5)
                && b.left() < viewport.right() - px(0.5)
        })
        .map(|(idx, &b)| (idx, b))
        .collect();
    if visible.is_empty() {
        visible = cols
            .iter()
            .enumerate()
            .filter(|(_, b)| b.size.width > px(0.))
            .map(|(idx, &b)| (idx, b))
            .collect();
    }
    if visible.is_empty() {
        return None;
    }
    if x < viewport.left() {
        return Some(visible.first()?.0);
    }
    if x > viewport.right() {
        return Some(visible.last()?.0);
    }
    visible
        .iter()
        .find(|(_, b)| x <= b.right())
        .or_else(|| visible.last())
        .map(|(idx, _)| *idx)
}

fn hit_single_table<H: TableHost>(
    host: &H,
    table_start: usize,
    table_range: &Range<usize>,
    entry: &super::state::TableMetrics,
    pos: Point<Pixels>,
    anchor: usize,
) -> Option<TableHit> {
    let vb = entry.viewport_bounds.or(entry.table_bounds)?;
    let row_ix = valid_row_index_for_y(&entry.rows, pos.y)?;
    let col_ix = visible_col_index_for_x(&entry.cols, vb, pos.x)?;
    let raw_spans =
        Table::raw_cell_spans_with(&host.doc_slice(table_range.clone()), host.inline_math_enabled());
    let rel = raw_spans.get(row_ix).and_then(|row| row.get(col_ix))?;
    let abs_start = (table_range.start + rel.start).min(table_range.end);
    let abs_end = (table_range.start + rel.end).min(table_range.end);
    let inside_viewport = pos.x >= vb.left() && pos.x <= vb.right();

    let offset = if pos.x < vb.left() {
        abs_start
    } else if pos.x > vb.right() {
        abs_end
    } else if let Some(exact) = host.cell_hit_offset(table_start, (row_ix, col_ix), pos) {
        exact.clamp(abs_start, abs_end)
    } else if let Some(col_bounds) = entry.cols.get(col_ix) {
        if pos.x >= col_bounds.center().x {
            abs_end
        } else {
            abs_start
        }
    } else if anchor <= table_range.start {
        abs_end
    } else {
        abs_start
    };

    Some(TableHit {
        offset,
        table_range: table_range.clone(),
        cell: (row_ix, col_ix),
        inside_viewport,
    })
}

/// 命中当前可见帧中纵向覆盖 `pos.y` 的 GFM 表格（包含表格左右空白页边距，按可见视口裁切宽表隐藏列）。
pub fn hit_table_at<H: TableHost>(
    host: &H,
    pos: Point<Pixels>,
    anchor: usize,
) -> Option<TableHit> {
    if host.editor_source() {
        return None;
    }
    let syntax = host.view_syntax()?;
    let current_epoch = host.render_epoch();
    let state = host.table_state();
    let metrics = state.metrics.borrow();
    for (&table_start, entry) in metrics.iter() {
        if current_epoch > 0 && entry.render_epoch != current_epoch {
            continue;
        }
        if state.source_tables.contains(&table_start) {
            continue;
        }
        let Some(vb) = entry.viewport_bounds.or(entry.table_bounds) else {
            continue;
        };
        if pos.y < vb.top() || pos.y > vb.bottom() || entry.rows.is_empty() {
            continue;
        }
        let table_idx = syntax
            .tables
            .partition_point(|table| table.start < table_start);
        let Some(table_range) = syntax
            .tables
            .get(table_idx)
            .filter(|table| table.start == table_start)
        else {
            continue;
        };
        if let Some(hit) = hit_single_table(host, table_start, table_range, entry, pos, anchor) {
            return Some(hit);
        }
    }
    None
}

/// 在当前可见帧的所有 GFM 表格中查找纵向距离 `pos.y` 最近的表格及其对应字符偏移，供跨块最近命中比距。
pub fn nearest_table_hit<H: TableHost>(
    host: &H,
    pos: Point<Pixels>,
    anchor: usize,
) -> Option<(Pixels, TableHit)> {
    if host.editor_source() {
        return None;
    }
    let syntax = host.view_syntax()?;
    let current_epoch = host.render_epoch();
    let state = host.table_state();
    let metrics = state.metrics.borrow();
    let mut best: Option<(Pixels, usize, Range<usize>, super::state::TableMetrics)> = None;
    for (&table_start, entry) in metrics.iter() {
        if current_epoch > 0 && entry.render_epoch != current_epoch {
            continue;
        }
        if state.source_tables.contains(&table_start) || entry.rows.is_empty() {
            continue;
        }
        let Some(vb) = entry.viewport_bounds.or(entry.table_bounds) else {
            continue;
        };
        let table_idx = syntax
            .tables
            .partition_point(|table| table.start < table_start);
        let Some(table_range) = syntax
            .tables
            .get(table_idx)
            .filter(|table| table.start == table_start)
        else {
            continue;
        };
        let dy = if pos.y < vb.top() {
            vb.top() - pos.y
        } else if pos.y > vb.bottom() {
            pos.y - vb.bottom()
        } else {
            px(0.)
        };
        if best.as_ref().is_none_or(|(d, _, _, _)| dy < *d) {
            best = Some((dy, table_start, table_range.clone(), entry.clone()));
        }
    }
    let (dy, table_start, table_range, entry) = best?;
    let vb = entry.viewport_bounds.or(entry.table_bounds)?;
    let clamped_y = pos.y.clamp(vb.top(), vb.bottom());
    let hit = hit_single_table(
        host,
        table_start,
        &table_range,
        &entry,
        point(pos.x, clamped_y),
        anchor,
    )?;
    Some((dy, hit))
}

/// 拖选期间若光标贴近或超出宽表左右边缘，自动平滑横向滚动表格视口。
pub fn nudge_table_scroll_for_drag<H: TableHost>(host: &H, pos: Point<Pixels>) -> bool {
    const EDGE_BAND: f32 = 24.0;
    const STEP_MIN: f32 = 8.0;
    const STEP_MAX: f32 = 28.0;
    if host.editor_source() {
        return false;
    }
    let current_epoch = host.render_epoch();
    let state = host.table_state();
    let target = {
        let metrics = state.metrics.borrow();
        let layouts = state.layouts.borrow();
        metrics.iter().find_map(|(&table_start, entry)| {
            if current_epoch > 0 && entry.render_epoch != current_epoch {
                return None;
            }
            if state.source_tables.contains(&table_start) {
                return None;
            }
            let vb = entry.viewport_bounds?;
            if pos.y < vb.top() || pos.y > vb.bottom() {
                return None;
            }
            let layout = layouts.get(&table_start)?;
            let max_scroll = (layout.table_width - f32::from(vb.size.width)).max(0.0);
            (max_scroll > 1.0).then_some((table_start, vb, max_scroll))
        })
    };
    let Some((table_start, vb, max_scroll)) = target else {
        return false;
    };
    let left_edge = f32::from(vb.left()) + EDGE_BAND;
    let right_edge = f32::from(vb.right()) - EDGE_BAND;
    let px_x = f32::from(pos.x);
    let delta = if px_x < left_edge {
        let ratio = ((left_edge - px_x) / EDGE_BAND).clamp(0.0, 2.0);
        STEP_MIN + (STEP_MAX - STEP_MIN) * (ratio * 0.5)
    } else if px_x > right_edge {
        let ratio = ((px_x - right_edge) / EDGE_BAND).clamp(0.0, 2.0);
        -(STEP_MIN + (STEP_MAX - STEP_MIN) * (ratio * 0.5))
    } else {
        return false;
    };
    let cur_x = state.current_table_scroll_x(table_start);
    let next_x = (f32::from(cur_x) + delta).clamp(-max_scroll, 0.0);
    state.set_table_scroll_x(table_start, px(next_x))
}

/// 单个虚拟化表格分片所覆盖的逻辑行范围与首尾边框标志。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableChunkSlice {
    pub row_range: Range<usize>,
    pub first: bool,
    pub last: bool,
}

/// 供 `BlockTree` 顶层块（`Table` 或 `TableChunk`）直接渲染网格视图；
/// `chunk == None` 时渲染整表，`Some(slice)` 时仅构建对应分片的逻辑行。
#[allow(clippy::too_many_arguments)]
pub fn grid_for_block<H: TableHost>(
    host: &H,
    block_range: Range<usize>,
    chunk: Option<TableChunkSlice>,
    width: Pixels,
    entity: &Entity<H>,
    measure_only: bool,
    window: &mut Window,
    cx: &App,
) -> Option<AnyElement> {
    if host.editor_source() {
        return None;
    }
    let tables = &host.view_syntax()?.tables;
    let idx = tables.partition_point(|table| table.end <= block_range.start);
    let range = tables
        .get(idx)
        .filter(|table| table.start <= block_range.start && table.end <= host.doc_len())?
        .clone();
    let (source_hash, source_len, table, raw_spans) = super::rendered_table_cached(host, &range)?;
    let row_count = table.rows.len();
    let slice = match chunk {
        Some(mut s) => {
            s.row_range.start = s.row_range.start.min(row_count);
            s.row_range.end = s.row_range.end.min(row_count);
            if s.row_range.is_empty() {
                return Some(div().h_0().into_any_element());
            }
            s
        }
        None => TableChunkSlice {
            row_range: 0..row_count,
            first: true,
            last: true,
        },
    };
    let selected = host
        .table_state()
        .selected
        .filter(|selection| selection.start == range.start)
        .map(|mut selection| {
            selection.end = range.end;
            selection
        });
    Some(grid_view(
        host,
        range,
        source_hash,
        source_len,
        &table,
        &raw_spans,
        slice,
        selected,
        width,
        0.0,
        entity,
        measure_only,
        window,
        cx,
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn grid_for_row<H: TableHost>(
    host: &H,
    row: usize,
    line: Range<usize>,
    width: Pixels,
    suppress_top_pad: bool,
    entity: &Entity<H>,
    measure_only: bool,
    window: &mut Window,
    cx: &App,
) -> Option<AnyElement> {
    if host.editor_source() {
        return None;
    }
    let tables = &host.view_syntax()?.tables;
    let idx = tables.partition_point(|table| table.start < line.start);
    let range = tables
        .get(idx)
        .filter(|table| table.start < line.end && table.end <= host.doc_len())?
        .clone();
    let (source_hash, source_len, table, raw_spans) = super::rendered_table_cached(host, &range)?;
    let selected = host
        .table_state()
        .selected
        .filter(|selection| selection.start == range.start)
        .map(|mut selection| {
            selection.end = range.end;
            selection
        });
    let top_pad = if suppress_top_pad {
        0.0
    } else {
        host.collapsed_gap_before(row)
    };
    let slice = TableChunkSlice {
        row_range: 0..table.rows.len(),
        first: true,
        last: true,
    };
    Some(grid_view(
        host,
        range,
        source_hash,
        source_len,
        &table,
        &raw_spans,
        slice,
        selected,
        width,
        top_pad,
        entity,
        measure_only,
        window,
        cx,
    ))
}

#[allow(clippy::too_many_arguments)]
fn measure_col_widths<H: TableHost>(
    host: &H,
    table: &Table,
    projected: &[Vec<Option<ProjectedCell<H::RichCellProjection>>>],
    override_active: Option<(Cell, &ProjectedCell<H::RichCellProjection>)>,
    available_width: Pixels,
    theme: Theme,
    window: &mut Window,
) -> Vec<Pixels> {
    let columns = table.alignment.len();
    if columns == 0 {
        return Vec::new();
    }
    let scale = host.editor_scale();
    let font_size = scale.grid_font_size();
    let padding = scale.cell_pad_x() * 2.0;
    let mut min_w = vec![TABLE_MIN_COL_WIDTH + padding; columns];
    let mut max_w = vec![TABLE_MIN_COL_WIDTH + padding; columns];

    for (row_index, row) in table.rows.iter().enumerate() {
        let is_header = row_index == 0;
        for (col, cell) in row.iter().enumerate() {
            if col >= columns {
                break;
            }
            let text_color = if is_header || col == 0 {
                theme.text.primary
            } else {
                theme.text.secondary
            };
            let cell_pad = padding + if col == 0 { 0. } else { 1. };

            let proj_ref = match override_active {
                Some(((ar, ac), p)) if ar == row_index && ac == col => Some(p),
                _ => projected.get(row_index).and_then(|r| r.get(col)).and_then(|o| o.as_ref()),
            };
            let (line_w, atom_w) = if let Some(proj) = proj_ref {
                if let Some(rich) = &proj.rich {
                    let lw = f32::from(host.rich_cell_width(rich, window));
                    let aw = max_unbreakable_atom_width(
                        &proj.display,
                        font_size,
                        is_header,
                        text_color,
                        window,
                    ) + proj.pill_pad_x * 2.;
                    (lw, aw)
                } else if proj.display.is_empty() {
                    (0.0, 0.0)
                } else {
                    let lw = f32::from(
                        window
                            .text_system()
                            .shape_line(proj.display.clone(), px(font_size), &proj.runs, None)
                            .width,
                    );
                    let aw = max_unbreakable_atom_width(
                        &proj.display,
                        font_size,
                        is_header,
                        text_color,
                        window,
                    );
                    (lw, aw)
                }
            } else {
                let plain = cell.replace("\\|", "|");
                if plain.is_empty() {
                    (0.0, 0.0)
                } else {
                    let mut font_desc = font(UI_FONT);
                    if is_header {
                        font_desc.weight = FontWeight::BOLD;
                    }
                    let run = TextRun {
                        len: plain.len(),
                        font: font_desc,
                        color: text_color.into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let lw = f32::from(
                        window
                            .text_system()
                            .shape_line(SharedString::from(plain.clone()), px(font_size), &[run], None)
                            .width,
                    );
                    let aw = max_unbreakable_atom_width(&plain, font_size, is_header, text_color, window);
                    (lw, aw)
                }
            };

            let floor = (font_size * WRAP_MIN_EMS).max(atom_w).min(line_w);
            min_w[col] = min_w[col].max(floor + cell_pad);
            max_w[col] = max_w[col].max(line_w + cell_pad);
        }
    }

    allocate_column_widths(&min_w, &max_w, f32::from(available_width))
        .into_iter()
        .map(px)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn grid_view<H: TableHost>(
    host: &H,
    range: Range<usize>,
    source_hash: u64,
    source_len: usize,
    table: &Table,
    raw_spans: &[Vec<Range<usize>>],
    slice: TableChunkSlice,
    selected: Option<GridSelection>,
    width: Pixels,
    top_pad: f32,
    entity: &Entity<H>,
    measure_only: bool,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let start = range.start;
    let theme = *cx.theme();
    let grid = host.table_state();
    let columns = table.alignment.len();
    let row_count = table.rows.len();
    let row_start = slice.row_range.start.min(row_count);
    let row_end = slice.row_range.end.min(row_count);
    let is_first_chunk = slice.first;
    let is_last_chunk = slice.last;
    let is_chunked = !is_first_chunk || !is_last_chunk;
    let min_table_w = (width - px(2.)).max(px(0.));

    let syntax = host.view_syntax();
    let readonly = host.is_readonly();
    let editor_focused = host.is_editor_focused(window);
    let caret_visible = host.caret_visible();
    let full_sel = host.doc_selection();
    let doc_sel = (!host.editor_source())
        .then(|| full_sel.range())
        .filter(|sel| !sel.is_empty() && sel.start < range.end && range.start < sel.end);
    let active_cell_id: Option<Cell> = (!readonly).then(|| selected.map(|s| s.head)).flatten();

    let project_row = |row_index: usize,
                       force_rich_row: bool,
                       window: &mut Window|
     -> Vec<Option<ProjectedCell<H::RichCellProjection>>> {
        let Some(cells) = table.rows.get(row_index) else {
            return Vec::new();
        };
        let is_header = row_index == 0;
        cells
            .iter()
            .enumerate()
            .map(|(column, _)| {
                let text_color = if is_header || column == 0 {
                    theme.text.primary
                } else {
                    theme.text.secondary
                };
                let span = raw_spans
                    .get(row_index)
                    .and_then(|row| row.get(column))
                    .map(|s| (range.start + s.start)..(range.start + s.end))?;
                let is_active = active_cell_id == Some((row_index, column));
                let reveal_for_caret = is_active && editor_focused;
                let force_rich = force_rich_row && !measure_only;
                Some(host.project_cell_text(
                    span,
                    syntax,
                    text_color,
                    is_header,
                    doc_sel.as_ref(),
                    reveal_for_caret,
                    force_rich,
                    measure_only,
                    &theme,
                    window,
                    cx,
                ))
            })
            .collect()
    };

    let width_scale = host.editor_scale();
    let width_cache_key = super::state::TableWidthCacheKey {
        source_hash,
        source_len,
        inline_math: host.inline_math_enabled(),
        min_table_w_bits: f32::from(min_table_w).to_bits(),
        dark: theme.dark,
        text_scale_bits: width_scale.text_scale.to_bits(),
        zoom_scale_bits: width_scale.zoom_scale.to_bits(),
    };
    let can_use_width_cache = doc_sel.is_none() && (active_cell_id.is_none() || !editor_focused);
    let locked_widths = selected
        .and_then(|_| grid.matched_locked_widths(start, f32::from(min_table_w), columns));
    let cached_widths = if locked_widths.is_none() && can_use_width_cache {
        grid.width_cache
            .borrow()
            .get(&start)
            .filter(|entry| entry.key == width_cache_key && entry.widths.len() == columns)
            .map(|entry| entry.widths.clone())
    } else {
        None
    };

    // 列宽缓存命中时仅投影当前分片行（32 行），彻底跳过非当前分片的数百行单元格投影。
    let (col_widths, chunk_projected) = if let Some(widths) = locked_widths.or(cached_widths) {
        let mut chunk_rows = Vec::with_capacity(row_end.saturating_sub(row_start));
        for row_index in row_start..row_end {
            chunk_rows.push(project_row(row_index, true, window));
        }
        (widths, chunk_rows)
    } else {
        let mut all_projected: Vec<Vec<Option<ProjectedCell<H::RichCellProjection>>>> =
            Vec::with_capacity(row_count);
        for row_index in 0..row_count {
            let in_chunk = row_index >= row_start && row_index < row_end;
            all_projected.push(project_row(row_index, in_chunk, window));
        }
        // 首次锁定列宽时对当前聚焦单元格单独用未展开定界符的投影测量，防止首次点击长链接撑宽列。
        let measured = if let Some((ar, ac)) = active_cell_id
            && editor_focused
            && let Some(rel) = raw_spans.get(ar).and_then(|r| r.get(ac))
        {
            let text_color = if ar == 0 || ac == 0 {
                theme.text.primary
            } else {
                theme.text.secondary
            };
            let span = (range.start + rel.start)..(range.start + rel.end);
            let unrevealed = host.project_cell_text(
                span,
                syntax,
                text_color,
                ar == 0,
                None,
                false,
                false,
                true,
                &theme,
                window,
                cx,
            );
            measure_col_widths(
                host,
                table,
                &all_projected,
                Some(((ar, ac), &unrevealed)),
                min_table_w,
                theme,
                window,
            )
        } else {
            measure_col_widths(host, table, &all_projected, None, min_table_w, theme, window)
        };
        let has_pending_image = all_projected.iter().flatten().flatten().any(|proj| {
            proj.rich
                .as_ref()
                .is_some_and(|rich| host.rich_cell_has_pending_image(rich))
        });
        if !has_pending_image && can_use_width_cache {
            let mut wcache = grid.width_cache.borrow_mut();
            if wcache.len() >= super::state::MAX_TABLE_FRAME_CACHE && !wcache.contains_key(&start) {
                wcache.clear();
            }
            wcache.insert(
                start,
                super::state::CachedTableWidths {
                    key: width_cache_key,
                    widths: measured.clone(),
                },
            );
        }
        if selected.is_some() && !measure_only && !has_pending_image {
            *grid.locked_widths.borrow_mut() = Some(LockedColWidths {
                table_start: start,
                available_width: f32::from(min_table_w),
                col_count: columns,
                widths: measured.clone(),
            });
        }
        let chunk_rows = all_projected
            .into_iter()
            .skip(row_start)
            .take(row_end.saturating_sub(row_start))
            .collect();
        (measured, chunk_rows)
    };
    let total_inner_w = col_widths.iter().copied().fold(px(0.), |acc, w| acc + w);

    let (scroll_handle, scroll_x) = grid.sync_chunk_scroll(start, row_start);

    let active_reorder = grid.reorder.as_ref().filter(|drag| drag.table == start);
    let active_settle = grid.settle.as_ref().filter(|settle| settle.table == start);
    let scale = host.editor_scale();
    let grid_font_size = scale.grid_font_size();
    let row_line_h = scale.grid_row_line_h();
    let cell_pad_y = scale.cell_pad_y();
    let default_row_h = row_line_h + cell_pad_y * 2.;

    if !measure_only {
        grid.layouts.borrow_mut().insert(
            start,
            TableLayoutFallback {
                table_width: f32::from(total_inner_w.max(width - px(2.))),
                scroll_x: f32::from(scroll_x),
                default_row_h,
                row_count,
                col_widths: col_widths.iter().map(|w| f32::from(*w)).collect(),
            },
        );
    }

    let render_epoch = host.render_epoch();
    let metrics_ref = grid.metrics.clone();
    let mut table_rows_el = div()
        .relative()
        .w(total_inner_w.max(width - px(2.)))
        .flex()
        .flex_col()
        .when(!measure_only, |el| {
            el.child(
                canvas(
                    move |bounds, _, _| {
                        let mut map = metrics_ref.borrow_mut();
                        let entry = map.entry(start).or_default();
                        entry.ensure_epoch(render_epoch, row_count, columns);
                        entry.merge_table_bounds(bounds, row_start);
                    },
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0(),
            )
        });

    let owner_for_hover_clear = entity.clone();
    let owner_for_scroll_down = entity.clone();
    let range_for_scroll_down = range.clone();
    let table_scroll_id: SharedString = format!("table:{start}:{row_start}").into();
    let mut scroll_box = div()
        .id(table_scroll_id)
        .w_full()
        .border_l_1()
        .border_r_1()
        .when(is_first_chunk, |el| el.border_t_1().rounded_t(px(8.)))
        .when(is_last_chunk, |el| el.border_b_1().rounded_b(px(8.)))
        .border_color(theme.borders.subtle)
        .bg(theme.surfaces.window_bg)
        .overflow_x_scroll()
        .track_scroll(&scroll_handle)
        .text_size(px(grid_font_size))
        .line_height(px(row_line_h))
        .cursor(CursorStyle::Arrow)
        .when(is_chunked, |el| {
            let owner_sync = entity.clone();
            el.on_scroll_wheel(move |event: &ScrollWheelEvent, _, cx| {
                let dx = match event.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.x),
                    ScrollDelta::Lines(p) => p.x,
                };
                if dx.abs() > 1e-4 {
                    owner_sync.update(cx, |_, cx| cx.notify());
                }
            })
        })
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let pos = event.position;
            let extend = event.modifiers.shift;
            let click_count = event.click_count;
            let fallback_range = range_for_scroll_down.clone();
            owner_for_scroll_down.update(cx, |this, cx| {
                let anchor = this.doc_selection().anchor;
                if let Some(hit) = hit_table_at(this, pos, anchor) {
                    actions::grid_focus_cell(
                        this,
                        hit.table_range,
                        hit.cell,
                        pos,
                        click_count,
                        extend,
                        window,
                        cx,
                    );
                } else {
                    actions::grid_focus_cell(
                        this,
                        fallback_range,
                        (row_start, 0),
                        pos,
                        click_count,
                        extend,
                        window,
                        cx,
                    );
                }
            });
        })
        .on_hover(move |hovered, _, cx| {
            if !hovered {
                owner_for_hover_clear.update(cx, |this, cx| {
                    if this.table_state().hover_cell.is_some_and(|(t, _, _)| t == start) {
                        this.table_state_mut().hover_cell = None;
                        cx.notify();
                    }
                });
            }
        });

    for row_index in row_start..row_end {
        let cells = &table.rows[row_index];
        let local_row = row_index - row_start;
        let is_dragged_row =
            active_reorder.is_some_and(|d| d.axis == DragAxis::Row && d.from == row_index);
        let is_table_last_row = row_index + 1 == row_count;
        let row_metrics_ref = grid.metrics.clone();

        let row_key: SharedString = format!("grid-row:{start}:{row_index}").into();
        let mut row_el = div()
            .id(row_key)
            .relative()
            .flex()
            .w_full()
            .when(!is_table_last_row, |el| {
                el.border_b_1().border_color(theme.borders.subtle)
            })
            .when(row_index == 0, |el| {
                el.bg(theme.surfaces.head_bg)
                    .rounded_t(px(7.))
                    .when(is_table_last_row, |el| el.rounded_b(px(7.)))
                    .text_color(theme.text.primary)
                    .font_weight(FontWeight::BOLD)
            })
            .when(row_index > 0, |el| {
                el.bg(if row_index % 2 == 0 {
                    theme.surfaces.table_stripe
                } else {
                    theme.surfaces.window_bg
                })
                .when(is_table_last_row, |el| el.rounded_b(px(7.)))
            })
            .when(!measure_only, |el| {
                el.child(
                    canvas(
                        move |bounds, _, _| {
                            let mut map = row_metrics_ref.borrow_mut();
                            let entry = map.entry(start).or_default();
                            entry.ensure_epoch(render_epoch, row_count, columns);
                            entry.rows[row_index] = bounds;
                        },
                        |_, (), _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
            });

        for (column, cell) in cells.iter().enumerate() {
            let cell_id = (row_index, column);
            let is_last_col = column + 1 == columns;
            let cell_width = col_widths.get(column).copied().unwrap_or(px(120.));
            let alignment = table.alignment.get(column).copied().unwrap_or(Alignment::None);
            let is_dragged_col =
                active_reorder.is_some_and(|d| d.axis == DragAxis::Column && d.from == column);
            let cell_metrics_ref = grid.metrics.clone();

            let cell_span = raw_spans
                .get(row_index)
                .and_then(|row| row.get(column))
                .map(|s| (range.start + s.start)..(range.start + s.end))
                .unwrap_or(range.start..range.start);
            let cell_caret = if active_cell_id == Some(cell_id)
                && editor_focused
                && full_sel.range().is_empty()
            {
                Some((full_sel.head.clamp(cell_span.start, cell_span.end), caret_visible))
            } else {
                None
            };
            let proj_cell = chunk_projected
                .get(local_row)
                .and_then(|row| row.get(column))
                .and_then(|item| item.as_ref());
            let mut cell_el = render_cell(
                host,
                &range,
                cell_id,
                cell_span,
                cell,
                proj_cell,
                cell_caret,
                cell_width,
                columns,
                alignment,
                is_dragged_col,
                row_index == 0,
                is_table_last_row,
                is_last_col,
                !measure_only,
                theme,
                entity,
                window,
                cx,
            );

            // 每个可见分片的首行都刷新列边界，保证表头滚出视口后列命中依然精确。
            if row_index == row_start && !measure_only {
                cell_el = cell_el.child(
                    canvas(
                        move |bounds, _, _| {
                            let mut map = cell_metrics_ref.borrow_mut();
                            let entry = map.entry(start).or_default();
                            entry.ensure_epoch(render_epoch, row_count, columns);
                            entry.cols[column] = bounds;
                        },
                        |_, (), _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                );
            }

            let rendered_cell: AnyElement = if let Some(drag_st) = active_reorder
                && drag_st.axis == DragAxis::Column
            {
                if is_dragged_col {
                    let placeholder_h = drag_st
                        .row_heights
                        .get(row_index)
                        .copied()
                        .unwrap_or(default_row_h);
                    div()
                        .w(cell_width)
                        .flex_shrink_0()
                        .h(px(placeholder_h))
                        .bg(theme.accent.soft)
                        .when(column > 0, |el| el.border_l_1().border_color(theme.borders.subtle))
                        .into_any_element()
                } else if let Some(slot) = drag_st.anims.get(column).cloned() {
                    let anim_id: SharedString =
                        format!("col-shift:{start}:{row_index}:{column}:{}", slot.epoch).into();
                    cell_el
                        .with_animation(anim_id, anim::eased(anim::REORDER), move |el, delta| {
                            el.left(px(anim::lerp(slot.from, slot.to, delta)))
                        })
                        .into_any_element()
                } else {
                    cell_el.into_any_element()
                }
            } else if active_reorder.is_none()
                && let Some(settle) = active_settle
                && settle.axis == DragAxis::Column
                && let Some(&from_x) = settle.offsets.get(&column)
            {
                let settle_id: SharedString =
                    format!("col-settle:{start}:{row_index}:{column}:{}", settle.epoch).into();
                cell_el
                    .with_animation(settle_id, anim::eased(SETTLE_DURATION), move |el, delta| {
                        el.left(px(from_x * (1. - delta)))
                    })
                    .into_any_element()
            } else {
                cell_el.into_any_element()
            };

            row_el = row_el.child(rendered_cell);
        }

        let rendered_row: AnyElement = if let Some(drag_st) = active_reorder
            && drag_st.axis == DragAxis::Row
        {
            if is_dragged_row {
                let placeholder_h = drag_st
                    .slots
                    .get(row_index)
                    .map_or(px(row_line_h + cell_pad_y * 2.), |s| px(s.1));
                div()
                    .w_full()
                    .h(placeholder_h)
                    .bg(theme.accent.soft)
                    .border_y_1()
                    .border_color(fade(theme.accent.primary, 0.35))
                    .into_any_element()
            } else if let Some(slot) = drag_st.anims.get(row_index).cloned() {
                let anim_id: SharedString =
                    format!("row-shift:{start}:{row_index}:{}", slot.epoch).into();
                row_el
                    .with_animation(anim_id, anim::eased(anim::REORDER), move |el, delta| {
                        el.top(px(anim::lerp(slot.from, slot.to, delta)))
                    })
                    .into_any_element()
            } else {
                row_el.into_any_element()
            }
        } else if active_reorder.is_none()
            && let Some(settle) = active_settle
            && settle.axis == DragAxis::Row
            && let Some(&from_y) = settle.offsets.get(&row_index)
        {
            let settle_id: SharedString =
                format!("row-settle:{start}:{row_index}:{}", settle.epoch).into();
            row_el
                .with_animation(settle_id, anim::eased(SETTLE_DURATION), move |el, delta| {
                    el.top(px(from_y * (1. - delta)))
                })
                .into_any_element()
        } else {
            row_el.into_any_element()
        };

        table_rows_el = table_rows_el.child(rendered_row);
    }

    if let Some(drag_st) = active_reorder {
        let first_slot_top = drag_st.slots.get(row_start).map_or(0.0, |s| s.0);
        let first_slot_left = drag_st.slots.first().map_or(0.0, |s| s.0);
        let (target_slot_start, target_slot_size) = drag_st.slots[drag_st.target];
        let dragged_size = drag_st.slots[drag_st.from].1;
        match drag_st.axis {
            DragAxis::Row => {
                if (row_start..row_end).contains(&drag_st.target) {
                    let mut rel_top = target_slot_start - first_slot_top;
                    if drag_st.from < drag_st.target {
                        rel_top += target_slot_size - dragged_size;
                    }
                    table_rows_el = table_rows_el.child(
                        div()
                            .absolute()
                            .top(px(rel_top))
                            .left_0()
                            .right_0()
                            .h(px(dragged_size))
                            .bg(fade(theme.accent.primary, 0.08))
                            .border_y_1()
                            .border_color(fade(theme.accent.primary, 0.45)),
                    );
                }
            }
            DragAxis::Column => {
                let mut rel_left = target_slot_start - first_slot_left;
                if drag_st.from < drag_st.target {
                    rel_left += target_slot_size - dragged_size;
                }
                table_rows_el = table_rows_el.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(rel_left))
                        .w(px(dragged_size))
                        .bg(fade(theme.accent.primary, 0.08))
                        .border_x_1()
                        .border_color(fade(theme.accent.primary, 0.45)),
                );
            }
        }
    }

    scroll_box = scroll_box.child(table_rows_el);
    let viewport_metrics_ref = grid.metrics.clone();
    let mut table_shell = div()
        .relative()
        .w(width)
        .when(!measure_only, |el| {
            el.child(
                canvas(
                    move |bounds, _, _| {
                        let mut map = viewport_metrics_ref.borrow_mut();
                        let entry = map.entry(start).or_default();
                        entry.ensure_epoch(render_epoch, row_count, columns);
                        entry.merge_viewport_bounds(bounds);
                    },
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0(),
            )
        })
        .child(scroll_box);

    if total_inner_w > min_table_w + px(0.5) {
        let scrolled = f32::from(-scroll_x).max(0.0);
        let max_scroll = f32::from(total_inner_w - min_table_w).max(0.0);
        let left_alpha = (scrolled / OVERFLOW_FADE_W).clamp(0.0, 1.0);
        let right_alpha = ((max_scroll - scrolled) / OVERFLOW_FADE_W).clamp(0.0, 1.0);
        let edge_bg = theme.surfaces.window_bg;
        let top_inset = if is_first_chunk { px(1.) } else { px(0.) };
        let bottom_inset = if is_last_chunk { px(1.) } else { px(0.) };
        if left_alpha > 0.01 {
            table_shell = table_shell.child(
                div()
                    .absolute()
                    .top(top_inset)
                    .bottom(bottom_inset)
                    .left(px(1.))
                    .w(px(OVERFLOW_FADE_W))
                    .when(is_first_chunk, |el| el.rounded_tl(px(7.)))
                    .when(is_last_chunk, |el| el.rounded_bl(px(7.)))
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(fade(edge_bg, left_alpha), 0.),
                        linear_color_stop(fade(edge_bg, 0.), 1.),
                    )),
            );
        }
        if right_alpha > 0.01 {
            table_shell = table_shell.child(
                div()
                    .absolute()
                    .top(top_inset)
                    .bottom(bottom_inset)
                    .right(px(1.))
                    .w(px(OVERFLOW_FADE_W))
                    .when(is_first_chunk, |el| el.rounded_tr(px(7.)))
                    .when(is_last_chunk, |el| el.rounded_br(px(7.)))
                    .bg(linear_gradient(
                        270.,
                        linear_color_stop(fade(edge_bg, right_alpha), 0.),
                        linear_color_stop(fade(edge_bg, 0.), 1.),
                    )),
            );
        }
    }

    let metrics_snapshot = grid.metrics.borrow().get(&start).cloned();
    if !readonly && active_reorder.is_none() {
        let active_row = grid
            .hover_row_handle
            .filter(|(t, _)| *t == start)
            .map(|(_, r)| r)
            .or_else(|| {
                grid.hover_cell
                    .filter(|(t, _, _)| *t == start)
                    .map(|(_, r, _)| r)
            })
            .or_else(|| selected.map(|s| s.head.0));
        if row_count > 1
            && let Some(r) = active_row
            && r < row_count
            && (row_start..row_end).contains(&r)
        {
            let border_top = if is_first_chunk { px(1.) } else { px(0.) };
            let measured = metrics_snapshot.as_ref().and_then(|m| {
                let tb = m.chunk_bounds.get(&row_start).copied().or(m.table_bounds)?;
                let rb = m.rows.get(r).copied().filter(|b| b.size.height > px(0.))?;
                Some((rb.top() - tb.top() + border_top, rb.size.height))
            });
            let (top_rel, row_h) = match measured {
                Some(pair) => pair,
                None => {
                    if !measure_only {
                        let next_entity = entity.clone();
                        window.on_next_frame(move |_, cx| {
                            let _ = next_entity.update(cx, |_, cx| cx.notify());
                        });
                    }
                    (
                        px(default_row_h * (r - row_start) as f32) + border_top,
                        px(default_row_h),
                    )
                }
            };
            table_shell = table_shell.child(drag::row_drag_handle(
                start,
                r,
                top_rel,
                row_h,
                entity,
                cx,
            ));
        }

        let active_col = grid
            .hover_col_handle
            .filter(|(t, _)| *t == start)
            .map(|(_, c)| c)
            .or_else(|| {
                grid.hover_cell
                    .filter(|(t, _, _)| *t == start)
                    .map(|(_, _, c)| c)
            })
            .or_else(|| selected.map(|s| s.head.1));
        let show_col_handle = active_row
            .map_or(is_first_chunk, |r| (row_start..row_end).contains(&r));
        if show_col_handle
            && columns > 1
            && let Some(c) = active_col
            && let Some(&col_w) = col_widths.get(c)
        {
            let mut col_x = px(0.);
            for w in &col_widths[..c] {
                col_x += *w;
            }
            let raw_left = col_x + scroll_x + px(1.);
            let vis_left = raw_left.max(px(1.));
            let vis_right = (raw_left + col_w).min((width - px(1.)).max(px(1.)));
            let vis_w = vis_right - vis_left;
            if vis_w >= px(16.) {
                table_shell = table_shell.child(drag::col_drag_handle(
                    start,
                    c,
                    vis_left,
                    vis_w,
                    entity,
                    cx,
                ));
            }
        }
    }

    if let Some(drag_st) = active_reorder
        && (row_start..row_end).contains(&drag_st.anchor_row)
    {
        table_shell = table_shell.child(drag::render_drag_preview(
            table,
            &col_widths,
            scroll_x,
            drag_st,
            scale,
            cx,
        ));
        if !measure_only {
            let owner_move = entity.clone();
            let owner_up = entity.clone();
            let owner_fallback_up = entity.clone();
            table_shell = table_shell.child(
                canvas(
                    |_, _, _| (),
                    move |_, (), window, _| {
                        let owner_m = owner_move.clone();
                        let owner_f = owner_fallback_up.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            if event.pressed_button == Some(MouseButton::Left) {
                                owner_m.update(cx, |this, cx| {
                                    actions::handle_grid_mouse_move(this, event, cx);
                                });
                            } else {
                                owner_f.update(cx, |this, cx| {
                                    if this.table_state().reorder.is_some() {
                                        actions::handle_grid_mouse_up(this, window, cx);
                                    }
                                });
                            }
                        });
                        let owner_u = owner_up.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                                let handled = owner_u.update(cx, |this, cx| {
                                    if this.table_state().reorder.is_some() {
                                        actions::handle_grid_mouse_up(this, window, cx);
                                        true
                                    } else {
                                        false
                                    }
                                });
                                if handled {
                                    cx.stop_propagation();
                                }
                            }
                        });
                    },
                )
                .absolute()
                .size_0(),
            );
        }
    }

    if !readonly
        && selected.is_some()
        && full_sel.range().is_empty()
        && !host.is_text_dragging()
        && active_reorder.is_none()
        && !host.overlay_blocked()
        && let Some(selection) = selected
        && (row_start..row_end).contains(&selection.head.0)
        && let Some(bar) = toolbar::render_floating_toolbar(host, &range, table, selection, entity, cx)
    {
        let too_close_to_top = metrics_snapshot
            .as_ref()
            .and_then(|m| m.chunk_bounds.get(&row_start).copied().or(m.table_bounds))
            .is_some_and(|b| f32::from(b.top()) < metrics::TITLEBAR_H + 8. + 34. + 26.);
        let (placement, gap) = if too_close_to_top {
            (PopoverPlacement::Below, 8.)
        } else {
            (PopoverPlacement::Above, 26.)
        };
        table_shell = table_shell.child(
            div()
                .absolute()
                .inset_0()
                .child(
                    DeferredPopoverPin::new(bar)
                        .fill_anchor()
                        .placement(placement)
                        .align(PopoverAlign::Start)
                        .gap(gap)
                        .priority(1),
                ),
        );
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .when(top_pad > 0., |el| el.pt(px(top_pad)))
        .child(table_shell)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_cell<H: TableHost>(
    host: &H,
    range: &Range<usize>,
    cell_id: (usize, usize),
    cell_span: Range<usize>,
    cell: &str,
    projected: Option<&ProjectedCell<H::RichCellProjection>>,
    cell_caret: Option<(usize, bool)>,
    cell_width: Pixels,
    columns: usize,
    alignment: Alignment,
    is_dragged_col: bool,
    is_header: bool,
    is_last_row: bool,
    is_last_col: bool,
    record_layout: bool,
    theme: Theme,
    entity: &Entity<H>,
    window: &Window,
    cx: &App,
) -> Stateful<Div> {
    let start = range.start;
    let (row_index, column) = cell_id;
    let readonly = host.is_readonly();

    let text_color = if is_header || column == 0 {
        theme.text.primary
    } else {
        theme.text.secondary
    };

    let scale = host.editor_scale();
    let grid_font_size = scale.grid_font_size();
    let row_line_h = scale.grid_row_line_h();
    let cell_pad_x = scale.cell_pad_x();
    let cell_pad_y = scale.cell_pad_y();
    let cell_key: SharedString =
        format!("cell:{start}:{}", row_index * columns.max(1) + column).into();
    let mut element = div()
        .id(cell_key)
        .relative()
        .w(cell_width)
        .flex_shrink_0()
        .flex()
        .flex_col()
        .justify_center()
        .min_h(px(row_line_h + cell_pad_y * 2.))
        .when(column > 0, |el| el.border_l_1().border_color(theme.borders.subtle))
        .px(px(cell_pad_x))
        .py(px(cell_pad_y))
        .text_color(text_color)
        .cursor(CursorStyle::IBeam)
        .when(is_header && column == 0, |el| el.rounded_tl(px(7.)))
        .when(is_header && is_last_col, |el| el.rounded_tr(px(7.)))
        .when(is_last_row && column == 0, |el| el.rounded_bl(px(7.)))
        .when(is_last_row && is_last_col, |el| el.rounded_br(px(7.)));

    if !readonly {
        let owner_hover = entity.clone();
        element = element.on_hover(move |hovered, _, cx| {
            let hovered = *hovered;
            owner_hover.update(cx, |this, cx| {
                if this.is_readonly() {
                    return;
                }
                if hovered {
                    if this.table_state().hover_cell != Some((start, row_index, column)) {
                        this.table_state_mut().hover_cell = Some((start, row_index, column));
                        cx.notify();
                    }
                } else if this.table_state().hover_cell == Some((start, row_index, column)) {
                    this.table_state_mut().hover_cell = None;
                    cx.notify();
                }
            });
        });
    }

    let range_clone = range.clone();
    let range_right = range.clone();
    let owner_down = entity.clone();
    let owner_right = entity.clone();
    element = element
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let extend = event.modifiers.shift;
            let click_pos = event.position;
            let click_count = event.click_count;
            owner_down.update(cx, |this, cx| {
                actions::grid_focus_cell(
                    this,
                    range_clone.clone(),
                    cell_id,
                    click_pos,
                    click_count,
                    extend,
                    window,
                    cx,
                );
            });
        })
        .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let click_pos = event.position;
            owner_right.update(cx, |this, cx| {
                actions::grid_right_click_cell(
                    this,
                    range_right.clone(),
                    cell_id,
                    click_pos,
                    window,
                    cx,
                );
            });
        });

    if !is_dragged_col {
        let aligned = if let Some(proj) = projected {
            let mut box_el = div()
                .w_full()
                .min_h(px(row_line_h))
                .line_height(px(row_line_h))
                .text_size(px(grid_font_size))
                .when(alignment == Alignment::Center, |el| el.text_center())
                .when(alignment == Alignment::Right, |el| el.text_right());
            if let Some(rich) = &proj.rich {
                let border = px(if column == 0 { 0. } else { 1. });
                let width = (cell_width - px(cell_pad_x * 2.) - border).max(px(1.));
                box_el = box_el.child(host.render_rich_cell(
                    start,
                    cell_id,
                    cell_span,
                    rich,
                    proj.selection.clone(),
                    cell_caret,
                    width,
                    alignment,
                    record_layout,
                    theme,
                    entity,
                    window,
                    cx,
                ));
            } else if !proj.display.is_empty() {
                box_el = box_el.child(StyledText::new(proj.display.clone()).with_runs(proj.runs.clone()));
            }
            box_el
        } else {
            let text = cell.replace("\\|", "|");
            div()
                .w_full()
                .min_h(px(row_line_h))
                .line_height(px(row_line_h))
                .flex()
                .items_center()
                .when(alignment == Alignment::Center, |el| el.justify_center())
                .when(alignment == Alignment::Right, |el| el.justify_end())
                .child(text)
        };
        element = element.child(aligned);
    }

    element
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::{valid_row_index_for_y, visible_col_index_for_x};

    #[test]
    fn valid_row_index_skips_unmeasured_default_bounds() {
        let rows = vec![
            Bounds::new(point(px(100.), px(40.)), size(px(300.), px(32.))),
            Bounds::default(),
            Bounds::new(point(px(100.), px(104.)), size(px(300.), px(32.))),
        ];
        // 命中第 0 行
        assert_eq!(valid_row_index_for_y(&rows, px(55.)), Some(0));
        // 命中空默认行的 Y 区间时应落到后续第一个有效行（第 2 行），不误用 0 高度边界
        assert_eq!(valid_row_index_for_y(&rows, px(90.)), Some(2));
        // 全部为默认空边界时返回 None
        assert_eq!(valid_row_index_for_y(&[Bounds::default()], px(50.)), None);
    }

    #[test]
    fn visible_col_index_clips_scrolled_columns_and_margins() {
        let viewport = Bounds::new(point(px(100.), px(40.)), size(px(200.), px(100.)));
        // 宽表向左滚动 120px：第 0 列完全滚出左侧，第 1/2 列在视口内，第 3 列完全滚出右侧
        let cols = vec![
            Bounds::new(point(px(-20.), px(40.)), size(px(100.), px(32.))),
            Bounds::new(point(px(80.), px(40.)), size(px(120.), px(32.))),
            Bounds::new(point(px(200.), px(40.)), size(px(120.), px(32.))),
            Bounds::new(point(px(320.), px(40.)), size(px(120.), px(32.))),
        ];
        // 左侧空白页边距应命中当前最左可见列（第 1 列），不误命中滚出左侧的第 0 列
        assert_eq!(visible_col_index_for_x(&cols, viewport, px(20.)), Some(1));
        // 视口内准确命中第 1 列与第 2 列
        assert_eq!(visible_col_index_for_x(&cols, viewport, px(150.)), Some(1));
        assert_eq!(visible_col_index_for_x(&cols, viewport, px(250.)), Some(2));
        // 右侧空白页边距应命中当前最右可见列（第 2 列），不误命中滚出右侧的第 3 列
        assert_eq!(visible_col_index_for_x(&cols, viewport, px(450.)), Some(2));
    }
}
