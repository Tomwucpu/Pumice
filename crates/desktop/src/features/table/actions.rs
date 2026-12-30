//! 表格单元格富文本选区编辑、行列增删、Typora 风格键盘导航与拖拽重排提交逻辑。

use std::ops::Range;

use gpui::*;
use pumice_core::{MarkdownOptions, Selection, Table, markdown_to_html, plain_text_slice};

use super::{
    TableHost,
    state::{Cell, DragAxis, GridSelection, ReorderDrag, SettleAnim, SlotAnim},
};

pub fn grid_toggle_source<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    let offset = host
        .table_state()
        .selected
        .map(|s| s.start)
        .unwrap_or_else(|| host.doc_selection_range().end);
    let Some(range) = host
        .view_syntax()
        .and_then(|syntax| syntax.tables.iter().find(|t| t.contains(&offset)))
        .cloned()
    else {
        return;
    };
    {
        let state = host.table_state_mut();
        if !state.source_tables.remove(&range.start) {
            state.source_tables.insert(range.start);
        }
    }
    clear_grid_selection(host);
    host.set_caret(range.start);
    host.reveal_offset(range.start);
    host.focus_editor(window);
    cx.notify();
}

pub fn grid_insert_row<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    grid_change(host, window, cx, |table, selection| {
        let pos = table.insert_row(selection.head.0 + 1);
        selection.head.0 = pos;
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_insert_row_above<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    grid_change(host, window, cx, |table, selection| {
        let col = selection.head.1;
        let pos = table.insert_row(selection.head.0);
        selection.head = (pos, col);
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_remove_row<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    grid_change(host, window, cx, |table, selection| {
        if table.remove_row(selection.head.0) {
            selection.head.0 = selection.head.0.min(table.rows.len() - 1);
        }
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_insert_column<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        let pos = table.insert_column(selection.head.1 + 1);
        selection.head.1 = pos;
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_insert_column_before<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        let row = selection.head.0;
        let pos = table.insert_column(selection.head.1);
        selection.head = (row, pos);
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_insert_column_after<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    grid_insert_column(host, window, cx);
}

pub fn grid_move_row_up<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    let mut moved = false;
    grid_change(host, window, cx, |table, selection| {
        // 保护表头行（第 0 行）不可被上移或被第 1 行顶替。
        if selection.head.0 > 1 && table.move_row(selection.head.0, selection.head.0 - 1) {
            selection.head.0 -= 1;
            moved = true;
        }
    });
    if moved {
        focus_selected_cell_start(host, window, cx);
    }
}

pub fn grid_move_row_down<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    let mut moved = false;
    grid_change(host, window, cx, |table, selection| {
        if selection.head.0 > 0
            && selection.head.0 + 1 < table.rows.len()
            && table.move_row(selection.head.0, selection.head.0 + 1)
        {
            selection.head.0 += 1;
            moved = true;
        }
    });
    if moved {
        focus_selected_cell_start(host, window, cx);
    }
}

pub fn grid_move_column_left<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    let mut moved = false;
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        if selection.head.1 > 0 && table.move_column(selection.head.1, selection.head.1 - 1) {
            selection.head.1 -= 1;
            moved = true;
        }
    });
    if moved {
        focus_selected_cell_start(host, window, cx);
    }
}

pub fn grid_move_column_right<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    let mut moved = false;
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        if selection.head.1 + 1 < table.alignment.len()
            && table.move_column(selection.head.1, selection.head.1 + 1)
        {
            selection.head.1 += 1;
            moved = true;
        }
    });
    if moved {
        focus_selected_cell_start(host, window, cx);
    }
}

/// 将整张表格同时以语义 HTML（`CF_HTML`）与 Markdown 文本写入剪贴板。
pub fn grid_copy_table<H: TableHost>(
    host: &H,
    fallback_range: Option<Range<usize>>,
    md_opts: MarkdownOptions,
    cx: &mut Context<H>,
) -> bool {
    let table = grid_data(host).map(|(_, _, t)| t).or_else(|| {
        let range = fallback_range?;
        if range.end > host.doc_len() {
            return None;
        }
        Table::parse_with(&host.doc_slice(range), host.inline_math_enabled())
    });
    let Some(table) = table else {
        return false;
    };
    let html = pumice_core::table_to_clipboard_html(&table, md_opts);
    let plain = table.encode("\n").trim_end_matches('\n').to_owned();
    if crate::ui::clipboard::write_html_and_plain(&html, &plain).is_err() {
        cx.write_to_clipboard(ClipboardItem::new_string(plain));
    }
    true
}

/// 美化当前表格 Markdown 源码（按列宽对齐 `|`），原地替换并保留当前选中单元格。
pub fn grid_reformat_table<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) -> bool {
    if host.is_readonly() {
        return false;
    }
    let Some((mut selected, range, table)) = grid_data(host) else {
        return false;
    };
    let source = host.doc_slice(range.clone());
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let pretty = table.encode_pretty_for_source(&source, newline);
    if pretty == source {
        host.focus_editor(window);
        return false;
    }
    if Table::parse_with(&pretty, host.inline_math_enabled()).as_ref() != Some(&table) {
        return false;
    }
    host.replace_table(range, &pretty, cx);
    selected.end = selected.start + pretty.len();
    host.table_state_mut().selected = Some(selected);
    let _ = sync_active_span(host);
    host.focus_editor(window);
    cx.notify();
    true
}

/// 右键命中表格单元格：若落在已有文本选区内（含单格、跨格或跨表外）则保留选区，否则在编辑态下切焦到该格。
pub fn grid_right_click_cell<H: TableHost>(
    host: &mut H,
    range: Range<usize>,
    cell: Cell,
    click_pos: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    host.dismiss_external_reveals();
    let start = range.start;
    let table_range = host
        .view_syntax()
        .and_then(|s| s.tables.iter().find(|t| t.start == start).cloned())
        .unwrap_or(range);

    if !host.is_readonly() {
        let span = raw_cell_span_for(host, &table_range, cell).unwrap_or(start..start);
        let hit_off = host
            .cell_hit_offset(start, cell, click_pos)
            .map(|o| o.clamp(span.start, span.end));
        let doc_sel = host.doc_selection().range();
        let keep_selection = !doc_sel.is_empty()
            && hit_off.map_or_else(
                || doc_sel.start < span.end && span.start < doc_sel.end,
                |at| doc_sel.start <= at && at <= doc_sel.end,
            );

        if !keep_selection {
            let hit_offset = hit_off.unwrap_or(span.end);
            let is_new_table = host
                .table_state()
                .selected
                .is_none_or(|current| current.start != start);
            if is_new_table {
                let state = host.table_state_mut();
                state.toolbar_gen += 1;
                state.unlock_widths();
            }
            {
                let state = host.table_state_mut();
                state.selected = Some(GridSelection {
                    start,
                    end: table_range.end,
                    head: cell,
                });
                state.active_span = Some(span);
                state.preferred_x = None;
            }
            host.set_selection(Selection::caret(hit_offset), false);
            cx.notify();
        }
    }

    host.open_table_context_menu(table_range, cell, click_pos, window, cx);
}

pub fn grid_remove_column<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        if table.remove_column(selection.head.1) {
            selection.head.1 = selection.head.1.min(table.alignment.len() - 1);
        }
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_delete_table<H: TableHost>(
    host: &mut H,
    fallback_range: Range<usize>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    let range = host
        .table_state()
        .selected
        .map(|s| s.start..s.end)
        .unwrap_or(fallback_range);
    clear_grid_selection(host);
    if range.end <= host.doc_len() {
        host.delete_table_range(range, cx);
    }
    host.focus_editor(window);
    cx.notify();
}

pub fn start_reorder<H: TableHost>(
    host: &mut H,
    table: usize,
    axis: DragAxis,
    index: usize,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    host.dismiss_external_reveals();
    grid_commit(host, window, cx);
    let metrics = host.table_state().metrics.borrow().get(&table).cloned();
    let fallback = host.table_state().layouts.borrow().get(&table).cloned();

    let metrics_slots = metrics.as_ref().and_then(|m| match axis {
        DragAxis::Row => m.row_drag_slots(fallback.as_ref()),
        DragAxis::Column => {
            let slots: Vec<_> = m
                .cols
                .iter()
                .map(|b| (f32::from(b.left()), f32::from(b.size.width)))
                .collect();
            let len_ok = fallback
                .as_ref()
                .is_none_or(|f| f.col_widths.len() == slots.len());
            (!slots.is_empty() && len_ok && slots.iter().all(|(_, width)| *width > 0.5))
                .then_some(slots)
        }
    });

    let Some(slots) = metrics_slots.or_else(|| {
        fallback.as_ref().map(|f| match axis {
            DragAxis::Row => f.row_slots(),
            DragAxis::Column => f.col_slots(),
        })
    }) else {
        return;
    };

    if index >= slots.len() || slots.len() <= 1 {
        return;
    }

    let row_heights = match axis {
        DragAxis::Row => slots.iter().map(|&(_, height)| height).collect(),
        DragAxis::Column => metrics
            .as_ref()
            .and_then(|m| {
                let h: Vec<f32> = m.rows.iter().map(|b| f32::from(b.size.height)).collect();
                let len_ok = fallback.as_ref().is_none_or(|f| h.len() == f.row_count);
                (!h.is_empty() && len_ok && h.iter().all(|&v| v > 0.5)).then_some(h)
            })
            .or_else(|| fallback.as_ref().map(|f| f.row_heights()))
            .unwrap_or_default(),
    };

    let table_width = metrics
        .as_ref()
        .and_then(|m| m.table_bounds)
        .map(|b| f32::from(b.size.width))
        .filter(|&w| w > 1.0)
        .or_else(|| fallback.map(|f| f.table_width))
        .unwrap_or(200.0);

    let anchor_row = match axis {
        DragAxis::Row => index,
        DragAxis::Column => host
            .table_state()
            .hover_cell
            .filter(|(t, _, _)| *t == table)
            .map(|(_, r, _)| r)
            .or_else(|| {
                host.table_state()
                    .selected
                    .filter(|s| s.start == table)
                    .map(|s| s.head.0)
            })
            .or_else(|| {
                metrics.as_ref().and_then(|m| {
                    m.rows
                        .iter()
                        .position(|b| b.size.height > px(0.5))
                })
            })
            .unwrap_or(0),
    };
    let anims = vec![SlotAnim::at_rest(0.0); slots.len()];
    let state = host.table_state_mut();
    state.hover_row_handle = None;
    state.hover_col_handle = None;
    state.reorder = Some(ReorderDrag {
        table,
        axis,
        from: index,
        target: index,
        anchor_row,
        start_pos: position,
        current_pos: position,
        slots,
        row_heights,
        anims,
        table_width,
    });
    state.settle = None;
    cx.notify();
}

pub fn handle_grid_mouse_move<H: TableHost>(
    host: &mut H,
    event: &MouseMoveEvent,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    let state = host.table_state_mut();
    if let Some(drag) = &mut state.reorder
        && event.pressed_button == Some(MouseButton::Left)
    {
        if drag.current_pos == event.position {
            return;
        }
        drag.update_position(event.position);
        cx.notify();
    }
}

pub fn handle_grid_mouse_up<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        if host.table_state_mut().reorder.take().is_some() {
            cx.notify();
        }
        return;
    }
    let mut changed = false;
    if let Some(mut drag) = host.table_state_mut().reorder.take() {
        changed = true;
        let offsets = drag.settle_offsets(std::time::Instant::now());
        let start = drag.table;
        let from = drag.from;
        let target = drag.target;
        let axis = drag.axis;
        if from != target {
            let range_end = host
                .view_syntax()
                .and_then(|s| s.tables.iter().find(|t| t.start == start).map(|t| t.end))
                .or_else(|| {
                    host.table_state()
                        .selected
                        .filter(|s| s.start == start)
                        .map(|s| s.end)
                });
            if let Some(end) = range_end {
                if axis == DragAxis::Column {
                    host.table_state_mut().unlock_widths();
                }
                let prev_selected = host.table_state().selected.filter(|s| s.start == start);
                let mut next_selected = prev_selected.unwrap_or(GridSelection {
                    start,
                    end,
                    head: (0, 0),
                });
                if axis == DragAxis::Row {
                    next_selected.head.0 = target;
                } else {
                    next_selected.head.1 = target;
                }
                host.table_state_mut().selected = Some(next_selected);
                grid_change(host, window, cx, |table, selection| match axis {
                    DragAxis::Row => {
                        if table.move_row(from, target) {
                            selection.head.0 = target;
                        }
                    }
                    DragAxis::Column => {
                        if table.move_column(from, target) {
                            selection.head.1 = target;
                        }
                    }
                });
                focus_selected_cell_start_without_reveal(host, window, cx);
                if prev_selected.is_none() {
                    host.table_state_mut().toolbar_gen += 1;
                }
            }
        }
        if !offsets.is_empty() {
            let state = host.table_state_mut();
            state.settle_epoch += 1;
            let epoch = state.settle_epoch;
            state.settle = Some(SettleAnim {
                table: start,
                axis,
                offsets,
                epoch,
            });
        }
    }
    if changed {
        cx.notify();
    }
}

fn grid_data<H: TableHost>(host: &H) -> Option<(GridSelection, Range<usize>, Table)> {
    let selection = host.table_state().selected?;
    let range = selection.start..selection.end;
    if range.end > host.doc_len() {
        return None;
    }
    let table = Table::parse_with(&host.doc_slice(range.clone()), host.inline_math_enabled())?;
    Some((selection, range, table))
}

fn raw_cell_span_for<H: TableHost>(host: &H, table_range: &Range<usize>, cell: Cell) -> Option<Range<usize>> {
    if table_range.end > host.doc_len() {
        return None;
    }
    let source = host.doc_slice(table_range.clone());
    let spans = Table::raw_cell_spans_with(&source, host.inline_math_enabled());
    let rel = spans.get(cell.0)?.get(cell.1)?;
    Some((table_range.start + rel.start)..(table_range.start + rel.end))
}

pub(crate) fn sync_active_span<H: TableHost>(host: &mut H) -> Option<Range<usize>> {
    let selected = host.table_state().selected?;
    let range = selected.start..selected.end;
    let span = raw_cell_span_for(host, &range, selected.head);
    let doc_sel = host.doc_selection().range();
    let within_single = span
        .as_ref()
        .is_some_and(|s| doc_sel.start >= s.start && doc_sel.end <= s.end);
    host.table_state_mut().active_span = if within_single { span.clone() } else { None };
    within_single.then_some(span).flatten()
}

/// 在表格的 `raw_cell_spans` 中定位包含或最接近 `offset` 的单元格坐标与绝对跨度。
fn cell_at_or_nearest_offset(
    table_start: usize,
    spans: &[Vec<Range<usize>>],
    offset: usize,
) -> Option<(Cell, Range<usize>)> {
    let mut best: Option<(usize, Cell, Range<usize>)> = None;
    for (r, row) in spans.iter().enumerate() {
        for (c, rel) in row.iter().enumerate() {
            let abs = (table_start + rel.start)..(table_start + rel.end);
            if abs.start <= offset && offset <= abs.end {
                return Some(((r, c), abs));
            }
            let dist = if offset < abs.start {
                abs.start - offset
            } else {
                offset - abs.end
            };
            if best.as_ref().is_none_or(|(d, _, _)| dist < *d) {
                best = Some((dist, (r, c), abs));
            }
        }
    }
    best.map(|(_, cell, abs)| (cell, abs))
}

fn clear_grid_selection_preserving_drag<H: TableHost>(host: &mut H) {
    let state = host.table_state_mut();
    state.selected = None;
    state.active_span = None;
    state.preferred_x = None;
}

/// 撤销/重做、拖选或外部选区跳转后，按最新光标/选区同步活跃单元格：
/// - 选区完全落在单格内：保留 `selected` 与 `active_span`；
/// - 选区跨同表多格：保留 `selected` 指向 `head` 格并清空 `active_span`；
/// - 选区跨出表格或位于只读/源码模式：退出表格聚焦（不中断正在进行的文本拖拽）。
pub fn sync_table_after_selection_change<H: TableHost>(host: &mut H) {
    if host.editor_source() || host.is_readonly() {
        clear_grid_selection_preserving_drag(host);
        return;
    }
    let full = host.doc_selection();
    let sel_range = full.range();
    let Some(table_range) = host.view_syntax().and_then(|syntax| {
        syntax
            .tables
            .iter()
            .find(|t| t.contains(&sel_range.start) && sel_range.end <= t.end)
            .cloned()
    }) else {
        clear_grid_selection_preserving_drag(host);
        return;
    };
    if host.table_state().source_tables.contains(&table_range.start) {
        clear_grid_selection_preserving_drag(host);
        return;
    }
    let source = host.doc_slice(table_range.clone());
    let spans = Table::raw_cell_spans_with(&source, host.inline_math_enabled());
    let Some((cell, abs)) = cell_at_or_nearest_offset(table_range.start, &spans, full.head) else {
        clear_grid_selection_preserving_drag(host);
        return;
    };
    let prev_table = host.table_state().selected.map(|s| s.start);
    if prev_table != Some(table_range.start) {
        if !host.is_text_dragging() {
            if sel_range.is_empty() {
                host.table_state_mut().toolbar_gen += 1;
            }
            host.table_state_mut().unlock_widths();
        }
    }
    let within_single = sel_range.start >= abs.start && sel_range.end <= abs.end;
    let state = host.table_state_mut();
    state.selected = Some(GridSelection {
        start: table_range.start,
        end: table_range.end,
        head: cell,
    });
    state.active_span = within_single.then_some(abs);
}

fn focus_cell_with_selection<H: TableHost>(
    host: &mut H,
    range: Range<usize>,
    cell: Cell,
    selection_in_cell: impl FnOnce(Range<usize>) -> Selection,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let is_new_table = host
        .table_state()
        .selected
        .is_none_or(|current| current.start != range.start);
    if is_new_table {
        let state = host.table_state_mut();
        state.toolbar_gen += 1;
        state.unlock_widths();
    }
    let span = raw_cell_span_for(host, &range, cell).unwrap_or(range.start..range.start);
    let sel = selection_in_cell(span.clone());
    {
        let state = host.table_state_mut();
        state.selected = Some(GridSelection {
            start: range.start,
            end: range.end,
            head: cell,
        });
        state.active_span = Some(span);
        state.preferred_x = None;
    }
    host.set_selection(sel, false);
    host.reveal_keyboard_cell(range.start, cell);
    host.focus_editor(window);
    cx.notify();
}

fn focus_selected_cell_start<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    let Some((selected, range, _)) = grid_data(host) else {
        return;
    };
    let span = raw_cell_span_for(host, &range, selected.head).unwrap_or(range.start..range.start);
    host.table_state_mut().active_span = Some(span.clone());
    host.table_state_mut().preferred_x = None;
    host.set_selection(Selection::caret(span.start), false);
    host.reveal_keyboard_cell(range.start, selected.head);
    host.focus_editor(window);
    cx.notify();
}

fn focus_selected_cell_start_without_reveal<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let Some((selected, range, _)) = grid_data(host) else {
        return;
    };
    let span = raw_cell_span_for(host, &range, selected.head).unwrap_or(range.start..range.start);
    host.table_state_mut().active_span = Some(span.clone());
    host.table_state_mut().preferred_x = None;
    host.set_selection(Selection::caret(span.start), false);
    host.focus_editor(window);
    cx.notify();
}

/// 在表格内执行 `Enter` / `Ctrl+Enter` 前，若存在表内非空选区则先安全删除（兼容单格与同表跨格）。
fn delete_active_table_selection<H: TableHost>(host: &mut H, cx: &mut Context<H>) -> bool {
    let sel = host.doc_selection().range();
    if sel.is_empty() {
        return false;
    }
    if let Some(span) = sync_active_span(host)
        && sel.start >= span.start
        && sel.end <= span.end
    {
        host.replace_cell_span(sel.clone(), "", Selection::caret(sel.start), cx);
        return true;
    }
    if let Some((mut selected, range, _)) = grid_data(host)
        && sel.start >= range.start
        && sel.end <= range.end
    {
        let source = host.doc_slice(range.clone());
        if let Some((next_src, next_caret)) = Table::replace_selection_in_table_with(
            &source,
            range.start,
            sel,
            "",
            host.inline_math_enabled(),
        ) {
            host.replace_table(range, &next_src, cx);
            selected.end = selected.start + next_src.len();
            host.table_state_mut().selected = Some(selected);
            host.set_selection(Selection::caret(next_caret), false);
            sync_table_after_selection_change(host);
        }
        return true;
    }
    false
}

pub fn grid_focus_cell<H: TableHost>(
    host: &mut H,
    range: Range<usize>,
    cell: Cell,
    click_pos: Point<Pixels>,
    click_count: usize,
    extend: bool,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    host.dismiss_external_reveals();
    let start = range.start;
    let table_range = host
        .view_syntax()
        .and_then(|s| s.tables.iter().find(|t| t.start == start).cloned())
        .unwrap_or(range);
    let span = raw_cell_span_for(host, &table_range, cell).unwrap_or(start..start);
    let hit_offset = host
        .cell_hit_offset(start, cell, click_pos)
        .map(|o| o.clamp(span.start, span.end))
        .unwrap_or(span.end);

    // 只读模式：允许连续文本点选/双击选词/三击选格/拖拽与 Shift 扩选（供复制），不进入表格编辑态。
    if host.is_readonly() {
        clear_grid_selection_preserving_drag(host);
        let sel = if extend {
            Selection {
                anchor: host.doc_selection().anchor,
                head: hit_offset,
            }
        } else if click_count >= 3 {
            Selection {
                anchor: span.start,
                head: span.end,
            }
        } else if click_count == 2 {
            let wr = host.word_range_in(span, hit_offset);
            Selection {
                anchor: wr.start,
                head: wr.end,
            }
        } else {
            Selection::caret(hit_offset)
        };
        if click_count == 1 && !extend {
            host.start_cell_text_drag(click_pos, window, cx);
        } else {
            host.cancel_text_drag();
        }
        host.set_selection(sel, false);
        let focus_range = if sel.range().is_empty() {
            table_range
        } else {
            sel.range()
        };
        host.focus_readonly_range(focus_range, cx);
        host.focus_editor(window);
        cx.notify();
        return;
    }

    if extend {
        let sel = Selection {
            anchor: host.doc_selection().anchor,
            head: hit_offset,
        };
        host.cancel_text_drag();
        host.set_selection(sel, false);
        host.table_state_mut().preferred_x = None;
        sync_table_after_selection_change(host);
        host.focus_editor(window);
        cx.notify();
        return;
    }

    let is_new_table = host
        .table_state()
        .selected
        .is_none_or(|current| current.start != start);
    if is_new_table {
        let state = host.table_state_mut();
        state.toolbar_gen += 1;
        state.unlock_widths();
    }

    let sel = if click_count >= 3 {
        Selection {
            anchor: span.start,
            head: span.end,
        }
    } else if click_count == 2 {
        let wr = host.word_range_in(span.clone(), hit_offset);
        Selection {
            anchor: wr.start,
            head: wr.end,
        }
    } else {
        Selection::caret(hit_offset)
    };

    {
        let state = host.table_state_mut();
        state.selected = Some(GridSelection {
            start,
            end: table_range.end,
            head: cell,
        });
        state.active_span = Some(span);
        state.preferred_x = None;
    }
    if click_count == 1 {
        // 先于修改选区捕获按下前完整展开快照，保证点击与拖选过程零重排。
        host.start_cell_text_drag(click_pos, window, cx);
        host.set_selection(sel, false);
    } else {
        host.cancel_text_drag();
        host.set_selection(sel, false);
    }
    host.focus_editor(window);
    cx.notify();
}

pub fn grid_enter_down<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    let had_selection = delete_active_table_selection(host, cx);
    let Some((selection, range, table)) = grid_data(host) else {
        return;
    };
    if selection.head.0 + 1 >= table.rows.len() {
        host.exit_table_below(range, cx);
        host.focus_editor(window);
    } else {
        let target = (selection.head.0 + 1, selection.head.1);
        focus_cell_with_selection(
            host,
            range,
            target,
            |s| {
                if had_selection {
                    Selection::caret(s.start)
                } else {
                    Selection {
                        anchor: s.start,
                        head: s.end,
                    }
                }
            },
            window,
            cx,
        );
    }
}

pub fn grid_insert_line_break<H: TableHost>(
    host: &mut H,
    cx: &mut Context<H>,
) -> bool {
    if host.is_readonly() || !host.table_state().is_active() {
        return false;
    }
    let Some(span) = sync_active_span(host) else {
        return false;
    };
    let sel = host.doc_selection().range();
    let range = sel.start.clamp(span.start, span.end)..sel.end.clamp(span.start, span.end);
    let after = Selection::caret(range.start + "<br>".len());
    host.replace_cell_span(range, "<br>", after, cx);
    host.table_state_mut().preferred_x = None;
    true
}

pub fn grid_insert_row_below<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    let _ = delete_active_table_selection(host, cx);
    grid_change(host, window, cx, |table, selection| {
        let pos = table.insert_row(selection.head.0 + 1);
        selection.head = (pos, 0);
    });
    focus_selected_cell_start(host, window, cx);
}

/// 格首（含空单元格）按 `Backspace` / `Ctrl+Backspace`（对标 Typora 1.14.18）：
/// - 位于 `(0, 0)` 且整张表所有单元格均为空 → 删除整张表；
/// - 其余单元格 → 跳至阅读序上一单元格末尾；
/// - 位于 `(0, 0)` 且表非空 → 无操作。
pub fn grid_backspace_at_cell_start<H: TableHost>(host: &mut H, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    let Some((selection, range, table)) = grid_data(host) else {
        return;
    };
    let columns = table.alignment.len();
    let index = selection.head.0 * columns + selection.head.1;
    if index == 0 {
        if table.is_empty() {
            host.delete_whole_table_smart(range, cx);
        }
        return;
    }
    let prev = index - 1;
    let prev_cell = (prev / columns, prev % columns);
    let Some(prev_span) = raw_cell_span_for(host, &range, prev_cell) else {
        return;
    };
    host.table_state_mut().preferred_x = None;
    move_keyboard_cell(
        host,
        GridCaret {
            offset: prev_span.end,
            table: range,
            cell: prev_cell,
            span: prev_span,
        },
        false,
        cx,
    );
}

pub fn grid_remove_row_shortcut<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    if host
        .table_state()
        .selected
        .is_some_and(|selection| selection.head.0 == 0)
    {
        return;
    }
    let mut removed = false;
    grid_change(host, window, cx, |table, selection| {
        if selection.head.0 > 0 && table.remove_row(selection.head.0) {
            removed = true;
            selection.head.0 = selection.head.0.min(table.rows.len().saturating_sub(1));
        }
    });
    if removed {
        focus_selected_cell_start(host, window, cx);
    }
}

/// 计算表格渐进三段式全选的下一阶段选区：
/// - `Some((sel, Some(cell_span)))`：第 1 级，全选当前单元格；
/// - `Some((sel, None))`：第 2 级，扩选至整张表格；
/// - `None`：第 3 级，已覆盖整张表格，交由上层全选整篇文档。
fn next_progressive_table_select_all(
    table_range: &Range<usize>,
    spans: &[Vec<Range<usize>>],
    full: Selection,
) -> Option<(Selection, Cell, Option<Range<usize>>)> {
    let cur = full.range();
    let (cell, cell_span) = cell_at_or_nearest_offset(table_range.start, spans, full.head)?;

    let within_single_cell = cur.start >= cell_span.start && cur.end <= cell_span.end;
    if within_single_cell && !cell_span.is_empty() && cur != cell_span {
        return Some((
            Selection {
                anchor: cell_span.start,
                head: cell_span.end,
            },
            cell,
            Some(cell_span),
        ));
    }

    let first_cell_start = spans
        .first()
        .and_then(|r| r.first())
        .map_or(table_range.start, |s| table_range.start + s.start);
    let last_cell_end = spans
        .last()
        .and_then(|r| r.last())
        .map_or(table_range.end, |s| table_range.start + s.end);
    let covers_whole_table = (cur.start <= table_range.start && cur.end >= table_range.end)
        || (cur.start <= first_cell_start && cur.end >= last_cell_end);
    if !covers_whole_table {
        return Some((
            Selection {
                anchor: table_range.start,
                head: table_range.end,
            },
            cell,
            None,
        ));
    }

    None
}

/// 渐进三段式全选：当前单元格 → 整张表格 → 返回 `false` 由正文全选整文档。
///
/// 若当前选区已跨越多个单元格且尚未覆盖整张表格，则按一次直接扩选至整张表格，再按一次全选整文档。
pub fn grid_select_all<H: TableHost>(host: &mut H, cx: &mut Context<H>) -> bool {
    if host.editor_source() {
        return false;
    }
    let full = host.doc_selection();
    let cur = full.range();
    let Some(table_range) = host.view_syntax().and_then(|syntax| {
        syntax
            .tables
            .iter()
            .find(|t| t.contains(&cur.start) && cur.end <= t.end)
            .cloned()
    }) else {
        return false;
    };
    if host.table_state().source_tables.contains(&table_range.start) {
        return false;
    }
    let source = host.doc_slice(table_range.clone());
    let spans = Table::raw_cell_spans_with(&source, host.inline_math_enabled());
    let Some((next_sel, cell, active_span)) =
        next_progressive_table_select_all(&table_range, &spans, full)
    else {
        clear_grid_selection(host);
        return false;
    };

    if !host.is_readonly() {
        let state = host.table_state_mut();
        state.selected = Some(GridSelection {
            start: table_range.start,
            end: table_range.end,
            head: cell,
        });
        state.active_span = active_span;
    }
    host.set_selection(next_sel, false);
    if host.is_readonly() {
        host.focus_readonly_range(next_sel.range(), cx);
    }
    cx.notify();
    true
}

pub fn grid_escape<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.table_state_mut().reorder.take().is_some() {
        cx.notify();
        return;
    }
    let caret_fallback = host.table_state().selected.map(|s| s.start);
    clear_grid_selection(host);
    if host.doc_selection().range().is_empty()
        && let Some(start) = caret_fallback
        && host.doc_selection().head < start
    {
        host.set_caret(start);
    }
    host.focus_editor(window);
    cx.notify();
}

/// 编辑已实时写入主 `Document`，提交动作仅保留为兼容入口并同步最新活跃单元格跨度。
pub fn grid_commit<H: TableHost>(host: &mut H, _window: &mut Window, _cx: &mut Context<H>) {
    if host.table_state().is_active() {
        let _ = sync_active_span(host);
    }
}

pub fn grid_leave<H: TableHost>(host: &mut H, _window: &mut Window, _cx: &mut Context<H>) {
    let state = host.table_state();
    if !state.is_active() && state.reorder.is_none() {
        return;
    }
    clear_grid_selection(host);
}

pub fn clear_grid_selection<H: TableHost>(host: &mut H) {
    host.cancel_text_drag();
    let state = host.table_state_mut();
    state.selected = None;
    state.active_span = None;
    *state.locked_widths.borrow_mut() = None;
    state.preferred_x = None;
    state.reorder = None;
}

pub fn grid_change<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
    update: impl FnOnce(&mut Table, &mut GridSelection),
) {
    if host.is_readonly() {
        return;
    }
    let Some((mut selected, range, mut table)) = grid_data(host) else {
        return;
    };
    if selected.head.0 >= table.rows.len() || selected.head.1 >= table.alignment.len() {
        return;
    }
    let original = table.clone();
    update(&mut table, &mut selected);
    let source = host.doc_slice(range.clone());
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let encoded = table.encode_for_source(&source, newline);
    let col_count_changed = original.alignment.len() != table.alignment.len();
    if original != table
        && Table::parse_with(&encoded, host.inline_math_enabled()).as_ref() == Some(&table)
        && source != encoded
    {
        host.replace_table(range, &encoded, cx);
        selected.end = selected.start + encoded.len();
    }
    if col_count_changed {
        host.table_state_mut().unlock_widths();
    }
    host.table_state_mut().selected = Some(selected);
    let _ = sync_active_span(host);
    host.focus_editor(window);
    cx.notify();
}

pub fn grid_tab<H: TableHost>(
    host: &mut H,
    backward: bool,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    let Some((selection, mut range, table)) = grid_data(host) else {
        return;
    };
    let columns = table.alignment.len();
    let total = table.rows.len() * columns;
    let index = selection.head.0 * columns + selection.head.1;
    if backward && index == 0 {
        return;
    }
    let cell = if !backward && index + 1 >= total {
        grid_change(host, window, cx, |t, sel| {
            let pos = t.insert_row(t.rows.len());
            sel.head = (pos, 0);
        });
        let Some(selected) = host.table_state().selected else {
            return;
        };
        range = selected.start..selected.end;
        selected.head
    } else {
        let next = if backward { index - 1 } else { index + 1 };
        (next / columns, next % columns)
    };
    focus_cell_with_selection(
        host,
        range,
        cell,
        |s| Selection {
            anchor: s.start,
            head: s.end,
        },
        window,
        cx,
    );
}

#[derive(Clone, Copy)]
pub(crate) enum GridEntry {
    First,
    LastStart,
    LastEnd,
    Nearest,
}

pub(crate) struct GridCaret {
    pub offset: usize,
    table: Range<usize>,
    cell: Cell,
    span: Range<usize>,
}

impl GridCaret {
    pub(crate) fn extend_into_cell<H: TableHost>(&mut self, host: &H, forward: bool) {
        self.offset = host.doc_grapheme_step(self.offset, forward).clamp(self.span.start, self.span.end);
    }

    fn editing_selection(&self, selection: Range<usize>) -> (Option<GridSelection>, Option<Range<usize>>) {
        let within_table = selection.start >= self.table.start && selection.end <= self.table.end;
        let within_cell = selection.start >= self.span.start && selection.end <= self.span.end;
        (
            within_table.then(|| super::TableState::selection_for(self.table.clone(), self.cell)),
            (within_table && within_cell).then(|| self.span.clone()),
        )
    }
}

/// 将跨块跳转解析为可编辑的格内位置，避免落到竖线、填充或分隔行。
pub(crate) fn grid_entry<H: TableHost>(
    host: &H,
    range: Range<usize>,
    offset: usize,
    entry: GridEntry,
) -> Option<GridCaret> {
    let (source, _) = super::rendered_table(host, &range)?;
    let spans = Table::raw_cell_spans_with(&source, host.inline_math_enabled());
    grid_caret_in_spans(range, &spans, offset, entry)
}

fn grid_caret_in_spans(
    range: Range<usize>,
    spans: &[Vec<Range<usize>>],
    offset: usize,
    entry: GridEntry,
) -> Option<GridCaret> {
    let (cell, span, offset) = match entry {
        GridEntry::Nearest => {
            let (cell, span) = cell_at_or_nearest_offset(range.start, spans, offset)?;
            (cell, span.clone(), offset.clamp(span.start, span.end))
        }
        GridEntry::First => {
            let rel = spans.first()?.first()?;
            let span = (range.start + rel.start)..(range.start + rel.end);
            ((0, 0), span.clone(), span.start)
        }
        GridEntry::LastStart | GridEntry::LastEnd => {
            let row = spans.last()?;
            let rel = row.last()?;
            let span = (range.start + rel.start)..(range.start + rel.end);
            let offset = if matches!(entry, GridEntry::LastStart) {
                span.start
            } else {
                span.end
            };
            ((spans.len() - 1, row.len() - 1), span, offset)
        }
    };
    Some(GridCaret { offset, table: range, cell, span })
}

/// 跨块选区仍由文档处理，但选区头也需要按网格几何滚入视口。
pub(crate) fn set_keyboard_cell<H: TableHost>(host: &mut H, target: GridCaret) {
    let selection = host.doc_selection().range();
    let (selected, active_span) = target.editing_selection(selection.clone());
    let state = host.table_state_mut();
    if selected.is_some() && state.selected.is_none_or(|selected| selected.start != target.table.start) {
        state.unlock_widths();
        if selection.is_empty() {
            state.toolbar_gen += 1;
        }
    }
    state.selected = selected;
    state.active_span = active_span;
    host.reveal_keyboard_cell(target.table.start, target.cell);
}

struct KeyboardGrid {
    table: Range<usize>,
    spans: Vec<Vec<Range<usize>>>,
    cell: Cell,
    span: Range<usize>,
}

fn keyboard_grid<H: TableHost>(host: &H, from_head: bool) -> Option<KeyboardGrid> {
    let selection = host.doc_selection();
    let range = if let Some(grid) = host.table_state().selected {
        if selection.head < grid.start || selection.head > grid.end {
            return None;
        }
        grid.start..grid.end
    } else if from_head {
        let tables = &host.view_syntax()?.tables;
        let index = tables.partition_point(|table| table.start <= selection.head);
        tables.get(index.checked_sub(1)?)?
            .clone()
    } else {
        return None;
    };
    let (source, _) = super::rendered_table(host, &range)?;
    let spans = Table::raw_cell_spans_with(&source, host.inline_math_enabled());
    let active = host.table_state().selected.and_then(|grid| {
        let rel = spans.get(grid.head.0)?.get(grid.head.1)?;
        let span = (range.start + rel.start)..(range.start + rel.end);
        (span.start <= selection.head && selection.head <= span.end)
            .then_some((grid.head, span))
    });
    let (cell, span) =
        active.or_else(|| cell_at_or_nearest_offset(range.start, &spans, selection.head))?;
    // 有明确单元格时只接受真实格内位置；失去同步的空光标交回正文导航修正。
    if selection.head < span.start || selection.head > span.end {
        return None;
    }
    Some(KeyboardGrid { table: range, spans, cell, span })
}

fn move_keyboard_cell<H: TableHost>(
    host: &mut H,
    target: GridCaret,
    extend: bool,
    cx: &mut Context<H>,
) {
    let selection = Selection {
        anchor: if extend { host.doc_selection().anchor } else { target.offset },
        head: target.offset,
    };
    host.set_selection(selection, false);
    set_keyboard_cell(host, target);
    cx.notify();
}

pub(crate) fn grid_line_edge<H: TableHost>(
    host: &mut H,
    end: bool,
    extend: bool,
    cx: &mut Context<H>,
) -> bool {
    let Some(KeyboardGrid { table, cell, span, .. }) = keyboard_grid(host, extend) else {
        return false;
    };
    host.table_state_mut().preferred_x = None;
    let offset = if end { span.end } else { span.start };
    move_keyboard_cell(host, GridCaret { offset, table, cell, span }, extend, cx);
    true
}

pub fn grid_step_horizontal<H: TableHost>(
    host: &mut H,
    forward: bool,
    extend: bool,
    cx: &mut Context<H>,
) -> bool {
    let Some(KeyboardGrid { table, spans, cell, span }) = keyboard_grid(host, extend) else {
        return false;
    };
    host.table_state_mut().preferred_x = None;
    let selection = host.doc_selection();
    let range = selection.range();
    if !extend && !range.is_empty() {
        let offset = if forward { range.end } else { range.start };
        let Some(target) = grid_entry(host, table, offset, GridEntry::Nearest) else {
            return false;
        };
        move_keyboard_cell(host, target, false, cx);
        return true;
    }

    let head = selection.head;
    if (forward && head < span.end) || (!forward && head > span.start) {
        let offset = host.doc_grapheme_step(head, forward).clamp(span.start, span.end);
        move_keyboard_cell(host, GridCaret { offset, table, cell, span }, extend, cx);
        return true;
    }

    let columns = spans[0].len();
    let index = cell.0 * columns + cell.1;
    let next = if forward {
        (index + 1 < spans.len() * columns).then_some(index + 1)
    } else {
        index.checked_sub(1)
    };
    let Some(next) = next else {
        host.move_out_of_table(table, forward, false, extend, cx);
        return true;
    };
    let cell = (next / columns, next % columns);
    let rel = &spans[cell.0][cell.1];
    let span = (table.start + rel.start)..(table.start + rel.end);
    let edge = if forward { span.start } else { span.end };
    let mut target = GridCaret { offset: edge, table, cell, span };
    if extend {
        target.extend_into_cell(host, forward);
    }
    move_keyboard_cell(host, target, extend, cx);
    true
}

pub fn grid_step_vertical<H: TableHost>(
    host: &mut H,
    dir: isize,
    extend: bool,
    cx: &mut Context<H>,
) -> bool {
    let Some(KeyboardGrid { table, spans, cell, span }) =
        keyboard_grid(host, extend || !host.doc_selection().range().is_empty())
    else {
        return false;
    };
    let head = host.doc_selection().head;
    let preferred_x = host.table_state().preferred_x.or_else(|| {
        host.cell_caret_bounds(table.start, cell, head).map(|b| f32::from(b.left()))
    });
    host.table_state_mut().preferred_x = preferred_x;

    if let Some(offset) = host.cell_vertical_step(table.start, cell, head, preferred_x, dir) {
        let offset = offset.clamp(span.start, span.end);
        if offset != head {
            move_keyboard_cell(host, GridCaret { offset, table, cell, span }, extend, cx);
            return true;
        }
    }

    let Some(row) = cell.0.checked_add_signed(dir).filter(|&row| row < spans.len()) else {
        host.move_out_of_table(table, dir > 0, true, extend, cx);
        return true;
    };
    let cell = (row, cell.1);
    let rel = &spans[row][cell.1];
    let span = (table.start + rel.start)..(table.start + rel.end);
    let offset = preferred_x
        .and_then(|x| {
            let probe_y = if dir < 0 { f32::MAX } else { 0.0 };
            host.cell_hit_offset(table.start, cell, point(px(x), px(probe_y)))
        })
        .map(|offset| offset.clamp(span.start, span.end))
        .unwrap_or(if dir < 0 { span.end } else { span.start });
    move_keyboard_cell(host, GridCaret { offset, table, cell, span }, extend, cx);
    true
}

pub fn grid_paste<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_readonly() {
        return;
    }
    let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
        return;
    };
    let rows: Vec<_> = text
        .lines()
        .map(|line| line.split('\t').map(Table::cell_text).collect::<Vec<_>>())
        .collect();
    if rows.is_empty() {
        return;
    }
    grid_change(host, window, cx, |table, selection| {
        let (row, column) = selection.head;
        let width = rows.iter().map(Vec::len).max().unwrap_or(0);
        table.grow(row + rows.len(), column + width);
        for (i, values) in rows.into_iter().enumerate() {
            for (j, value) in values.into_iter().enumerate() {
                table.rows[row + i][column + j] = value;
            }
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableCopyMode {
    Default,
    Markdown,
    Html,
    Plain,
}

pub fn grid_copy_as<H: TableHost>(
    host: &H,
    mode: TableCopyMode,
    md_opts: MarkdownOptions,
    cx: &mut Context<H>,
) -> bool {
    let Some((_, range, table)) = grid_data(host) else {
        return false;
    };
    let sel = host.doc_selection().range();
    if !sel.is_empty() && sel.start >= range.start && sel.end <= range.end {
        let source = host.doc_slice(range.clone());
        if let Some(copied) = Table::extract_selection_clipboard(&source, range.start, sel, md_opts) {
            let output = match mode {
                TableCopyMode::Default | TableCopyMode::Markdown => copied.markdown,
                TableCopyMode::Html => copied.html,
                TableCopyMode::Plain => copied.plain,
            };
            cx.write_to_clipboard(ClipboardItem::new_string(output));
            return true;
        }
    }

    let output = match mode {
        TableCopyMode::Default | TableCopyMode::Markdown => table.encode("\n"),
        TableCopyMode::Html => markdown_to_html(&table.encode("\n"), md_opts),
        TableCopyMode::Plain => {
            let mut text = String::new();
            for (i, row) in table.rows.iter().enumerate() {
                if i > 0 {
                    text.push('\n');
                }
                let plain_cells: Vec<String> = row
                    .iter()
                    .map(|cell| {
                        let md = pumice_core::Markdown::parse_with(cell, md_opts);
                        plain_text_slice(cell, &md, 0..cell.len())
                    })
                    .collect();
                text.push_str(&plain_cells.join("\t"));
            }
            text
        }
    };
    cx.write_to_clipboard(ClipboardItem::new_string(output));
    true
}

pub fn grid_paste_text<H: TableHost>(
    host: &mut H,
    plain: bool,
    window: &mut Window,
    cx: &mut Context<H>,
) -> bool {
    if host.is_readonly() || !host.table_state().is_active() {
        return false;
    }
    let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
        return true;
    };
    let is_tsv = !plain
        && (text.contains('\t')
            || (text.contains('\n') && Table::from_tsv(&text, "\n").is_some()));
    if is_tsv {
        grid_paste(host, window, cx);
        return true;
    }
    let Some(span) = sync_active_span(host) else {
        return false;
    };
    let sel = host.doc_selection().range();
    let range = sel.start.clamp(span.start, span.end)..sel.end.clamp(span.start, span.end);
    let prev = if range.start > span.start {
        host.doc_slice(span.start..range.start)
    } else {
        String::new()
    };
    let escaped = Table::escape_cell_input(&text, &prev, true);
    let after = Selection::caret(range.start + escaped.len());
    host.replace_cell_span(range, &escaped, after, cx);
    true
}

#[cfg(test)]
mod tests {
    use pumice_core::{Document, Markdown, Selection, Table};

    use super::{GridEntry, cell_at_or_nearest_offset, grid_caret_in_spans, next_progressive_table_select_all};

    #[test]
    fn keyboard_table_entry_uses_cell_boundaries_in_nested_crlf_tables() {
        let source = "上方\r\n\r\n> | 甲 | 乙 |\r\n> | --- | --- |\r\n> | 丙 | 🐈 |\r\n\r\n下方";
        let syntax = Markdown::parse(source);
        let table = syntax.tables[0].clone();
        let spans = Table::raw_cell_spans(&source[table.clone()]);
        let first = grid_caret_in_spans(table.clone(), &spans, table.start, GridEntry::First).unwrap();
        let last_start = grid_caret_in_spans(table.clone(), &spans, table.start, GridEntry::LastStart).unwrap();
        let last_end = grid_caret_in_spans(table.clone(), &spans, table.end, GridEntry::LastEnd).unwrap();
        assert_eq!((first.cell, first.offset), ((0, 0), source.find('甲').unwrap()));
        assert_eq!((last_start.cell, last_start.offset), ((1, 1), source.find('🐈').unwrap()));
        assert_eq!(last_end.offset, last_start.offset + '🐈'.len_utf8());

        let (selected, span) = first.editing_selection(first.offset..first.offset);
        assert_eq!(selected.unwrap().head, (0, 0));
        assert_eq!(span.unwrap(), first.offset..first.offset + '甲'.len_utf8());
        let (selected, span) = first.editing_selection(0..first.offset);
        assert!(selected.is_none());
        assert!(span.is_none());
    }

    #[test]
    fn keyboard_table_entry_can_edit_and_undo_in_empty_header_cell() {
        let source = "| 甲 |  |\n| --- | --- |";
        let spans = Table::raw_cell_spans(source);
        let target = grid_caret_in_spans(0..source.len(), &spans, source.len(), GridEntry::LastEnd).unwrap();
        assert_eq!(target.cell, (0, 1));
        assert!(target.span.is_empty());
        let selection = Selection::caret(target.offset);
        let mut doc = Document::new(source);
        let insert = Table::escape_cell_input("|", "", true);
        doc.edit(selection.range(), &insert, selection, Selection::caret(target.offset + insert.len()));
        let changed = doc.slice(0..doc.len());
        let table = Table::parse(&changed).unwrap();
        assert_eq!(table.rows[0][1], "\\|");
        assert!(changed.ends_with("| --- | --- |"));
        assert_eq!(doc.undo(), Some(selection));
        assert_eq!(doc.slice(0..doc.len()), source);
    }

    #[test]
    fn cell_at_or_nearest_offset_maps_exact_and_separator_offsets() {
        let src = "| 甲 | 乙 |\n| --- | --- |\n| 丙 | 丁 |";
        let base = 100;
        let spans = Table::raw_cell_spans(src);
        let a_off = base + src.find('甲').unwrap();
        let d_off = base + src.find('丁').unwrap();
        let (cell_a, span_a) = cell_at_or_nearest_offset(base, &spans, a_off).unwrap();
        assert_eq!(cell_a, (0, 0));
        assert!(span_a.contains(&a_off));

        let (cell_d, span_d) = cell_at_or_nearest_offset(base, &spans, d_off).unwrap();
        assert_eq!(cell_d, (1, 1));
        assert!(span_d.contains(&d_off));

        // 落在分隔行时仍能稳定回落到最邻近单元格，不返回 None
        let sep_off = base + src.find("---").unwrap();
        assert!(cell_at_or_nearest_offset(base, &spans, sep_off).is_some());
    }

    #[test]
    fn progressive_table_select_all_expands_cell_then_table_then_doc() {
        let src = "| Alpha | Beta |\n| --- | --- |\n| Gamma | Delta |";
        let base = 50;
        let table_range = base..(base + src.len());
        let spans = Table::raw_cell_spans(src);
        let alpha_start = base + src.find("Alpha").unwrap();
        let alpha_end = alpha_start + "Alpha".len();
        let beta_mid = base + src.find("Beta").unwrap() + 2;

        // 1. 单格光标 → 选中该格全部文本
        let (sel1, cell1, span1) =
            next_progressive_table_select_all(&table_range, &spans, Selection::caret(alpha_start + 2))
                .expect("第 1 级应选中当前格");
        assert_eq!(cell1, (0, 0));
        assert_eq!(sel1.range(), alpha_start..alpha_end);
        assert_eq!(span1, Some(alpha_start..alpha_end));

        // 2. 已全选单格 → 扩选整张表格
        let (sel2, _, span2) =
            next_progressive_table_select_all(&table_range, &spans, sel1)
                .expect("第 2 级应扩选整张表格");
        assert_eq!(sel2.range(), table_range);
        assert!(span2.is_none());

        // 3. 已覆盖整张表格 → 返回 None 交给上层全选整文档
        assert!(next_progressive_table_select_all(&table_range, &spans, sel2).is_none());

        // 4. 跨格局部选区 → 直接扩选至整张表格
        let cross = Selection {
            anchor: alpha_start + 1,
            head: beta_mid,
        };
        let (sel_cross, _, span_cross) =
            next_progressive_table_select_all(&table_range, &spans, cross)
                .expect("跨格局部选区应直接扩至整张表格");
        assert_eq!(sel_cross.range(), table_range);
        assert!(span_cross.is_none());
    }
}
