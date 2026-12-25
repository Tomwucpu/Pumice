//! 表格单元格富文本选区编辑、行列增删、Typora 风格键盘导航与拖拽重排提交逻辑。

use std::ops::Range;

use gpui::*;
use pumice_core::{
    FormatCmd, Markdown, MarkdownOptions, Selection, Style as MarkdownStyle, Table,
    markdown_to_html, plain_text_slice, plan_format,
};

use super::{
    TableHost,
    state::{Cell, DragAxis, GridSelection, ReorderDrag, SettleAnim, SlotAnim},
};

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
    grid_change(host, window, cx, |table, selection| {
        let pos = table.insert_row(selection.head.0 + 1);
        selection.head.0 = pos;
        selection.anchor = selection.head;
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_insert_row_above<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    grid_change(host, window, cx, |table, selection| {
        let col = selection.head.1;
        let pos = table.insert_row(selection.head.0);
        selection.head = (pos, col);
        selection.anchor = selection.head;
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_remove_row<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    grid_change(host, window, cx, |table, selection| {
        if table.remove_row(selection.head.0) {
            selection.head.0 = selection.head.0.min(table.rows.len() - 1);
            selection.anchor = selection.head;
        }
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_insert_column<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        let pos = table.insert_column(selection.head.1 + 1);
        selection.head.1 = pos;
        selection.anchor = selection.head;
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_insert_column_before<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        let row = selection.head.0;
        let pos = table.insert_column(selection.head.1);
        selection.head = (row, pos);
        selection.anchor = selection.head;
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
    let mut moved = false;
    grid_change(host, window, cx, |table, selection| {
        // 保护表头行（第 0 行）不可被上移或被第 1 行顶替。
        if selection.head.0 > 1 && table.move_row(selection.head.0, selection.head.0 - 1) {
            selection.head.0 -= 1;
            selection.anchor = selection.head;
            moved = true;
        }
    });
    if moved {
        focus_selected_cell_start(host, window, cx);
    }
}

pub fn grid_move_row_down<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    let mut moved = false;
    grid_change(host, window, cx, |table, selection| {
        if selection.head.0 > 0
            && selection.head.0 + 1 < table.rows.len()
            && table.move_row(selection.head.0, selection.head.0 + 1)
        {
            selection.head.0 += 1;
            selection.anchor = selection.head;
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
    let mut moved = false;
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        if selection.head.1 > 0 && table.move_column(selection.head.1, selection.head.1 - 1) {
            selection.head.1 -= 1;
            selection.anchor = selection.head;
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
    let mut moved = false;
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        if selection.head.1 + 1 < table.alignment.len()
            && table.move_column(selection.head.1, selection.head.1 + 1)
        {
            selection.head.1 += 1;
            selection.anchor = selection.head;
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
        Table::parse(&host.doc_slice(range))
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
    let Some((mut selected, range, table)) = grid_data(host) else {
        return false;
    };
    let source = host.doc_slice(range.clone());
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let mut pretty = table.encode_pretty(newline);
    if !source.ends_with('\n') && pretty.ends_with(newline) {
        pretty.truncate(pretty.len() - newline.len());
    }
    if pretty == source {
        host.focus_editor(window);
        return false;
    }
    if Table::parse(&pretty).as_ref() != Some(&table) {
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

/// 右键命中表格单元格：若落在已有跨格选区或单格文本选区内则保留选区，否则切焦到该格后再打开右键菜单。
pub fn grid_right_click_cell<H: TableHost>(
    host: &mut H,
    range: Range<usize>,
    cell: Cell,
    click_pos: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let start = range.start;
    let table_range = host
        .view_syntax()
        .and_then(|s| s.tables.iter().find(|t| t.start == start).cloned())
        .unwrap_or(range);

    if !host.is_readonly() {
        let keep_selection = host.table_state().selected.is_some_and(|sel| {
            if sel.start != start {
                return false;
            }
            if sel.anchor != sel.head {
                let r0 = sel.anchor.0.min(sel.head.0);
                let r1 = sel.anchor.0.max(sel.head.0);
                let c0 = sel.anchor.1.min(sel.head.1);
                let c1 = sel.anchor.1.max(sel.head.1);
                return (r0..=r1).contains(&cell.0) && (c0..=c1).contains(&cell.1);
            }
            if sel.head == cell {
                let doc_sel = host.doc_selection().range();
                if !doc_sel.is_empty()
                    && let Some(hit_off) = host.cell_hit_offset(start, cell, click_pos)
                {
                    return doc_sel.start <= hit_off && hit_off <= doc_sel.end;
                }
            }
            false
        });

        if !keep_selection {
            let span = raw_cell_span_for(host, &table_range, cell).unwrap_or(start..start);
            let hit_offset = host
                .cell_hit_offset(start, cell, click_pos)
                .map(|o| o.clamp(span.start, span.end))
                .unwrap_or(span.end);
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
                    anchor: cell,
                    head: cell,
                });
                state.active_span = Some(span);
                state.preferred_x = None;
                state.dragging = false;
            }
            host.set_selection(Selection::caret(hit_offset), false);
            cx.notify();
        }
    }

    host.open_table_context_menu(table_range, cell, click_pos, window, cx);
}

pub fn grid_remove_column<H: TableHost>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    host.table_state_mut().unlock_widths();
    grid_change(host, window, cx, |table, selection| {
        if table.remove_column(selection.head.1) {
            selection.head.1 = selection.head.1.min(table.alignment.len() - 1);
            selection.anchor = selection.head;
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
                if axis == DragAxis::Column {
                    host.table_state_mut().unlock_widths();
                }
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
                focus_selected_cell_start(host, window, cx);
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

fn raw_cell_span_for<H: TableHost>(host: &H, table_range: &Range<usize>, cell: Cell) -> Option<Range<usize>> {
    if table_range.end > host.doc_len() {
        return None;
    }
    let source = host.doc_slice(table_range.clone());
    let spans = Table::raw_cell_spans(&source);
    let rel = spans.get(cell.0)?.get(cell.1)?;
    Some((table_range.start + rel.start)..(table_range.start + rel.end))
}

pub(crate) fn sync_active_span<H: TableHost>(host: &mut H) -> Option<Range<usize>> {
    let selected = host.table_state().selected?;
    if selected.anchor != selected.head {
        host.table_state_mut().active_span = None;
        return None;
    }
    let range = selected.start..selected.end;
    let span = raw_cell_span_for(host, &range, selected.head);
    host.table_state_mut().active_span = span.clone();
    span
}

/// 撤销/重做或外部选区跳转后，按最新光标位置同步活跃单元格（若不在表格内则退出表格聚焦）。
pub fn sync_table_after_selection_change<H: TableHost>(host: &mut H) {
    if host.editor_source() {
        clear_grid_selection(host);
        return;
    }
    let caret = host.doc_selection().head;
    let Some(table_range) = host
        .view_syntax()
        .and_then(|syntax| {
            syntax
                .tables
                .iter()
                .find(|t| t.start <= caret && caret <= t.end)
                .cloned()
        })
    else {
        clear_grid_selection(host);
        return;
    };
    if host.table_state().source_tables.contains(&table_range.start) {
        clear_grid_selection(host);
        return;
    }
    let source = host.doc_slice(table_range.clone());
    let spans = Table::raw_cell_spans(&source);
    for (r, row) in spans.iter().enumerate() {
        for (c, rel) in row.iter().enumerate() {
            let abs = (table_range.start + rel.start)..(table_range.start + rel.end);
            if abs.start <= caret && caret <= abs.end {
                let prev_table = host.table_state().selected.map(|s| s.start);
                if prev_table != Some(table_range.start) {
                    host.table_state_mut().toolbar_gen += 1;
                    host.table_state_mut().unlock_widths();
                }
                host.table_state_mut().selected = Some(GridSelection {
                    start: table_range.start,
                    end: table_range.end,
                    anchor: (r, c),
                    head: (r, c),
                });
                host.table_state_mut().active_span = Some(abs);
                return;
            }
        }
    }
    clear_grid_selection(host);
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
            anchor: cell,
            head: cell,
        });
        state.active_span = Some(span);
    }
    host.set_selection(sel, true);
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
    host.set_selection(Selection::caret(span.start), true);
    host.focus_editor(window);
    cx.notify();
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
    if host.is_readonly() {
        host.focus_readonly_range(range, cx);
        return;
    }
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

    if extend
        && let Some(prev) = host.table_state().selected
        && prev.start == start
    {
        if prev.anchor == cell {
            let anchor = host.doc_selection().anchor.clamp(span.start, span.end);
            host.table_state_mut().active_span = Some(span);
            host.table_state_mut().preferred_x = None;
            host.set_selection(Selection { anchor, head: hit_offset }, false);
            host.focus_editor(window);
            cx.notify();
            return;
        }
        host.cancel_text_drag();
        host.table_state_mut().selected = Some(GridSelection {
            start,
            end: table_range.end,
            anchor: prev.anchor,
            head: cell,
        });
        host.table_state_mut().active_span = None;
        host.table_state_mut().preferred_x = None;
        host.set_caret(start);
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
            anchor: cell,
            head: cell,
        });
        state.active_span = Some(span);
        state.preferred_x = None;
        state.dragging = true;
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
    let Some((mut selection, range, table)) = grid_data(host) else {
        return;
    };
    if selection.head.0 + 1 >= table.rows.len() {
        grid_change(host, window, cx, |t, sel| {
            let col = sel.head.1;
            let pos = t.insert_row(t.rows.len());
            sel.head = (pos, col);
            sel.anchor = sel.head;
        });
        focus_selected_cell_start(host, window, cx);
    } else {
        selection.head.0 += 1;
        selection.anchor = selection.head;
        focus_cell_with_selection(
            host,
            range,
            selection.head,
            |s| Selection::caret(s.start),
            window,
            cx,
        );
    }
}

pub fn grid_insert_line_break<H: TableHost>(
    host: &mut H,
    cx: &mut Context<H>,
) -> bool {
    if !host.table_state().is_active() || host.table_state().is_multi_selection() {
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
    grid_change(host, window, cx, |table, selection| {
        let col = selection.head.1;
        let pos = table.insert_row(selection.head.0 + 1);
        selection.head = (pos, col);
        selection.anchor = selection.head;
    });
    focus_selected_cell_start(host, window, cx);
}

pub fn grid_remove_row_shortcut<H: TableHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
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
    if removed {
        focus_selected_cell_start(host, window, cx);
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
    focus_selected_cell_start(host, window, cx);
}

/// 两段式全选：首次选中当前单元格全部文本，再按一次退出表格并返回 `false` 由正文全选整文档。
pub fn grid_select_all<H: TableHost>(host: &mut H, cx: &mut Context<H>) -> bool {
    if !host.table_state().is_active() {
        return false;
    }
    if host.table_state().is_multi_selection() {
        clear_grid_selection(host);
        return false;
    }
    let Some(span) = sync_active_span(host) else {
        clear_grid_selection(host);
        return false;
    };
    let cur = host.doc_selection().range();
    if cur == span {
        clear_grid_selection(host);
        return false;
    }
    host.set_selection(
        Selection {
            anchor: span.start,
            head: span.end,
        },
        false,
    );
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
    if !state.is_active() && !state.dragging && state.reorder.is_none() {
        return;
    }
    clear_grid_selection(host);
}

pub fn clear_grid_selection<H: TableHost>(host: &mut H) {
    host.cancel_text_drag();
    host.clear_cell_layouts();
    let state = host.table_state_mut();
    state.selected = None;
    state.active_span = None;
    *state.locked_widths.borrow_mut() = None;
    state.preferred_x = None;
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
    update(&mut table, &mut selected);
    let source = host.doc_slice(range.clone());
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let mut encoded = table.encode(newline);
    if !source.ends_with('\n') {
        encoded.truncate(encoded.len() - newline.len());
    }
    let col_count_changed = original.alignment.len() != table.alignment.len();
    if original != table && Table::parse(&encoded).as_ref() == Some(&table) && source != encoded {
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
    let Some((mut selection, range, table)) = grid_data(host) else {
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
        focus_selected_cell_start(host, window, cx);
    } else {
        let next = if backward {
            index.saturating_sub(1)
        } else {
            index + 1
        };
        selection.head = (next / columns, next % columns);
        selection.anchor = selection.head;
        focus_cell_with_selection(
            host,
            range,
            selection.head,
            |s| Selection::caret(if backward { s.end } else { s.start }),
            window,
            cx,
        );
    }
}

pub fn grid_step_horizontal<H: TableHost>(
    host: &mut H,
    forward: bool,
    extend: bool,
    window: &mut Window,
    cx: &mut Context<H>,
) -> bool {
    let Some((mut selection, range, table)) = grid_data(host) else {
        return false;
    };
    if host.table_state().is_multi_selection() {
        if !extend {
            grid_arrow(host, 0, if forward { 1 } else { -1 }, window, cx);
        }
        return true;
    }
    let Some(span) = sync_active_span(host) else {
        return false;
    };
    let cur = host.doc_selection();
    host.table_state_mut().preferred_x = None;

    if extend {
        let next_head = host
            .doc_grapheme_step(cur.head, forward)
            .clamp(span.start, span.end);
        let anchor = cur.anchor.clamp(span.start, span.end);
        host.set_selection(Selection { anchor, head: next_head }, true);
        cx.notify();
        return true;
    }

    if !cur.range().is_empty() {
        let collapsed = if forward {
            cur.range().end.clamp(span.start, span.end)
        } else {
            cur.range().start.clamp(span.start, span.end)
        };
        host.set_selection(Selection::caret(collapsed), true);
        cx.notify();
        return true;
    }

    let head = cur.head.clamp(span.start, span.end);
    let at_edge = if forward {
        head >= span.end
    } else {
        head <= span.start
    };
    if !at_edge {
        let next = host
            .doc_grapheme_step(head, forward)
            .clamp(span.start, span.end);
        host.set_selection(Selection::caret(next), true);
        cx.notify();
        return true;
    }

    let columns = table.alignment.len();
    let total = table.rows.len() * columns;
    let index = selection.head.0 * columns + selection.head.1;
    if forward && index + 1 >= total {
        clear_grid_selection(host);
        host.move_out_of_table(range, true, window, cx);
        return true;
    }
    if !forward && index == 0 {
        clear_grid_selection(host);
        host.move_out_of_table(range, false, window, cx);
        return true;
    }
    let next = if forward { index + 1 } else { index - 1 };
    selection.head = (next / columns, next % columns);
    selection.anchor = selection.head;
    focus_cell_with_selection(
        host,
        range,
        selection.head,
        |s| Selection::caret(if forward { s.start } else { s.end }),
        window,
        cx,
    );
    true
}

pub fn grid_step_vertical<H: TableHost>(
    host: &mut H,
    dir: isize,
    window: &mut Window,
    cx: &mut Context<H>,
) -> bool {
    let Some((mut selection, range, table)) = grid_data(host) else {
        return false;
    };
    if host.table_state().is_multi_selection() {
        grid_arrow(host, dir, 0, window, cx);
        return true;
    }
    let Some(span) = sync_active_span(host) else {
        return false;
    };
    let head = host.doc_selection().head.clamp(span.start, span.end);
    let preferred_x = host.table_state().preferred_x.or_else(|| {
        host.cell_caret_bounds(selection.start, selection.head, head)
            .map(|b| f32::from(b.left()))
    });
    host.table_state_mut().preferred_x = preferred_x;

    if let Some(next_offset) =
        host.cell_vertical_step(selection.start, selection.head, head, preferred_x, dir)
    {
        host.set_selection(
            Selection::caret(next_offset.clamp(span.start, span.end)),
            true,
        );
        cx.notify();
        return true;
    }

    let next_row_isize = selection.head.0 as isize + dir;
    if next_row_isize < 0 {
        clear_grid_selection(host);
        host.move_out_of_table(range, false, window, cx);
        return true;
    }
    if next_row_isize >= table.rows.len() as isize {
        clear_grid_selection(host);
        host.move_out_of_table(range, true, window, cx);
        return true;
    }
    let next_cell = (next_row_isize as usize, selection.head.1);
    let next_span = raw_cell_span_for(host, &range, next_cell).unwrap_or(range.start..range.start);
    let target_offset = preferred_x
        .and_then(|x| {
            let probe_y = if dir < 0 {
                f32::MAX
            } else {
                0.0
            };
            host.cell_hit_offset(selection.start, next_cell, point(px(x), px(probe_y)))
        })
        .map(|o| o.clamp(next_span.start, next_span.end))
        .unwrap_or(if dir < 0 {
            next_span.end
        } else {
            next_span.start
        });

    selection.head = next_cell;
    selection.anchor = next_cell;
    host.table_state_mut().selected = Some(selection);
    host.table_state_mut().active_span = Some(next_span);
    host.set_selection(Selection::caret(target_offset), true);
    host.focus_editor(window);
    cx.notify();
    true
}

pub fn grid_arrow<H: TableHost>(
    host: &mut H,
    dr: isize,
    dc: isize,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let Some((mut selection, range, table)) = grid_data(host) else {
        return;
    };
    let rows = table.rows.len();
    let cols = table.alignment.len();
    let next_r = (selection.head.0 as isize + dr).clamp(0, rows.saturating_sub(1) as isize) as usize;
    let next_c = (selection.head.1 as isize + dc).clamp(0, cols.saturating_sub(1) as isize) as usize;
    selection.head = (next_r, next_c);
    selection.anchor = selection.head;
    focus_cell_with_selection(
        host,
        range,
        selection.head,
        |s| Selection::caret(s.start),
        window,
        cx,
    );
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableCopyMode {
    Default,
    Markdown,
    Html,
    Plain,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableCellInlineState {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub code: bool,
    pub strike: bool,
    pub highlight: bool,
    pub superscript: bool,
    pub subscript: bool,
    pub link: bool,
}

pub fn grid_cell_inline_state<H: TableHost>(
    host: &H,
    md_opts: MarkdownOptions,
    _cx: &App,
) -> Option<TableCellInlineState> {
    // 单格编辑态直接复用正文 EditorView 的光标/选区查询。
    if !host.table_state().is_multi_selection() {
        return None;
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
    Some(TableCellInlineState {
        bold: check(MarkdownStyle::Strong),
        italic: check(MarkdownStyle::Emphasis),
        underline: check(MarkdownStyle::Underline),
        code: check(MarkdownStyle::Code),
        strike: check(MarkdownStyle::Strike),
        highlight: check(MarkdownStyle::Highlight),
        superscript: check(MarkdownStyle::Superscript),
        subscript: check(MarkdownStyle::Subscript),
        link: check(MarkdownStyle::Link),
    })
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

pub fn grid_apply_cell_format<H: TableHost>(
    host: &mut H,
    cmd: FormatCmd,
    md_opts: MarkdownOptions,
    window: &mut Window,
    cx: &mut Context<H>,
) -> bool {
    // 单格编辑态返回 `false`，交由正文 `apply_format` 直接作用于主 `Document` 选区。
    if !host.table_state().is_multi_selection() {
        return false;
    }
    if !is_inline_table_cmd(cmd) {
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
    if !host.table_state().is_multi_selection() {
        let sel = host.doc_selection().range();
        if !sel.is_empty() {
            let selected = host.doc_slice(sel);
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
    if !host.table_state().is_active() {
        return false;
    }
    let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
        return true;
    };
    let is_tsv = !plain && (text.contains('\t') || (text.contains('\n') && Table::from_tsv(&text, "\n").is_some()));
    if host.table_state().is_multi_selection() || is_tsv {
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
