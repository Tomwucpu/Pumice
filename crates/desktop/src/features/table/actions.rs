//! 表格单元格选区编辑、行列增删、键盘导航与拖拽重排提交逻辑。

use std::ops::Range;

use gpui::*;
use pumice_core::{
    Alignment, FormatCmd, Markdown, MarkdownOptions, Selection, Style as MarkdownStyle, Table,
    markdown_to_html, plain_text_slice, plan_format,
};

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
    grid_change(host, window, cx, |table, selection| {
        let pos = table.insert_column(selection.head.1 + 1);
        selection.head.1 = pos;
        selection.anchor = selection.head;
    });
}

pub fn grid_remove_column<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    grid_change(host, window, cx, |table, selection| {
        if table.remove_column(selection.head.1) {
            selection.head.1 = selection.head.1.min(table.alignment.len() - 1);
            selection.anchor = selection.head;
        }
    });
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
    {
        let state = host.table_state_mut();
        state.edit = None;
        state.edit_cell = None;
        state.selected = None;
        state.dragging = false;
        state.reorder = None;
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
    let metrics = host.table_state().metrics.borrow().get(&table).cloned();
    let fallback = host.table_state().layouts.borrow().get(&table).cloned();

    let metrics_slots: Option<Vec<(f32, f32)>> = metrics.as_ref().and_then(|m| {
        let s: Vec<(f32, f32)> = match axis {
            DragAxis::Row => m
                .rows
                .iter()
                .map(|b| (f32::from(b.top()), f32::from(b.size.height)))
                .collect(),
            DragAxis::Column => m
                .cols
                .iter()
                .map(|b| (f32::from(b.left()), f32::from(b.size.width)))
                .collect(),
        };
        let expected_len = fallback.as_ref().map(|f| match axis {
            DragAxis::Row => f.row_count,
            DragAxis::Column => f.col_widths.len(),
        });
        let len_ok = expected_len.is_none_or(|len| s.len() == len);
        (!s.is_empty() && len_ok && s.iter().all(|(_, sz)| *sz > 0.5)).then_some(s)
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

    let row_heights: Vec<f32> = metrics
        .as_ref()
        .and_then(|m| {
            let h: Vec<f32> = m.rows.iter().map(|b| f32::from(b.size.height)).collect();
            let len_ok = fallback.as_ref().is_none_or(|f| h.len() == f.row_count);
            (!h.is_empty() && len_ok && h.iter().all(|&v| v > 0.5)).then_some(h)
        })
        .or_else(|| fallback.as_ref().map(|f| f.row_heights()))
        .unwrap_or_default();

    let table_width = metrics
        .as_ref()
        .and_then(|m| m.table_bounds)
        .map(|b| f32::from(b.size.width))
        .filter(|&w| w > 1.0)
        .or_else(|| fallback.map(|f| f.table_width))
        .unwrap_or(200.0);

    let anims = vec![SlotAnim::at_rest(0.0); slots.len()];
    let state = host.table_state_mut();
    state.hover_row_handle = None;
    state.hover_col_handle = None;
    state.reorder = Some(ReorderDrag {
        table,
        axis,
        from: index,
        target: index,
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
    enter_cell_impl(
        host,
        cell,
        weight,
        color,
        alignment,
        click_at,
        select_all,
        false,
        None,
        window,
        cx,
    );
}

#[allow(clippy::too_many_arguments)]
fn enter_cell_impl<H: TableHost>(
    host: &mut H,
    cell: Cell,
    weight: FontWeight,
    color: Rgba,
    alignment: Alignment,
    click_at: Option<Point<Pixels>>,
    select_all: bool,
    caret_start: bool,
    initial_override: Option<String>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if initial_override.is_none()
        && host.table_state().edit.is_some()
        && host.table_state().edit_cell == Some(cell)
    {
        return;
    }
    let Some((_, _, table)) = grid_data(host) else {
        return;
    };
    let Some(value) = table.rows.get(cell.0).and_then(|row| row.get(cell.1)) else {
        return;
    };
    let initial = initial_override.unwrap_or_else(|| value.clone());
    let scale = host.editor_scale();
    let field = cx.new(|cx| {
        let mut f = Field::new(&initial, cx).inline_cell(
            px(scale.grid_font_size()),
            px(scale.grid_row_line_h()),
            weight,
            color,
            alignment,
            if select_all || caret_start { None } else { click_at },
        );
        if select_all {
            f.select_all(cx);
        } else if caret_start {
            f.select_range(0..0, cx);
        }
        f
    });
    field.read(cx).focus().focus(window);
    let state = host.table_state_mut();
    state.edit = Some(field);
    state.edit_cell = Some(cell);
    cx.notify();
}

fn cell_style(cell: Cell, alignment: Alignment, cx: &App) -> (FontWeight, Rgba, Alignment) {
    let theme = *cx.theme();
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
    (weight, color, alignment)
}

fn enter_selected_cell<H: TableHost>(
    host: &mut H,
    select_all: bool,
    caret_start: bool,
    initial_override: Option<String>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let Some((selected, _, table)) = grid_data(host) else {
        return;
    };
    let cell = selected.head;
    let alignment = table.alignment.get(cell.1).copied().unwrap_or(Alignment::None);
    let (weight, color, alignment) = cell_style(cell, alignment, cx);
    enter_cell_impl(
        host,
        cell,
        weight,
        color,
        alignment,
        None,
        select_all,
        caret_start,
        initial_override,
        window,
        cx,
    );
}

pub fn grid_enter_down<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    grid_commit(host, window, cx);
    let Some((mut selection, _, table)) = grid_data(host) else {
        return;
    };
    if selection.head.0 + 1 >= table.rows.len() {
        grid_change(host, window, cx, |t, sel| {
            let col = sel.head.1;
            let pos = t.insert_row(t.rows.len());
            sel.head = (pos, col);
            sel.anchor = sel.head;
        });
    } else {
        selection.head.0 += 1;
        selection.anchor = selection.head;
        host.table_state_mut().selected = Some(selection);
    }
    enter_selected_cell(host, true, false, None, window, cx);
}

pub fn grid_insert_row_below<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    grid_change(host, window, cx, |table, selection| {
        let col = selection.head.1;
        let pos = table.insert_row(selection.head.0 + 1);
        selection.head = (pos, col);
        selection.anchor = selection.head;
    });
    enter_selected_cell(host, true, false, None, window, cx);
}

pub fn grid_remove_row_shortcut<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let was_editing = host.table_state().edit.is_some();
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
            selection.anchor = selection.head;
        }
    });
    if removed && was_editing {
        enter_selected_cell(host, true, false, None, window, cx);
    }
}

pub fn grid_clear_selected<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    grid_change(host, window, cx, |table, sel| {
        for row in sel.anchor.0.min(sel.head.0)..=sel.anchor.0.max(sel.head.0) {
            for col in sel.anchor.1.min(sel.head.1)..=sel.anchor.1.max(sel.head.1) {
                if let Some(cell) = table.rows.get_mut(row).and_then(|r| r.get_mut(col)) {
                    cell.clear();
                }
            }
        }
    });
}

pub fn grid_enter_with_text<H: TableHost>(
    host: &mut H,
    text: &str,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let sanitized: String = text
        .chars()
        .filter(|&ch| ch != '\r' && ch != '\n')
        .map(|ch| if ch == '|' { ' ' } else { ch })
        .collect();
    let Some(mut selection) = host.table_state().selected else {
        return;
    };
    selection.anchor = selection.head;
    host.table_state_mut().selected = Some(selection);
    enter_selected_cell(host, false, false, Some(sanitized), window, cx);
}

pub fn grid_escape<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.table_state_mut().reorder.take().is_some() {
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
    host.table_state_mut().dragging = false;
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
    let total = table.rows.len() * columns;
    let index = selection.head.0 * columns + selection.head.1;
    if !backward && index + 1 >= total {
        grid_change(host, window, cx, |t, sel| {
            let pos = t.insert_row(t.rows.len());
            sel.head = (pos, 0);
            sel.anchor = sel.head;
        });
    } else {
        let next = if backward {
            index.saturating_sub(1)
        } else {
            index + 1
        };
        selection.head = (next / columns, next % columns);
        selection.anchor = selection.head;
        host.table_state_mut().selected = Some(selection);
    }
    enter_selected_cell(host, true, false, None, window, cx);
}

pub fn grid_step_horizontal<H: TableHost>(
    host: &mut H,
    forward: bool,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let was_editing = host.table_state().edit.is_some();
    if !was_editing {
        grid_arrow(host, 0, if forward { 1 } else { -1 }, window, cx);
        return;
    }
    grid_commit(host, window, cx);
    let Some((mut selection, _, table)) = grid_data(host) else {
        return;
    };
    let columns = table.alignment.len();
    let total = table.rows.len() * columns;
    let index = selection.head.0 * columns + selection.head.1;
    let next = if forward {
        (index + 1).min(total.saturating_sub(1))
    } else {
        index.saturating_sub(1)
    };
    selection.head = (next / columns, next % columns);
    selection.anchor = selection.head;
    host.table_state_mut().selected = Some(selection);
    enter_selected_cell(host, false, forward, None, window, cx);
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
        enter_selected_cell(host, true, false, None, window, cx);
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
    let _ = grid_copy_as(host, TableCopyMode::Default, MarkdownOptions::default(), cx);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableCopyMode {
    Default,
    Markdown,
    Html,
    Plain,
}

fn is_inline_table_cmd(cmd: FormatCmd) -> bool {
    matches!(
        cmd,
        FormatCmd::Bold
            | FormatCmd::Italic
            | FormatCmd::Underline
            | FormatCmd::Code
            | FormatCmd::Strike
            | FormatCmd::Highlight
            | FormatCmd::Superscript
            | FormatCmd::Subscript
            | FormatCmd::Link
            | FormatCmd::ClearFormat
    )
}

pub fn grid_cell_inline_state<H: TableHost>(
    host: &H,
    md_opts: MarkdownOptions,
    cx: &App,
) -> Option<(bool, bool, bool, bool)> {
    if let Some(edit) = &host.table_state().edit {
        let field = edit.read(cx);
        let text = field.text();
        let sel = field.selection().range();
        let md = Markdown::parse_with(&text, md_opts);
        let check = |kind: MarkdownStyle| {
            md.inline_spans
                .iter()
                .any(|s| s.kind == kind && s.owner.start <= sel.start && sel.end <= s.owner.end)
        };
        return Some((
            check(MarkdownStyle::Strong),
            check(MarkdownStyle::Emphasis),
            check(MarkdownStyle::Code),
            check(MarkdownStyle::Link),
        ));
    }
    let (selection, _, table) = grid_data(host)?;
    let cell = table
        .rows
        .get(selection.head.0)
        .and_then(|row| row.get(selection.head.1))?;
    let md = Markdown::parse_with(cell, md_opts);
    let len = cell.len();
    let check = |kind: MarkdownStyle| {
        !cell.is_empty()
            && md
                .inline_spans
                .iter()
                .any(|s| s.kind == kind && s.owner.start == 0 && s.owner.end == len)
    };
    Some((
        check(MarkdownStyle::Strong),
        check(MarkdownStyle::Emphasis),
        check(MarkdownStyle::Code),
        check(MarkdownStyle::Link),
    ))
}

pub fn grid_apply_cell_format<H: TableHost>(
    host: &mut H,
    cmd: FormatCmd,
    md_opts: MarkdownOptions,
    window: &mut Window,
    cx: &mut Context<H>,
) -> bool {
    if !is_inline_table_cmd(cmd) {
        return false;
    }
    if let Some(edit) = host.table_state().edit.clone() {
        let (text, sel) = {
            let field = edit.read(cx);
            (field.text(), field.selection())
        };
        let md = Markdown::parse_with(&text, md_opts);
        let plan = plan_format(&text, sel, &md, cmd);
        if !plan.range.is_empty() || !plan.replacement.is_empty() || plan.selection != sel {
            edit.update(cx, |field, cx| {
                field.apply_edit_plan(plan.range, &plan.replacement, plan.selection, cx);
            });
        }
        edit.read(cx).focus().focus(window);
        cx.notify();
        return true;
    }
    let Some((selection, _, _)) = grid_data(host) else {
        return false;
    };
    let (a, b) = (selection.anchor, selection.head);
    let r0 = a.0.min(b.0);
    let r1 = a.0.max(b.0);
    let c0 = a.1.min(b.1);
    let c1 = a.1.max(b.1);
    grid_change(host, window, cx, |table, _| {
        for r in r0..=r1 {
            let Some(row) = table.rows.get_mut(r) else {
                break;
            };
            for c in c0..=c1 {
                let Some(cell) = row.get_mut(c) else {
                    break;
                };
                if cell.is_empty() && cmd == FormatCmd::ClearFormat {
                    continue;
                }
                let md = Markdown::parse_with(cell, md_opts);
                let sel = Selection {
                    anchor: 0,
                    head: cell.len(),
                };
                let plan = plan_format(cell, sel, &md, cmd);
                if !plan.range.is_empty() || !plan.replacement.is_empty() {
                    let mut next = cell.clone();
                    next.replace_range(plan.range, &plan.replacement);
                    *cell = Table::cell_text(&next);
                }
            }
        }
    });
    true
}

pub fn grid_copy_as<H: TableHost>(
    host: &H,
    mode: TableCopyMode,
    md_opts: MarkdownOptions,
    cx: &mut Context<H>,
) -> bool {
    if let Some(edit) = &host.table_state().edit {
        let selected = edit.read(cx).selected_text();
        if !selected.is_empty() {
            let output = match mode {
                TableCopyMode::Default | TableCopyMode::Markdown => selected,
                TableCopyMode::Html => markdown_to_html(&selected, md_opts),
                TableCopyMode::Plain => {
                    let md = Markdown::parse_with(&selected, md_opts);
                    plain_text_slice(&selected, &md, 0..selected.len())
                }
            };
            cx.write_to_clipboard(ClipboardItem::new_string(output));
            return true;
        }
    }

    let Some((selection, _, table)) = grid_data(host) else {
        return false;
    };
    let (a, b) = (selection.anchor, selection.head);
    let r0 = a.0.min(b.0);
    let r1 = a.0.max(b.0);
    let c0 = a.1.min(b.1);
    let c1 = a.1.max(b.1);
    let single_cell = r0 == r1 && c0 == c1;

    let output = match mode {
        TableCopyMode::Default => {
            let mut text = String::new();
            for i in r0..=r1 {
                if i != r0 {
                    text.push('\n');
                }
                let Some(row) = table.rows.get(i) else {
                    break;
                };
                let Some(cells) = row.get(c0..=c1) else {
                    break;
                };
                text.push_str(&cells.join("\t"));
            }
            text
        }
        TableCopyMode::Markdown => {
            if single_cell {
                table.encode("\n")
            } else {
                let sub = Table {
                    alignment: table.alignment[c0..=c1.min(table.alignment.len() - 1)].to_vec(),
                    rows: table.rows[r0..=r1.min(table.rows.len() - 1)]
                        .iter()
                        .map(|r| r[c0..=c1.min(r.len() - 1)].to_vec())
                        .collect(),
                };
                sub.encode("\n")
            }
        }
        TableCopyMode::Html => {
            let md_text = if single_cell {
                table.encode("\n")
            } else {
                let sub = Table {
                    alignment: table.alignment[c0..=c1.min(table.alignment.len() - 1)].to_vec(),
                    rows: table.rows[r0..=r1.min(table.rows.len() - 1)]
                        .iter()
                        .map(|r| r[c0..=c1.min(r.len() - 1)].to_vec())
                        .collect(),
                };
                sub.encode("\n")
            };
            markdown_to_html(&md_text, md_opts)
        }
        TableCopyMode::Plain => {
            let mut text = String::new();
            for i in r0..=r1 {
                if i != r0 {
                    text.push('\n');
                }
                let Some(row) = table.rows.get(i) else {
                    break;
                };
                let Some(cells) = row.get(c0..=c1) else {
                    break;
                };
                let plain_cells: Vec<String> = cells
                    .iter()
                    .map(|cell| {
                        let md = Markdown::parse_with(cell, md_opts);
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
    if let Some(edit) = host.table_state().edit.clone() {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return true;
        };
        edit.update(cx, |field, cx| field.paste_text(&text, plain, cx));
        edit.read(cx).focus().focus(window);
        cx.notify();
        return true;
    }
    if host.table_state().selected.is_some() {
        if plain {
            let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                return true;
            };
            let cell_val = Table::cell_text(&text);
            grid_change(host, window, cx, |table, selection| {
                let (r, c) = selection.head;
                if let Some(slot) = table.rows.get_mut(r).and_then(|row| row.get_mut(c)) {
                    *slot = cell_val;
                }
            });
        } else {
            grid_paste(host, window, cx);
        }
        return true;
    }
    false
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}
