//! 表格单元格选区编辑、行列增删、键盘导航与列宽拖拽提交逻辑。

use std::ops::Range;

use gpui::*;
use pumice_core::{Alignment, Selection, Table};

use super::{
    TableHost,
    state::{Cell, DragAxis, GridSelection, ReorderDrag, SettleAnim, SlotAnim},
};
use crate::ui::{Field, theme::ActiveTheme};

pub fn grid_toggle_source<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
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
    let state = host.table_state_mut();
    if !state.source_tables.remove(&range.start) {
        state.source_tables.insert(range.start);
    }
    state.selected = None;
    host.set_caret(range.start);
    host.reveal_offset(range.start);
    host.focus_editor(window);
    cx.notify();
}

pub fn grid_insert_row<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    grid_change(host, window, cx, |table, selection| {
        let pos = table.insert_row(selection.head.0 + 1);
        selection.head.0 = pos;
        selection.anchor = selection.head;
    });
}

pub fn grid_remove_row<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    grid_change(host, window, cx, |table, selection| {
        if table.remove_row(selection.head.0) {
            selection.head.0 = selection.head.0.min(table.rows.len() - 1);
            selection.anchor = selection.head;
        }
    });
}

pub fn grid_insert_column<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    let start = host.table_state().selected.map(|s| s.start);
    let insert_at = host.table_state().selected.map(|s| s.head.1 + 1);
    grid_change(host, window, cx, |table, selection| {
        let pos = table.insert_column(selection.head.1 + 1);
        selection.head.1 = pos;
        selection.anchor = selection.head;
    });
    if let (Some(start), Some(pos)) = (start, insert_at)
        && let Some(widths) = host.table_state_mut().widths.get_mut(&start)
    {
        let insert_idx = pos.min(widths.len());
        let copied = widths
            .get(insert_idx.saturating_sub(1))
            .copied()
            .unwrap_or(px(140.));
        widths.insert(insert_idx, copied);
    }
}

pub fn grid_remove_column<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    let start = host.table_state().selected.map(|s| s.start);
    let remove_at = host.table_state().selected.map(|s| s.head.1);
    let mut removed = false;
    grid_change(host, window, cx, |table, selection| {
        if table.remove_column(selection.head.1) {
            removed = true;
            selection.head.1 = selection.head.1.min(table.alignment.len() - 1);
            selection.anchor = selection.head;
        }
    });
    if removed
        && let (Some(start), Some(idx)) = (start, remove_at)
        && let Some(widths) = host.table_state_mut().widths.get_mut(&start)
        && idx < widths.len()
    {
        widths.remove(idx);
    }
}

pub fn grid_delete_table<H: TableHost>(
    host: &mut H,
    fallback_range: Range<usize>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let range = host
        .table_state()
        .selected
        .map(|s| s.start..s.end)
        .unwrap_or(fallback_range);
    let start = range.start;
    {
        let state = host.table_state_mut();
        state.edit = None;
        state.edit_cell = None;
        state.selected = None;
        state.dragging = false;
        state.resize = None;
        state.reorder = None;
        state.widths.remove(&start);
    }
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
    grid_commit(host, window, cx);
    let Some(metrics) = host.table_state().metrics.borrow().get(&table).cloned() else {
        return;
    };
    let table_bounds = metrics.table_bounds.unwrap_or_default();
    let slots: Vec<(f32, f32)> = match axis {
        DragAxis::Row => metrics
            .rows
            .iter()
            .map(|b| (f32::from(b.top()), f32::from(b.size.height)))
            .collect(),
        DragAxis::Column => metrics
            .cols
            .iter()
            .map(|b| (f32::from(b.left()), f32::from(b.size.width)))
            .collect(),
    };
    if index >= slots.len() || slots.len() <= 1 {
        return;
    }
    let anims = vec![SlotAnim::at_rest(0.0); slots.len()];
    let state = host.table_state_mut();
    state.reorder = Some(ReorderDrag {
        table,
        axis,
        from: index,
        target: index,
        start_pos: position,
        current_pos: position,
        slots,
        anims,
        table_width: f32::from(table_bounds.size.width),
    });
    state.settle = None;
    cx.notify();
}

pub fn handle_grid_mouse_move<H: TableHost>(
    host: &mut H,
    event: &MouseMoveEvent,
    cx: &mut Context<H>,
) {
    let state = host.table_state_mut();
    if let Some((start, column, x, width)) = state.resize {
        if event.pressed_button == Some(MouseButton::Left) {
            let widths = state.widths.entry(start).or_default();
            widths.resize(widths.len().max(column + 1), px(128.));
            widths[column] = (width + event.position.x - x).clamp(px(64.), px(480.));
            cx.notify();
        } else {
            state.resize = None;
        }
    }
    if let Some(drag) = &mut state.reorder
        && event.pressed_button == Some(MouseButton::Left)
    {
        drag.update_position(event.position);
        cx.notify();
    }
}

pub fn handle_grid_mouse_up<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let mut changed = false;
    {
        let state = host.table_state_mut();
        if state.dragging {
            state.dragging = false;
            changed = true;
        }
        if let Some(edit) = &state.edit {
            edit.update(cx, |field, _| field.end_drag());
        }
    }
    if let Some((start, _, _, _)) = host.table_state_mut().resize.take() {
        changed = true;
        host.save_table_widths(start, cx);
    }
    if let Some(drag) = host.table_state_mut().reorder.take() {
        changed = true;
        if drag.from != drag.target {
            let residual = drag.residual_settle();
            let start = drag.table;
            let from = drag.from;
            let target = drag.target;
            let axis = drag.axis;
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
                let prev_selected = host.table_state().selected.filter(|s| s.start == start);
                let mut next_selected = prev_selected.unwrap_or(GridSelection {
                    start,
                    end,
                    anchor: (0, 0),
                    head: (0, 0),
                });
                if axis == DragAxis::Row {
                    next_selected.head.0 = target;
                } else {
                    next_selected.head.1 = target;
                }
                next_selected.anchor = next_selected.head;
                host.table_state_mut().selected = Some(next_selected);
                grid_change(host, window, cx, |table, selection| {
                    match axis {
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
                    }
                    selection.anchor = selection.head;
                });
                if axis == DragAxis::Column
                    && let Some(widths) = host.table_state_mut().widths.get_mut(&start)
                    && from < widths.len()
                    && target < widths.len()
                {
                    let w = widths.remove(from);
                    widths.insert(target, w);
                }
                if prev_selected.is_none() {
                    host.table_state_mut().toolbar_gen += 1;
                }
            }
            let state = host.table_state_mut();
            state.settle_epoch += 1;
            let epoch = state.settle_epoch;
            state.settle = Some(SettleAnim {
                table: start,
                axis,
                index: target,
                from_offset: residual,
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
    let table = Table::parse(&host.doc_slice(range.clone()))?;
    Some((selection, range, table))
}

pub fn grid_select<H: TableHost>(
    host: &mut H,
    range: Range<usize>,
    cell: Cell,
    extend: bool,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let start = range.start;
    let same_cell_edit = !extend
        && host.table_state().edit.is_some()
        && host.table_state().edit_cell == Some(cell);
    if !same_cell_edit {
        grid_commit(host, window, cx);
    }
    let is_new_table = host
        .table_state()
        .selected
        .is_none_or(|current| current.start != start);
    if is_new_table {
        host.table_state_mut().toolbar_gen += 1;
    }
    let end = host
        .table_state()
        .selected
        .filter(|item| item.start == start)
        .map_or(range.end, |item| item.end);
    let anchor = if extend {
        host.table_state()
            .selected
            .filter(|current| current.start == start)
            .map_or(cell, |current| current.anchor)
    } else {
        cell
    };
    let state = host.table_state_mut();
    state.selected = Some(GridSelection {
        start,
        end,
        anchor,
        head: cell,
    });
    let focus = state.focus.get_or_insert_with(|| cx.focus_handle());
    if extend {
        focus.focus(window);
    }
    host.set_caret(start);
    cx.notify();
}

#[allow(clippy::too_many_arguments)]
pub fn grid_enter_at<H: TableHost>(
    host: &mut H,
    cell: Cell,
    weight: FontWeight,
    color: Rgba,
    alignment: Alignment,
    click_at: Option<Point<Pixels>>,
    select_all: bool,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.table_state().edit.is_some() && host.table_state().edit_cell == Some(cell) {
        return;
    }
    let Some((_, _, table)) = grid_data(host) else {
        return;
    };
    let Some(value) = table.rows.get(cell.0).and_then(|row| row.get(cell.1)) else {
        return;
    };
    let scale = host.editor_scale();
    let field = cx.new(|cx| {
        let mut f = Field::new(value, cx).inline_cell(
            px(scale.grid_font_size()),
            px(scale.grid_row_line_h()),
            weight,
            color,
            alignment,
            if select_all { None } else { click_at },
        );
        if select_all {
            f.select_all(cx);
        }
        f
    });
    field.read(cx).focus().focus(window);
    let state = host.table_state_mut();
    state.edit = Some(field);
    state.edit_cell = Some(cell);
    cx.notify();
}

pub fn grid_enter<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.table_state().edit.is_some() {
        grid_commit(host, window, cx);
        return;
    }
    let Some((selected, _, table)) = grid_data(host) else {
        return;
    };
    let theme = *cx.theme();
    let cell = selected.head;
    let weight = if cell.0 == 0 {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    };
    let color = if cell.0 == 0 || cell.1 == 0 {
        theme.text.primary
    } else {
        theme.text.secondary
    };
    let alignment = table.alignment.get(cell.1).copied().unwrap_or(Alignment::None);
    grid_enter_at(host, cell, weight, color, alignment, None, false, window, cx);
}

pub fn grid_escape<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.table_state_mut().reorder.take().is_some() {
        host.table_state_mut().resize = None;
        cx.notify();
        return;
    }
    if host.table_state().edit.is_some() {
        grid_commit(host, window, cx);
        if let Some(focus) = &host.table_state().focus {
            focus.focus(window);
        }
    } else {
        host.table_state_mut().selected.take();
        host.focus_editor(window);
    }
    let state = host.table_state_mut();
    state.resize = None;
    state.dragging = false;
    cx.notify();
}

pub fn grid_commit<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    let Some(edit) = host.table_state_mut().edit.take() else {
        host.table_state_mut().edit_cell = None;
        return;
    };
    let cell = host.table_state_mut().edit_cell.take();
    let value = Table::cell_text(&edit.read(cx).text());
    grid_change(host, window, cx, |table, selection| {
        let target = cell.unwrap_or(selection.head);
        if let Some(slot) = table.rows.get_mut(target.0).and_then(|r| r.get_mut(target.1)) {
            *slot = value;
        }
    });
}

pub fn grid_leave<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    grid_commit(host, window, cx);
    clear_grid_selection(host);
}

pub fn clear_grid_selection<H: TableHost>(host: &mut H) {
    let state = host.table_state_mut();
    state.selected = None;
    state.edit = None;
    state.edit_cell = None;
    state.dragging = false;
    state.resize = None;
    state.reorder = None;
}

pub fn grid_change<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
    update: impl FnOnce(&mut Table, &mut GridSelection),
) {
    let Some((mut selected, range, mut table)) = grid_data(host) else {
        return;
    };
    if selected.head.0 >= table.rows.len() || selected.head.1 >= table.alignment.len() {
        return;
    }
    let original = table.clone();
    if let Some(edit) = host.table_state_mut().edit.take() {
        let cell = host.table_state_mut().edit_cell.take().unwrap_or(selected.head);
        if let Some(slot) = table.rows.get_mut(cell.0).and_then(|r| r.get_mut(cell.1)) {
            *slot = Table::cell_text(&edit.read(cx).text());
        }
    }
    update(&mut table, &mut selected);
    let source = host.doc_slice(range.clone());
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let mut encoded = table.encode(newline);
    if !source.ends_with('\n') {
        encoded.truncate(encoded.len() - newline.len());
    }
    if original != table && Table::parse(&encoded).as_ref() == Some(&table) && source != encoded {
        host.replace_table(range, &encoded, cx);
        selected.end = selected.start + encoded.len();
    }
    host.table_state_mut().selected = Some(selected);
    host.set_caret(selected.start);
    if let Some(focus) = &host.table_state().focus {
        focus.focus(window);
    }
    cx.notify();
}

pub fn grid_tab<H: TableHost>(
    host: &mut H,
    backward: bool,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    grid_commit(host, window, cx);
    let Some((mut selection, _, table)) = grid_data(host) else {
        return;
    };
    let columns = table.alignment.len();
    let index = selection.head.0 * columns + selection.head.1;
    let next = if backward {
        index.saturating_sub(1)
    } else {
        (index + 1).min(table.rows.len() * columns - 1)
    };
    selection.head = (next / columns, next % columns);
    selection.anchor = selection.head;
    host.table_state_mut().selected = Some(selection);
    grid_enter(host, window, cx);
}

pub fn grid_arrow<H: TableHost>(
    host: &mut H,
    dr: isize,
    dc: isize,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let was_editing = host.table_state().edit.is_some();
    if was_editing {
        grid_commit(host, window, cx);
    }
    let Some((mut selection, _, table)) = grid_data(host) else {
        return;
    };
    let rows = table.rows.len();
    let cols = table.alignment.len();
    let next_r = (selection.head.0 as isize + dr).clamp(0, rows.saturating_sub(1) as isize) as usize;
    let next_c = (selection.head.1 as isize + dc).clamp(0, cols.saturating_sub(1) as isize) as usize;
    selection.head = (next_r, next_c);
    selection.anchor = selection.head;
    host.table_state_mut().selected = Some(selection);
    if was_editing {
        grid_enter(host, window, cx);
    } else {
        cx.notify();
    }
}

pub fn grid_paste<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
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

pub fn grid_copy<H: TableHost>(host: &H, cx: &mut Context<H>) {
    let Some((selection, _, table)) = grid_data(host) else {
        return;
    };
    let (a, b) = (selection.anchor, selection.head);
    let mut text = String::new();
    for i in a.0.min(b.0)..=a.0.max(b.0) {
        if i != a.0.min(b.0) {
            text.push('\n');
        }
        let Some(row) = table.rows.get(i) else {
            break;
        };
        let Some(cells) = row.get(a.1.min(b.1)..=a.1.max(b.1)) else {
            break;
        };
        text.push_str(&cells.join("\t"));
    }
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}
